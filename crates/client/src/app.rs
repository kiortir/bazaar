use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::mpsc;

use kiotalk_core::{APP_NAME, settings::Settings};

use crate::api::{self, Account, ApiError, Member, RoomMember, ServerBrief, ServerInfo};
use crate::audio::devices::{DeviceChoice, LobbyAudio};
use crate::session::{RecordingState, SessionCommand, UiEvent};
use crate::ui::screens::leave_ask::LeaveAsk;
use crate::ui::screens::lobby::Lobby;
use crate::ui::screens::login::Login;
use crate::ui::screens::profile::Profile;
use crate::ui::screens::room::dialogs::ExitQuestion;
use crate::ui::screens::room::{Room, RoomMedia};
use crate::ui::screens::servers::Servers;
use crate::ui::toasts::Toasts;
use crate::update::{self, UpdateUi};

pub(crate) mod actions;
#[cfg(windows)]
mod devices;
pub(crate) mod events;
#[cfg(windows)]
mod recognition;
pub(crate) mod window;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod scenarios;

#[cfg(test)]
mod testkit;

/// Столько окно ждёт выхода из встречи после подтверждения: не отпустила — закрывается и так.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// Кулдаун между попытками подъёма аудиоподсистемы: отказ не означает отказ навсегда
/// (аудиосервис Windows мог ещё подниматься при старте системы).
const AUDIO_RETRY_AFTER: Duration = Duration::from_secs(5);

/// Столько ждёт ответ фоновая попытка: не ответила — попытка считается зависшей
/// (те же виснущие вызовы ADM, что в инциденте 2026-11-27).
const ATTEMPT_DEAD_AFTER: Duration = Duration::from_secs(10);

/// Столько зависших попыток подряд пережидается: дальше новые не заводятся до
/// пересборки лобби (`lobby_audio` обнуляет счётчик) — по образцу `MAX_DEAD_REQUESTS`.
const MAX_DEAD_ATTEMPTS: u32 = 3;

/// Решение о попытке подъёма аудиоподсистемы: не чаще раза в `AUDIO_RETRY_AFTER`.
struct AudioRetry {
    /// Момент следующей разрешённой попытки.
    next_at: Instant,
}

impl AudioRetry {
    fn due(&self, now: Instant) -> bool {
        now >= self.next_at
    }

    fn postpone(&mut self, now: Instant) {
        self.next_at = now + AUDIO_RETRY_AFTER;
    }
}

/// Подключение аудиоустройств в лобби и комнате.
enum AudioAction {
    /// Подсистема уже есть в `App` — подключить к лобби.
    AttachExisting,
    /// Завести фоновую попытку `PlatformAudio::new`.
    SpawnAttempt,
    /// Попытка в полёте — ждать ответа.
    WaitForAttempt,
    /// Кулдаун не вышел (или лобби без аудио не ждёт подсистему) — ждать срока.
    RetryLater,
}

/// Окно смены пароля (Р15, OW-24): сервис отзывает все сессии учётки, и 401
/// остальных запросов в этом окне — от старого токена, а не конец сессии.
/// Машина вместо булевых флагов: окно живёт в `App`, а не в открытом диалоге.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasswordWindow {
    /// Смены пароля нет.
    None,
    /// Запрос смены пароля в полёте: диалог можно закрыть, окно остаётся.
    Changing,
    /// Смена прошла, идёт авто-перелогин (следующий `ApiOutcome::Login` — его ответ).
    Relogining,
}

/// Чья попытка входа: ручной вход с экрана «Вход» или авто-перелогин после
/// смены пароля (Р15). Ответ применяется только своей попытке: поздний ответ
/// перелогина не завершает «Подключаемся…» ручного входа и наоборот. `pub(crate)`:
/// тип в сигнатуре видимого из `actions` запроса `request_login`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoginAttempt {
    Manual,
    Relogin,
}

/// Ответ сервиса на запрос окна (Р8–Р10): один канал `api_tx`/`api_rx` вместо
/// отдельных каналов каждого запроса.
#[derive(Debug)]
enum ApiOutcome {
    /// Ответ на «Войти» и на авто-перелогин после смены пароля (Р15): чья это
    /// попытка, несёт `attempt`. `base` — адрес, куда ушёл запрос: токен
    /// сохраняется с ним, а не с полем экрана, которое редактируется, пока идёт
    /// «Подключаемся…» (Р9).
    Login {
        base: String,
        attempt: LoginAttempt,
        result: Result<api::Login, ApiError>,
    },
    /// Ответ молчаливой проверки `/api/me` при запуске и на «Повторить».
    Me(Result<Account, ApiError>),
    /// Ответ списка «Ваших серверов».
    Servers(Result<Vec<ServerBrief>, ApiError>),
    /// Ответ на открытие сервера: `server` — чей запрос был (поздний ответ чужого
    /// клика открытый сервер не трогает, потеря доступа применяется к своему).
    View {
        server: String,
        result: Result<ServerInfo, ApiError>,
    },
    /// Ответ опроса «кто в комнате».
    RoomPoll {
        server: String,
        result: Result<Vec<RoomMember>, ApiError>,
    },
    /// Ответ смены отображаемого имени (Р15).
    Name(Result<Account, ApiError>),
    /// Ответ смены пароля (Р15): `new` — пароль для авто-перелогина, сервис отзывает
    /// все сессии учётки.
    Password { new: String, result: Result<(), ApiError> },
    /// Ответ на покидание сервера (Р16): `server` — чей запрос был.
    Leave {
        server: String,
        result: Result<(), ApiError>,
    },
}

/// Уходящее действие из комнаты (Р16): намерение, исполнение которого отложено до
/// конца встречи (`UiEvent::Left`) — встреча закрывается существующей командой
/// `SessionCommand::Leave`, и только после её конца окно переходит дальше.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingLeave {
    /// «К серверам»: комната → «Ваши серверы».
    ToServers,
    /// «Покинуть сервер»: комната → лобби → удаление из состава.
    LeaveServer,
    /// «Выйти из учётной записи»: комната → «Вход», logout фоном.
    SignOut,
}

#[expect(
    clippy::large_enum_variant,
    reason = "машина состояний экрана: вариант — экран целиком со своим состоянием, бокчить ради выравнивания размера нет смысла"
)]
enum Screen {
    /// «Вход»: без токена — первый запуск или сессия кончилась.
    Login(Login),
    /// «Ваши серверы»: список с сервиса.
    Servers(Servers),
    /// Сервис ответил на открытие: лобби, из него — вход в комнату.
    Server(ServerState),
}

/// Состояние открытого сервера: идентификатор, имя, постоянный состав и что на
/// экране — лобби или комната.
struct ServerState {
    id: String,
    name: String,
    /// Состав из ответа на открытие (Р11): лобби строится с ним и после комнаты —
    /// пока сервер не закрыт, список постоянный.
    members: Vec<Member>,
    view: ServerView,
}

#[expect(
    clippy::large_enum_variant,
    reason = "машина состояний вида сервера: комната несёт медиа и списки целиком, бокчить ради выравнивания размера нет смысла"
)]
enum ServerView {
    Lobby(Lobby),
    Room(Room),
}

/// Желаемый вид окна по экрану (P5): заголовок, размер, минимум.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DesiredWindow {
    title: String,
    size: (f32, f32),
    min: (f32, f32),
}

pub struct App {
    /// Runtime в `Option`: при выходе он выключается с тайм-аутом (`Drop`), а не ждёт
    /// зависшую задачу вечно. `None` — только после `Drop`.
    rt: Option<tokio::runtime::Runtime>,
    /// Просит окно перерисоваться, когда из сессии пришёл кадр экрана; буфер обмена.
    ctx: egui::Context,
    /// Кадры показа и курсор, общие с сессией: у каждой встречи свои.
    media: RoomMedia,
    /// Открыт вопрос о выходе во время записи.
    question: Option<ExitQuestion>,
    tx: mpsc::UnboundedSender<UiEvent>,
    rx: mpsc::UnboundedReceiver<UiEvent>,
    /// Ответы сервиса на запросы машины экранов (`ApiOutcome`).
    api_tx: mpsc::UnboundedSender<ApiOutcome>,
    api_rx: mpsc::UnboundedReceiver<ApiOutcome>,
    /// Канал команд текущей сессии; `None`, пока встречи нет.
    commands: Option<mpsc::UnboundedSender<SessionCommand>>,
    settings: Settings,
    settings_path: PathBuf,
    /// Учётная запись сессии: приходит с входом или молчаливой проверкой `/api/me`.
    /// Пока её нет, строки пользователя не на чём рисовать (Р8).
    account: Option<Account>,
    /// Открыт диалог «Профиль» (Р15): живёт поверх любого экрана, как вопрос о выходе.
    profile: Option<Profile>,
    #[cfg(windows)]
    devices: devices::State,
    #[cfg(windows)]
    recognition: Option<recognition::Setup>,
    /// Окно смены пароля (Р15, OW-24): `Changing` — запрос в полёте, `Relogining` —
    /// авто-перелогин. Живёт в `App`, а не в открытом диалоге, — окно не «теряется»,
    /// если диалог закрыли, не дожидаясь ответа.
    password_window: PasswordWindow,
    /// Уходящее действие из комнаты (Р16): намерение ждёт конца встречи; в лобби —
    /// намерение под открытым подтверждением «Покинуть сервер?».
    pending: Option<PendingLeave>,
    /// Открыт диалог «Покинуть сервер?» (У5 5.6): живёт поверх экрана сервера, как
    /// вопрос о выходе.
    leave_ask: Option<LeaveAsk>,
    /// Сессия учётной записи кончилась во время встречи (401, Р16): после `Left` —
    /// принудительный выход без сообщений.
    forced_sign_out: bool,
    /// Последний список серверов с сервиса в порядке привычки (последний открытый
    /// первый): «К серверам» показывает его сразу, без сети (Р10).
    known_servers: Vec<ServerBrief>,
    screen: Screen,
    /// Выбор устройств: селекты лобби и комнаты пишут его, вход в комнату применяет
    /// к сессии. Живёт до закрытия приложения и в `config.toml` не пишется (решение 10).
    choice: DeviceChoice,
    /// Платформенное аудио — одно на всё приложение: его получают лобби и сессия комнаты
    /// по `Arc`, и его нельзя ронять — при уничтожении инстанса livekit отключает
    /// аудиоподсистему целиком, и следующий запрос устройств зависает навсегда
    /// (инцидент 2026-11-27, «вис при выходе из комнаты»).
    shared_audio: Option<Arc<livekit::prelude::PlatformAudio>>,
    /// Быстрый вход мог опередить запуск аудио. Подсистему ждёт только текущая встреча.
    room_audio: Option<tokio::sync::oneshot::Sender<Arc<livekit::prelude::PlatformAudio>>>,
    /// Момент следующей разрешённой попытки подъёма аудиоподсистемы.
    audio_retry: AudioRetry,
    /// Приёмник фоновой попытки `PlatformAudio::new`; `None` — попытки в полёте нет.
    audio_attempt: Option<std::sync::mpsc::Receiver<Result<Arc<livekit::prelude::PlatformAudio>, String>>>,
    /// Момент ухода попытки в полёте: по нему попытка признаётся зависшей (`ATTEMPT_DEAD_AFTER`).
    audio_attempted_at: Option<Instant>,
    /// Сколько зависших попыток подряд: превышение `MAX_DEAD_ATTEMPTS` останавливает новые попытки.
    audio_dead: u32,
    /// Короткие уведомления внизу слева.
    toasts: Toasts,
    /// Применённый вид окна: команды шлются только при смене экрана.
    window: Option<DesiredWindow>,
    /// Выход подтверждён, но встречу ещё не отпустило: закроемся не позже этого момента.
    exit_by: Option<Instant>,
    /// Окно закрывается: записи больше нет, файлы закрыты.
    closing: bool,
    /// Номер текущей встречи: конечные события (`Left`, `JoinFailed`) несут его, и поздний
    /// конец прежней встречи отбрасывается, а не выкидывает из новой.
    session_seq: u64,
    /// Последнее применённое поколение показа: события старее отбрасываются (OW-13).
    sharing_generation: u64,
    /// Обновление (§6): тихая проверка при старте, диалог предложения, установки и
    /// перезапуска. Живёт всю жизнь приложения, события приходят через `UiEvent`.
    update: UpdateUi,
}

impl App {
    /// Собирает приложение: тема, runtime, каналы окна и машина экранов.
    ///
    /// # Panics
    ///
    /// Паникует, если tokio-runtime не поднялся: без него приложение не живёт
    /// (conventions.md §11).
    #[must_use]
    pub fn new(ctx: egui::Context) -> Self {
        crate::ui::theme::install(&ctx);
        #[expect(
            clippy::expect_used,
            reason = "старт приложения: без runtime продолжать бессмысленно (conventions.md §11)"
        )]
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("не удалось запустить tokio");
        #[cfg(windows)]
        rt.spawn_blocking(|| {
            if let Some(dir) = dirs::data_local_dir() {
                let _ = crate::transfer::payload::cleanup(&dir.join(APP_NAME));
            }
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let (api_tx, api_rx) = mpsc::unbounded_channel();

        let settings_path = user_config_path();
        let (settings, settings_error) = match Settings::load(&settings_path) {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(error.to_string())),
        };
        let mut app = Self {
            rt: Some(rt),
            ctx,
            media: RoomMedia::default(),
            question: None,
            tx,
            rx,
            api_tx,
            api_rx,
            commands: None,
            settings,
            settings_path,
            account: None,
            profile: None,
            #[cfg(windows)]
            devices: devices::State::default(),
            #[cfg(windows)]
            recognition: None,
            password_window: PasswordWindow::None,
            pending: None,
            leave_ask: None,
            forced_sign_out: false,
            known_servers: Vec::new(),
            screen: Screen::Login(Login::default()),
            choice: DeviceChoice::default(),
            shared_audio: None,
            room_audio: None,
            audio_retry: AudioRetry {
                next_at: Instant::now(),
            },
            audio_attempt: None,
            audio_attempted_at: None,
            audio_dead: 0,
            toasts: Toasts::default(),
            window: None,
            exit_by: None,
            closing: false,
            session_seq: 0,
            sharing_generation: 0,
            update: UpdateUi::Idle,
        };
        // Файл настроек не читается: пользователь узнаёт об этом тостом, дальше — пустой список.
        if let Some(error) = settings_error {
            log::warn!("{error}");
            app.toasts.push(error);
        }
        app.spawn_update_check();
        #[cfg(windows)]
        app.rt().spawn_blocking(crate::recognition::catalog::install::recover);
        app.launch();
        app
    }

    /// Runtime приложения. `None` — только внутри `Drop` (после `take`), при живом
    /// приложении runtime есть всегда.
    fn rt(&self) -> &tokio::runtime::Runtime {
        #[expect(
            clippy::expect_used,
            reason = "инвариант: None появляется только в Drop, когда приложение уже умирает"
        )]
        self.rt.as_ref().expect("runtime жив, пока живо приложение")
    }

    /// Запуск (Р8): без токена — «Вход» с предзаполненным адресом; с токеном — «Ваши
    /// серверы» со строкой загрузки и молчаливая проверка `/api/me` (список придёт
    /// следом; 401 молча стирает токен, сетевой сбой оставляет «Повторить»).
    fn launch(&mut self) {
        if self.settings.session_token.is_empty() {
            self.screen = Screen::Login(Login {
                service_url: self.settings.service_url.clone(),
                ..Login::default()
            });
            return;
        }
        self.screen = Screen::Servers(Servers::default());
        self.request_me();
    }

    /// Тихая проверка обновлений при старте (§6): мусор прежней установки (`<exe>.old`)
    /// убирается best-effort, запрос уходит в блокирующем потоке; положительный ответ —
    /// событие `UpdateFound`. Одна проверка на всю жизнь приложения; выключенная
    /// настройкой `update_check_on` проверка не запускается вовсе.
    fn spawn_update_check(&self) {
        if let Ok(exe) = std::env::current_exe() {
            update::cleanup_old(&exe);
        }
        if !self.settings.update_check_on {
            return;
        }
        let tx = self.tx.clone();
        self.rt().spawn(async move {
            let offer = tokio::task::spawn_blocking(move || update::run_check(update::UPDATE_API_URL))
                .await
                .ok()
                .flatten();
            if let Some(offer) = offer {
                let _ = tx.send(UiEvent::UpdateFound {
                    version: offer.version,
                    notes: offer.notes,
                });
            }
        });
    }

    /// Идёт ли запись прямо сейчас: её нельзя оборвать закрытием окна без вопроса.
    fn recording_active(&self) -> bool {
        matches!(
            &self.screen,
            Screen::Server(state) if matches!(&state.view, ServerView::Room(view) if matches!(view.recording, RecordingState::Active { .. }))
        )
    }

    /// Комната открытой встречи, если она на экране.
    fn room_view(&mut self) -> Option<&mut Room> {
        match &mut self.screen {
            Screen::Server(state) => match &mut state.view {
                ServerView::Room(view) => Some(view),
                ServerView::Lobby(_) => None,
            },
            _ => None,
        }
    }

    /// Платформенное аудио: только читает общий инстанс. Создание — целиком фоновая
    /// попытка в `poll_audio` (единственный писатель `shared_audio`): синхронный вызов
    /// ADM из UI-потока виснет в teardown-гонке (инцидент 2026-11-27), а пока попытка
    /// в полёте, SDK держит глобальный мьютекс ADM — второй вызов ждал бы его вечно.
    fn platform_audio(&mut self) -> Option<Arc<livekit::prelude::PlatformAudio>> {
        self.shared_audio.as_ref().map(Arc::clone)
    }

    /// Сессия может начать работу до готовности аудио. Выход или новый вход
    /// закрывает прежний канал, не затрагивая общую подсистему.
    fn audio_for_room(&mut self) -> crate::session::RoomAudio {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.room_audio = Some(tx);
        self.deliver_room_audio();
        rx
    }

    fn deliver_room_audio(&mut self) {
        if let Some(audio) = &self.shared_audio {
            if let Some(tx) = self.room_audio.take() {
                let _ = tx.send(audio.clone());
            }
        } else if self.audio_dead >= MAX_DEAD_ATTEMPTS {
            // Закрытие канала сообщает сессии об окончательном отказе.
            self.room_audio = None;
        }
    }

    /// Продолжаем начатую в лобби попытку и повторы после входа в комнату.
    fn audio_action(&self, now: Instant) -> AudioAction {
        let needs_audio = match &self.screen {
            Screen::Server(state) => match &state.view {
                // Во время входа тракт уже передан встрече. Второй микрофон лобби не нужен.
                ServerView::Lobby(lobby) if !lobby.joining => lobby.audio.as_ref().is_some_and(LobbyAudio::needs_audio),
                ServerView::Lobby(_) | ServerView::Room(_) => self.shared_audio.is_none(),
            },
            Screen::Servers(_) | Screen::Login(_) => false,
        };
        if !needs_audio {
            return AudioAction::RetryLater;
        }
        if self.audio_attempt.is_some() {
            return AudioAction::WaitForAttempt;
        }
        if self.shared_audio.is_some() {
            return AudioAction::AttachExisting;
        }
        if self.audio_dead >= MAX_DEAD_ATTEMPTS {
            return AudioAction::RetryLater;
        }
        if self.audio_retry.due(now) {
            AudioAction::SpawnAttempt
        } else {
            AudioAction::RetryLater
        }
    }

    /// Кадр аудиоподсистемы: собирает ответ фоновой попытки (даже если лобби ушло —
    /// подсистема одна на приложение) и подключает готовую подсистему к живому лобби.
    /// Сама попытка — отдельным потоком: синхронный вызов ADM из UI-потока виснет
    /// в гонке с teardown (см. `LobbyAudio::request_devices`).
    fn poll_audio(&mut self) {
        // 1. Зависшая попытка (молчит дольше ATTEMPT_DEAD_AFTER) снимается как отказ:
        // «в полёте» не должно зависать вечно.
        if let Some(at) = self.audio_attempted_at {
            if at.elapsed() > ATTEMPT_DEAD_AFTER {
                self.abandon_attempt("поток попытки аудио не ответил вовремя");
            }
        }
        // 2. Ответ попытки, если она в полёте.
        if let Some(rx) = self.audio_attempt.take() {
            match rx.try_recv() {
                Ok(Ok(audio)) => {
                    log::info!("аудиоподсистема запущена");
                    self.shared_audio = Some(audio);
                    self.audio_attempted_at = None;
                    self.audio_dead = 0;
                }
                Ok(Err(error)) => self.fail_attempt(&error),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.abandon_attempt("поток попытки аудио завершился без ответа");
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    // Ответа ещё нет: попытка остаётся в полёте.
                    self.audio_attempt = Some(rx);
                }
            }
        }
        self.deliver_room_audio();
        // 3. Действие кадра.
        match self.audio_action(Instant::now()) {
            AudioAction::AttachExisting => {
                let (microphone_on, enhanced) =
                    (self.settings.microphone_on, self.settings.enhanced_noise_suppression_on);
                let Some(shared) = self.shared_audio.as_ref().map(Arc::clone) else {
                    return;
                };
                let _guard = self.rt().enter();
                if let Screen::Server(state) = &mut self.screen {
                    if let ServerView::Lobby(lobby) = &mut state.view {
                        if let Some(audio) = lobby.audio.as_mut() {
                            audio.attach_audio(shared, microphone_on, enhanced);
                        }
                    }
                }
            }
            AudioAction::SpawnAttempt => {
                self.audio_retry.postpone(Instant::now());
                let (tx, rx) = std::sync::mpsc::channel();
                self.audio_attempt = Some(rx);
                self.audio_attempted_at = Some(Instant::now());
                std::thread::spawn(move || {
                    let result = livekit::prelude::PlatformAudio::new()
                        .map(|audio| {
                            disable_sdk_audio_processing(&audio);
                            Arc::new(audio)
                        })
                        .map_err(|error| error.to_string());
                    let _ = tx.send(result);
                });
            }
            AudioAction::WaitForAttempt | AudioAction::RetryLater => {}
        }
    }

    /// Отказ попытки с ответом об ошибке. Первый отказ — `warn`, повторы — `debug`:
    /// постоянно отказавшая подсистема (нет аудиоустройств — ВМ, RDP) шумела бы каждые 5 с.
    fn fail_attempt(&mut self, error: &str) {
        if self.audio_dead == 0 {
            log::warn!("аудиоподсистема не поднялась: {error}");
        } else {
            log::debug!("аудиоподсистема не поднялась (повтор): {error}");
        }
        self.audio_attempted_at = None;
        self.audio_dead += 1;
        self.audio_retry.postpone(Instant::now());
    }

    /// Зависшая попытка: поток умер или молчит дольше `ATTEMPT_DEAD_AFTER`. Снимается
    /// как отказ — «в полёте» не должно зависать вечно.
    fn abandon_attempt(&mut self, reason: &str) {
        if self.audio_dead == 0 {
            log::warn!("{reason}");
        } else {
            log::debug!("{reason} (повтор)");
        }
        self.audio_attempt = None;
        self.audio_attempted_at = None;
        self.audio_dead += 1;
        self.audio_retry.postpone(Instant::now());
    }

    /// Аудио лобби: тракт стартует в tokio-контексте поверх общего платформенного аудио.
    /// Выбор устройств восстанавливается — он живёт, пока открыто приложение (решение 10).
    fn lobby_audio(&mut self) -> LobbyAudio {
        self.room_audio = None;
        // Новое лобби — новая серия попыток: счётчик зависших сбрасывается.
        self.audio_dead = 0;
        let audio = self.platform_audio();
        // Guard держим до конца start: тракт спавнит задачи из текущего контекста.
        let _guard = self.rt().enter();
        let mut lobby = LobbyAudio::start(
            self.settings.microphone_on,
            self.settings.enhanced_noise_suppression_on,
            audio,
        );
        lobby.select_microphone(self.choice.microphone.clone());
        lobby.select_output(self.choice.output.clone());
        // Не переключившееся устройство (исчезло) из выбора уходит: выбор — то, что звучит.
        self.choice = lobby.choice.clone();
        lobby
    }

    fn send_command(&mut self, command: SessionCommand) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    fn in_room(&self) -> bool {
        matches!(&self.screen, Screen::Server(state) if matches!(state.view, ServerView::Room(_)))
    }

    fn save_settings(&mut self) {
        if let Err(error) = self.settings.save(&self.settings_path) {
            log::warn!("{error}");
        }
    }
}

/// Выключает обработку звука SDK (built-in Windows AEC, AGC, NS): весь тракт микрофона свой
/// (`audio/tract.rs`), на источнике SDK обработка и так выключена. Порядок `PlatformAudio::new`
/// стартует запись до конфигурации обработки, а ADM отказывается менять built-in AEC после
/// инициализации записи (`audio_device_core_win.cc`, `EnableBuiltInAEC`): включённый движком
/// WebRTC при создании фабрики AEC застревает навсегда, и каждый старт записи при неактивном
/// playout падает («Playout must be started before recording when using the built-in AEC») —
/// включение микрофона поднимается со второй попытки. Останавливаем запись и выключаем
/// обработку, пока запись не инициализирована.
///
/// Запись ADM после этого не возобновляем: SDK сам инициализирует и запускает её при входе
/// в комнату, а нашему тракту (свой WASAPI-захват → `NativeAudioSource`) она не нужна вовсе.
/// Шум libwebrtc при входе в комнату («Playout must be started…», «Attempt to set Windows
/// AEC…») — внутренняя политика контроллера ADM, он пере-включает AEC при создании
/// `PeerConnection` независимо от нашей конфигурации; из публичного API недостижимо (проверено
/// на livekit 0.12.0/0.12.1), на звук не влияет.
fn disable_sdk_audio_processing(audio: &livekit::prelude::PlatformAudio) {
    if let Err(error) = audio.stop_recording() {
        log::warn!("аудиоподсистема: останов записи: {error}");
    }
    let options = livekit::prelude::AudioProcessingOptions {
        echo_cancellation: false,
        noise_suppression: false,
        auto_gain_control: false,
        ..Default::default()
    };
    if let Err(error) = audio.configure_audio_processing(options) {
        log::warn!("аудиоподсистема: конфигурация обработки: {error}");
    }
}

impl Drop for App {
    fn drop(&mut self) {
        #[cfg(windows)]
        self.reset_devices();
        // Встреча, зависшая в синхронном вызове ADM (инцидент 2026-11-27), иначе держит
        // выключение runtime вечно — процесс не завершается после закрытия окна. Даём
        // задачам срок на предсказуемый конец (conventions.md §13), остальных бросаем:
        // окно закрыто, дособиравшиеся задачи свои концы уже не покажут.
        let Some(rt) = self.rt.take() else { return };
        rt.shutdown_timeout(Duration::from_secs(2));
    }
}

/// `%APPDATA%\kiotalk\config.toml`; на других системах — каталог настроек пользователя.
fn user_config_path() -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var_os("APPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
        return base.join(APP_NAME).join("config.toml");
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => std::env::home_dir().unwrap_or_else(std::env::temp_dir).join(".config"),
    };
    base.join(APP_NAME).join("config.toml")
}
