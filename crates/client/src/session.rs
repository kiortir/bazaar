use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub(crate) mod devices;
pub(crate) mod indicator;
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

use kiotalk_core::link::Link;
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
/// Столько ждём остановки записи при выходе, прежде чем бросить писателя (его Drop
/// останавливает поток записи сам).
const RECORD_STOP_TIMEOUT: Duration = Duration::from_secs(3);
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
/// Отказ микрофона на входе (раздел 8): вход без микрофона.
const MICROPHONE_UNAVAILABLE: &str = "Микрофон недоступен: вы в комнате без микрофона";
/// Вывод не переключился: платформенного аудио нет.
const AUDIO_UNAVAILABLE: &str = "аудиоустройства недоступны";
/// Показ остановился сам: показываемый монитор или окно исчезли (раздел 8).
const SOURCE_GONE_NOTICE: &str = "Показ остановлен: источник исчез";

/// Состояние соединения, которое окно показывает сразу после входа.
pub(crate) const CONNECTION_CONNECTED: &str = "Подключено";

/// Сервер и комната kiotalk, в которые входит участник. Всё, что окно знает о комнате,
/// приходит из сведений о сервере, а не из `LiveKit`.
#[derive(Clone, Debug)]
pub struct Target {
    /// Ссылка на сервер: по её секрету сервис ссылок узнаёт участника.
    pub link: Link,
    /// Имя сервера: по нему называется папка записи.
    pub server_name: String,
    /// Идентификатор комнаты в сервисе ссылок и имя, каким его знает пользователь.
    pub room_id: String,
    pub room_name: String,
}

pub struct JoinParams {
    pub url: String,
    pub token: String,
    pub key: Vec<u8>,
}

use crate::audio::tract::MicTract;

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

/// Отказ входа в комнату (спека сервера 8.6): почему не пустило и стоит ли повторять.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinError {
    /// Секрета ссылки нет в базе сервиса: ссылкой повторять нечего.
    InvalidLink,
    /// Сеть, таймаут или 5xx: сервис не ответил.
    Unavailable,
    /// Рукопожатие с сервером `LiveKit` не прошло; в значении — причина.
    Handshake(String),
    /// Код ответа сервиса, который клиент не разбирает.
    Status(u16),
}

impl JoinError {
    /// Переводит отказ сервиса ссылок в отказ входа: текст и «Повторить» наследуются.
    fn from_api(error: api::ApiError) -> Self {
        match error {
            api::ApiError::InvalidLink => Self::InvalidLink,
            api::ApiError::ServerUnavailable => Self::Unavailable,
            api::ApiError::UnexpectedStatus(code) => Self::Status(code),
            // Создание сервера к входу отношения не имеет: `fetch_token` так не отказывает.
            api::ApiError::BadOrganizerSecret => Self::Handshake(error.text()),
            api::ApiError::BadResponse => Self::Handshake("сервис вернул нечитаемый ответ".to_string()),
        }
    }

    /// Сообщение для окна.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Unavailable => "Сервер недоступен".to_string(),
            Self::InvalidLink => "Ссылка неверна. Попросите её у участников сервера.".to_string(),
            Self::Handshake(cause) => format!("Не удалось войти в комнату: {cause}"),
            Self::Status(code) => format!("Сервер вернул ошибку {code}"),
        }
    }

    /// «Повторить» показывается у всех отказов, кроме неверной ссылки: по ней повторять нечего.
    #[must_use]
    pub fn retryable(&self) -> bool {
        !matches!(self, Self::InvalidLink)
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
    Sharing(Sharing),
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
}

/// Берёт токен у сервиса по секрету ссылки и проводит встречу. Всё в одной tokio-задаче.
/// `audio` — общее платформенное аудио приложения (`App::shared_audio`): сессия пользуется
/// им по `Arc` и не роняет — teardown инстанса отключает аудиоподсистему целиком.
/// `session` — номер встречи: конечные события (`Left`, `JoinFailed`) несут его, чтобы
/// окно отбрасывало запоздалые концы прежней встречи.
/// `warm` — тёплый тракт из лобби; при отказе входа он роняется вместе с задачей — лобби
/// после отказа строит свой тракт заново.
#[expect(
    clippy::too_many_arguments,
    reason = "стартовая задача сессии собирает разрозненные параметры запуска; сворачивать их в struct — отдельный шаг"
)]
#[must_use]
pub fn spawn(
    target: Target,
    name: String,
    microphone_on: bool,
    enhanced_noise_suppression_on: bool,
    warm: Option<WarmMic>,
    audio: Option<Arc<PlatformAudio>>,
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

        let (link, room_id) = (target.link.clone(), target.room_id.clone());
        let request = tokio::task::spawn_blocking(move || api::fetch_token(&link, &room_id, &name));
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
