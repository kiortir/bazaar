use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub(crate) mod devices;
pub(crate) mod indicator;
pub(crate) mod mic_worker;
pub(crate) mod microphone;
pub(crate) mod participants;
pub(crate) mod reconcile;
pub(crate) mod recorder;
pub(crate) mod recording;
pub(crate) mod run;
pub(crate) mod screens;
pub(crate) mod stats;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use livekit::prelude::PlatformAudio;

use tokio::sync::mpsc;

use crate::api;
use crate::share::capture::{CaptureKind, CaptureTarget};
use crate::share::cursor::CursorState;
use crate::share::view::{LatestFrame, ScreenTarget};

/// Так часто обновляется список устройств: так подхватываются наушники, подключённые во встрече.
const DEVICES_REFRESH: Duration = Duration::from_secs(2);
/// Столько ждём закрытия комнаты при выходе. Зависший teardown иначе остаётся вечно живым
/// на сервере: участник с новой случайной идентичностью числится в комнате «призраком»
/// (инцидент 2026-11-27). Не закрылась — бросаем: сигнал всё равно оборвётся при выходе
/// из приложения, а окно получает `Left` вовремя.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Столько ждём снятия показа при выходе, прежде чем бросить захват.
const SHARE_STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// Столько ждём перечисления мониторов и окон: захват (WGC) отвечает за доли секунды,
/// молчание дольше — отказ, а не вечное «Собираем список…».
const SOURCES_TIMEOUT: Duration = Duration::from_secs(10);
/// Перечисление источников не уложилось в тайм-аут: сообщение в «Что показать».
const SOURCES_TIMEOUT_NOTICE: &str = "Список мониторов и окон не собран: захват не отвечает";
/// Пока идёт запись, сообщение о ней повторяется так часто: его получают вошедшие позже
/// и переподключившиеся участники.
const ANNOUNCE: Duration = Duration::from_secs(5);
/// Столько выход из встречи ждёт отправки последних сообщений о записи.
const ANNOUNCE_FLUSH: Duration = Duration::from_secs(1);
/// Столько после переподключения ждут возвращения показывающего, прежде чем сбросить выбор
/// в «Смотрю»: участники приходят не сразу и не в одном порядке с событием о связи.
const CHOICE_GRACE: Duration = Duration::from_secs(3);
/// Столько зритель живого показа ждёт кадры, прежде чем журнал предупредит: подписка
/// держится, поэтому пауза — это сеть или сервер, приём восстанавливается сам.
const WATCH_STALL: Duration = Duration::from_secs(10);
/// Ритм перерисовки окна, пока курсор показа едет: ~60 кадров в секунду.
const CURSOR_REPAINT: Duration = Duration::from_millis(16);
/// Подписочные сообщения SDK шлёт из отдельных задач, поэтому два встречных запроса подряд
/// доходят до сервера в произвольном порядке и побеждает последний (шаг 5: так терялся выбор;
/// 2026-11-24: так сторож сам рвал подписку true/false в одном тике). Развороты разводим по
/// тикам: не чаще одного сигнала за этот интервал.
const SUBSCRIPTION_SPACING: Duration = Duration::from_secs(1);

/// Ритм опроса тапа своего микрофона: индикатор уровня живой, около 20 раз в секунду.
const LEVEL_TICK: Duration = Duration::from_millis(50);
const CONNECTION_LOST: &str = "Связь с комнатой потеряна";
/// Вытеснение: тот же человек вошёл в комнату с другого места, прежнее подключение
/// сервер закрыл (Р13). Это штатный сценарий, а не авария — называем его прямо,
/// чтобы второй вход не выглядел потерей связи.
const DUPLICATE_IDENTITY_NOTICE: &str = "Вы вошли с другого места";
/// Вывод не переключился: платформенного аудио нет.
const AUDIO_UNAVAILABLE: &str = "аудиоустройства недоступны";
/// Показ остановился сам: показываемый монитор или окно исчезли (раздел 8).
const SOURCE_GONE_NOTICE: &str = "Показ остановлен: источник исчез";

/// Состояние соединения, которое окно показывает сразу после входа.
pub(crate) const CONNECTION_CONNECTED: &str = "Подключено";

/// Цель входа в комнату: контекст сессии учётной записи и адресуемая комната. Всё, что
/// окно знает о комнате, приходит из сведений о сервере, а не из `LiveKit`; личность и
/// имя участника в комнате ставит сервис в токене связи — окно их не выбирает.
#[derive(Clone, Debug)]
pub struct Target {
    /// Адрес сервиса: токен связи спрашивается у него по сессии.
    pub service_url: String,
    /// Токен сессии учётной записи: личность участника — сессия в заголовке.
    pub session_token: String,
    /// Идентификатор сервера и комнаты в сервисе; имя сервера — как его знает
    /// пользователь (по нему называется папка записи), имя комнаты — как его
    /// показывает окно.
    pub server_id: String,
    pub room_id: String,
    pub room_name: String,
    pub server_name: String,
    /// Локальный журнал профиля. Интеграционный стенд не пишет в профиль пользователя.
    pub journal: Option<crate::meetings::journal::Journal>,
}

pub struct JoinParams {
    pub url: String,
    pub token: String,
    pub key: Vec<u8>,
}

use crate::audio::tract::MicTract;

/// Общая подсистема может запуститься уже после входа в комнату.
pub type RoomAudio = tokio::sync::oneshot::Receiver<Arc<PlatformAudio>>;

/// Живой тракт микрофона, переданный лобби сессии на входе в комнату: устройство, на котором
/// он стоит, и сам тракт. Сессия публикует его без старта захвата — прогрев лобби (захват,
/// обработка, сошедшиеся автогейн и `DFN`) переиспользуется.
pub struct WarmMic {
    /// Устройство тракта; `None` — системное по умолчанию.
    pub device: Option<String>,
    /// Тракт строится и греется в лобби, читается сессией (конструирование —
    /// `LobbyAudio::take_tract`).
    pub(crate) tract: MicTract,
}

/// Как сессия говорит с окном.
pub struct SessionSink {
    pub events: mpsc::UnboundedSender<UiEvent>,
    /// Просит окно перерисоваться, когда пришёл кадр экрана: само оно перерисовывается раз в 200 мс.
    pub repaint: egui::Context,
    /// Последний кадр показываемого экрана; окно забирает его при отрисовке.
    pub frame: Arc<LatestFrame>,
    /// Цель уменьшения кадров показа; окно пишет её, задача приёма читает.
    pub screen: Arc<ScreenTarget>,
    /// Последние образцы курсора по отправителям; окно читает при отрисовке.
    pub cursor: Arc<CursorState>,
    /// Последний кадр своего захвата для превью; поток захвата кладёт, окно забирает.
    pub preview: Arc<LatestFrame>,
    /// Цель уменьшения кадров своего превью; окно пишет, поток захвата читает.
    pub preview_target: Arc<ScreenTarget>,
}

/// Команда сессии. Окно отправляет её после `UiEvent::Connected`.
#[derive(Debug, PartialEq)]
pub enum SessionCommand {
    /// Включает или выключает микрофон: включение мгновенно снимает заглушку (при нужде
    /// публикует трек), выключение мгновенно глушит трек, не снимая его.
    SetMicrophone(bool),
    /// Переключает микрофон на устройство с таким `Device::id` из `UiEvent::Devices`.
    SelectMicrophone(String),
    /// Переключает устройство вывода.
    SelectOutput(String),
    /// Включает или выключает улучшенное шумоподавление (`DeepFilterNet` 3) в тракте.
    SetEnhancedNoiseSuppression(bool),
    /// Начинает запись встречи в новую папку внутри `parent`.
    StartRecording { parent: PathBuf },
    /// Заканчивает запись.
    StopRecording,
    /// Перечисляет мониторы и окна, которые можно показать; список придёт с `UiEvent::CaptureSources`.
    ListCaptureSources,
    /// Начинает показ монитора или окна.
    StartScreenShare { target: CaptureTarget },
    /// Заканчивает показ экрана.
    StopScreenShare,
    /// Выбор в «Смотрю»: чей экран смотреть; `None` — «Ничего».
    Watch(Option<String>),
    /// Выходит из встречи; идущая запись закрывается до выхода.
    Leave,
}

/// Запись на этом компьютере — то, что показывает окно встречи.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingState {
    /// Записи нет.
    Idle,
    /// Идёт запись; `folder` — папка с файлами, `started_at` — момент старта (от него идёт таймер).
    Active { folder: PathBuf, started_at: Instant },
    /// Запись закончилась; в значении — папка с готовыми файлами.
    Finished(PathBuf),
    /// Писатель завершился с ошибкой или не подтвердил закрытие вовремя.
    Incomplete(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Идентификатор устройства, стабильный при переподключении.
    pub id: String,
    pub name: String,
}

/// Показ своего экрана — то, что показывает окно встречи.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sharing {
    /// Показа нет.
    Idle,
    /// Показ запускается: захват ещё не опубликован.
    Starting,
    /// Идёт показ; в значении — «Монитор 1» или заголовок окна.
    Active(String),
}

/// Строка списка участников. Первая строка — сам участник.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "строка участников повторяет состояние треков протокола 1:1: каждый флаг — отдельное свойство участника"
)]
pub struct ParticipantRow {
    pub identity: String,
    pub name: String,
    pub is_self: bool,
    pub speaking: bool,
    pub microphone_on: bool,
    /// Показывает ли участник экран; `screen_codec` — каким кодеком он закодирован (пусто, если не показывает).
    pub screen_on: bool,
    pub screen_codec: String,
}

/// Отказ входа в комнату (8.6, Р12): почему не пустило и стоит ли повторять.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinError {
    /// Права на связь нет (состава нет, 403) или сервера и комнаты нет (404): та же
    /// потеря доступа, что 403 на любом запросе сервера, — повторять нечего.
    Forbidden,
    /// Сеть, таймаут или 5xx: сервис не ответил.
    Unavailable,
    /// Рукопожатие с сервером `LiveKit` не прошло; в значении — причина.
    Handshake(String),
    /// Сессия учётной записи кончилась (401 у токена связи): принудительный выход
    /// (Р16), а не отказ входа.
    Unauthorized,
}

impl JoinError {
    /// Переводит отказ сервиса в отказ входа: текст и «Повторить» наследуются.
    fn from_api(error: api::ApiError) -> Self {
        match error {
            api::ApiError::Forbidden => Self::Forbidden,
            api::ApiError::Unavailable => Self::Unavailable,
            api::ApiError::BadResponse => Self::Handshake("сервис вернул нечитаемый ответ".to_string()),
            // 401 у токена связи: сессия учётной записи кончилась, пока было открыто
            // лобби, — тот же принудительный выход, что 401 на любом запросе (Р16).
            api::ApiError::Unauthorized => Self::Unauthorized,
            // До токена связи не доходят: `BadCredentials` — только «Войти», `Rejected` —
            // правки данных профиля.
            api::ApiError::BadCredentials | api::ApiError::Rejected => Self::Handshake(error.text()),
        }
    }

    /// Сообщение для окна.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Unavailable => "Сервер недоступен".to_string(),
            Self::Forbidden => "Доступа к этому серверу нет".to_string(),
            Self::Handshake(cause) => format!("Не удалось войти в комнату: {cause}"),
            // Не показывается: 401 уводит на «Вход» молча, как любой 401 (Р16).
            Self::Unauthorized => api::ApiError::Unauthorized.text(),
        }
    }

    /// «Повторить» показывается у всех отказов, кроме потери доступа и кончившейся
    /// сессии: по ним повторять нечего — право решает сервис, сессию — вход.
    #[must_use]
    pub fn retryable(&self) -> bool {
        !matches!(self, Self::Forbidden | Self::Unauthorized)
    }
}

#[derive(Debug)]
pub enum UiEvent {
    /// Комната открыта; `room` — её имя, каким его знает пользователь.
    Connected {
        room: String,
    },
    ConnectionChanged(String),
    /// Весь список участников: окно заменяет свой целиком.
    Participants(Vec<ParticipantRow>),
    /// Устройства и идентификаторы выбранных; `None` — системное устройство по умолчанию.
    Devices {
        microphones: Vec<Device>,
        outputs: Vec<Device>,
        microphone: Option<String>,
        output: Option<String>,
    },
    Recording(RecordingState),
    /// Кто из остальных участников пишет встречу, в порядке появления.
    Recorders(Vec<String>),
    /// Мониторы и окна, которые можно показать; ошибка — если захват недоступен.
    CaptureSources(Result<Vec<CaptureTarget>, String>),
    /// Миниатюра источника для «Что показать» (OW-7): приходят фоном после списка,
    /// по одному на источник; источник без миниатюры остаётся в диалоге именем.
    CaptureThumbnail {
        kind: CaptureKind,
        id: u64,
        image: egui::ColorImage,
    },
    /// Состояние показа с поколением: `generation` растёт с каждым принятым стартом
    /// показа; позднее событие прежнего поколения («Idle» от снятия старого показа,
    /// доехавшее после нового старта) окно отбрасывает (OW-13).
    Sharing {
        state: Sharing,
        generation: u64,
    },
    /// Чей экран смотрят в «Смотрю»; `None` — «Ничего».
    Watching(Option<String>),
    /// Сообщение во встрече, не мешающее её продолжать: микрофон недоступен, устройство
    /// не переключилось; окно показывает тостом.
    Notice(String),
    /// Уровень сигнала своего микрофона 0…1; шлётся, когда изменился.
    MicLevel(f32),
    /// Показ не начался не из-за связи; окно открывает «Что показать» снова с причиной.
    ShareFailed {
        reason: String,
    },
    /// Экран выбранного участника не принимается; основная область сообщает имя и причину.
    ScreenFailed {
        name: String,
        reason: String,
    },
    /// Тост с кнопкой «Перейти»: запись остановлена, `folder` — папка с файлами.
    NoticeFolder {
        text: String,
        folder: PathBuf,
    },
    /// Фактическое состояние улучшенного шумоподавления от тракта: недоступно — галочка
    /// в окне выключается (спека A9, раздел 4).
    EnhancedNoiseSuppression(bool),
    /// Фактическое состояние кнопки микрофона: `on` — включён, `pending` — приказ в
    /// работе (кнопка приглушена, «в процессе»). Кнопка оптимистична на клике, сессия
    /// подтверждает его или возвращает на факт: отказ, ошибка публикации, смерть тракта.
    Microphone {
        on: bool,
        pending: bool,
    },
    /// Встреча закончилась: участник вышел сам (`notice` пуста) или соединение оборвалось.
    /// `session` — номер встречи, чей это конец: пока сессия дообирается, окно могло уже
    /// открыть следующую, и поздний конец прежней не должен выкидывать из новой.
    Left {
        notice: String,
        session: u64,
    },
    /// Войти не удалось: отказ называет причину и решает, показывать ли «Повторить».
    /// `session` — номер попытки входа: поздний отказ прежней попытки не портит лобби.
    JoinFailed {
        error: JoinError,
        session: u64,
    },
    /// Найден более новый релиз: окно открывает диалог обновления с версией и заметками.
    UpdateFound {
        version: String,
        notes: Option<String>,
    },
    /// Обновление установлено: диалог предлагает перезапуск.
    UpdateInstalled,
    /// Обновление не установилось: диалог закрывается, причина уходит тостом.
    UpdateFailed(String),
}

/// Берёт у сервиса токен связи по сессии учётной записи и проводит встречу. Всё в одной
/// tokio-задаче. Личность и имя участника в `LiveKit` ставит сервис в токене связи —
/// окно их не выбирает. `audio` — общее платформенное аудио приложения
/// (`App::shared_audio`): сессия пользуется им по `Arc` и не роняет — teardown инстанса
/// отключает аудиоподсистему целиком. `session` — номер встречи: конечные события
/// (`Left`, `JoinFailed`) несут его, чтобы окно отбрасывало запоздалые концы прежней
/// встречи. `warm` — тёплый тракт из лобби; при отказе входа он роняется вместе с
/// задачей — лобби после отказа строит свой тракт заново.
#[expect(
    clippy::too_many_arguments,
    reason = "стартовая задача сессии собирает разрозненные параметры запуска; сворачивать их в struct — отдельный шаг"
)]
#[must_use]
pub fn spawn(
    target: Target,
    microphone_on: bool,
    enhanced_noise_suppression_on: bool,
    warm: Option<WarmMic>,
    audio: Option<RoomAudio>,
    sink: SessionSink,
    commands: mpsc::UnboundedReceiver<SessionCommand>,
    session: u64,
    rt: &tokio::runtime::Handle,
) -> tokio::task::JoinHandle<()> {
    rt.spawn(async move {
        let SessionSink {
            events,
            repaint,
            frame,
            screen,
            cursor,
            preview,
            preview_target,
        } = sink;
        let tx = events.clone();
        let failed = |error: JoinError| {
            let _ = tx.send(UiEvent::JoinFailed { error, session });
        };

        // Токен связи — блокирующий ureq: только под `spawn_blocking`. Контекст цели
        // клонируется: задача запроса обязана владеть своими данными (`'static`), а цель
        // ещё нужна живой после ответа — с ней открывается встреча.
        let (service_url, session_token, server_id, room_id) = (
            target.service_url.clone(),
            target.session_token.clone(),
            target.server_id.clone(),
            target.room_id.clone(),
        );
        let request =
            tokio::task::spawn_blocking(move || api::room_token(&service_url, &session_token, &server_id, &room_id));
        let fetched = match request.await {
            Ok(Ok(fetched)) => fetched,
            Ok(Err(error)) => return failed(JoinError::from_api(error)),
            // Задача запроса прервалась (паника в блокирующем потоке): для участника это тот же
            // молчащий сервис — «Сервер недоступен» с «Повторить».
            Err(error) => {
                log::warn!("запрос токена прерван: {error}");
                return failed(JoinError::Unavailable);
            }
        };

        // Ключ шифрования берётся из ответа и живёт, пока живёт сессия.
        let params = JoinParams {
            url: fetched.url,
            token: fetched.token,
            key: fetched.key.to_vec(),
        };
        let sink = SessionSink {
            events,
            repaint,
            frame,
            screen,
            cursor,
            preview,
            preview_target,
        };
        if let Err(error) = run::run(
            params,
            &target,
            microphone_on,
            enhanced_noise_suppression_on,
            warm,
            audio,
            sink,
            commands,
            session,
        )
        .await
        {
            failed(JoinError::Handshake(format!("{error:#}")));
        }
    })
}
