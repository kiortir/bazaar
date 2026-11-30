use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use kiotalk_core::{
    APP_NAME,
    link::{Link, service_base},
    settings::Settings,
};
use tokio::sync::mpsc;

use crate::api::{ApiError, Created, ServerInfo};
use crate::audio::devices::{DeviceChoice, LobbyAudio};
use crate::session::{RecordingState, SessionCommand, UiEvent};
use crate::ui::screens::connect::Connect;
use crate::ui::screens::lobby::Lobby;
use crate::ui::screens::room::dialogs::ExitQuestion;
use crate::ui::screens::room::{Room, RoomMedia};
use crate::ui::screens::servers::{Servers, Status};
use crate::ui::toasts::Toasts;

pub(crate) mod actions;
pub(crate) mod events;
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

/// Что кадру делать с лобби без подсистемы.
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

/// Ответ сервиса на проверку ссылки при запуске и «Повторить»: из фоновой задачи в окно.
/// `link` — какую ссылку проверяли: пока ответ шёл, экран мог смениться.
struct LookupOutcome {
    link: Link,
    result: Result<ServerInfo, ApiError>,
}

/// Ответ сервиса на проверку ссылки на экране «Добавить сервер»: экран сам отбрасывает
/// ответы про другие ссылки, окну достаточно вернуть пару.
type CheckOutcome = (Link, Result<ServerInfo, ApiError>);

/// Ответ опроса лобби: список участников комнаты.
struct ParticipantsOutcome {
    room_id: String,
    result: Result<Vec<crate::api::ApiParticipant>, ApiError>,
}

#[expect(
    clippy::large_enum_variant,
    reason = "машина состояний экрана: вариант — экран целиком со своим состоянием, бокчить ради выравнивания размера нет смысла"
)]
enum Screen {
    Servers(Servers),
    Connect(Connect),
    /// Сервис признал ссылку: лобби, из него — вход в комнату.
    Server(ServerState),
}

/// Состояние открытого сервера: ссылка, сведения сервиса и что на экране — лобби или комната.
struct ServerState {
    link: Link,
    info: ServerInfo,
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
    /// Ответы сервиса на проверку ссылки при запуске и «Повторить».
    lookup_tx: mpsc::UnboundedSender<LookupOutcome>,
    lookup_rx: mpsc::UnboundedReceiver<LookupOutcome>,
    /// Ответы сервиса на проверку ссылки на экране «Добавить сервер».
    check_tx: mpsc::UnboundedSender<CheckOutcome>,
    check_rx: mpsc::UnboundedReceiver<CheckOutcome>,
    /// Ответы опроса лобби.
    participants_tx: mpsc::UnboundedSender<ParticipantsOutcome>,
    participants_rx: mpsc::UnboundedReceiver<ParticipantsOutcome>,
    /// Ответы сервиса на создание сервера.
    created_tx: mpsc::UnboundedSender<Result<Created, ApiError>>,
    created_rx: mpsc::UnboundedReceiver<Result<Created, ApiError>>,
    /// Канал команд текущей сессии; `None`, пока встречи нет.
    commands: Option<mpsc::UnboundedSender<SessionCommand>>,
    settings: Settings,
    settings_path: PathBuf,
    screen: Screen,
    /// Состояние экрана «Добавить сервер» между посещениями: «Назад» и повторное
    /// «Добавить сервер» сохраняют уже введённое (зонтик, шаг 2, п. 4).
    connect: Option<Connect>,
    /// Ссылка, ушедшая в последнюю проверку при запуске или «Повторить»: её ждёт ответ.
    pending_link: Option<Link>,
    /// Выбор устройств: селекты лобби и комнаты пишут его, вход в комнату применяет
    /// к сессии. Живёт до закрытия приложения и в `config.toml` не пишется (решение 10).
    choice: DeviceChoice,
    /// Платформенное аудио — одно на всё приложение: его получают лобби и сессия комнаты
    /// по `Arc`, и его нельзя ронять — при уничтожении инстанса livekit отключает
    /// аудиоподсистему целиком, и следующий запрос устройств зависает навсегда
    /// (инцидент 2026-11-27, «вис при выходе из комнаты»).
    shared_audio: Option<Arc<livekit::prelude::PlatformAudio>>,
    /// Момент следующей разрешённой попытки подъёма аудиоподсистемы.
    audio_retry: AudioRetry,
    /// Приёмник фоновой попытки `PlatformAudio::new`; `None` — попытки в полёте нет.
    audio_attempt: Option<std::sync::mpsc::Receiver<Result<Arc<livekit::prelude::PlatformAudio>, String>>>,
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
        let (tx, rx) = mpsc::unbounded_channel();
        let (lookup_tx, lookup_rx) = mpsc::unbounded_channel();
        let (check_tx, check_rx) = mpsc::unbounded_channel();
        let (participants_tx, participants_rx) = mpsc::unbounded_channel();
        let (created_tx, created_rx) = mpsc::unbounded_channel();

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
            lookup_tx,
            lookup_rx,
            check_tx,
            check_rx,
            participants_tx,
            participants_rx,
            created_tx,
            created_rx,
            commands: None,
            settings,
            settings_path,
            screen: Screen::Servers(Servers::default()),
            connect: None,
            pending_link: None,
            choice: DeviceChoice::default(),
            shared_audio: None,
            audio_retry: AudioRetry {
                next_at: Instant::now(),
            },
            audio_attempt: None,
            toasts: Toasts::default(),
            window: None,
            exit_by: None,
            closing: false,
            session_seq: 0,
        };
        // Файл настроек не читается: пользователь узнаёт об этом тостом, дальше — пустой список.
        if let Some(error) = settings_error {
            log::warn!("{error}");
            app.toasts.push(error);
        }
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

    /// Запуск (8.4, решение 3): пустой список — «Ваши серверы»; с серверами — окно
    /// открывается проверкой ссылки первого: её ответ и откроет лобби.
    fn launch(&mut self) {
        self.screen = Screen::Servers(Servers::default());
        let Some(first) = self.settings.servers.first().cloned() else {
            return;
        };
        match Link::parse(&first.url) {
            Ok(link) => self.check_link(link),
            Err(_) => self.dead_link(&first.url),
        }
    }

    /// Проверка ссылки сервиса при запуске, входе по строке списка и «Повторить»:
    /// запрос на канал, экран показывает «Проверяем ссылку…», пока не придёт ответ.
    fn check_link(&mut self, link: Link) {
        self.pending_link = Some(link.clone());
        if let Screen::Servers(servers) = &mut self.screen {
            servers.status = Status::Checking;
        }
        let tx = self.lookup_tx.clone();
        self.rt().spawn(async move {
            let checked = link.clone();
            let result = tokio::task::spawn_blocking(move || crate::api::fetch_server(&checked))
                .await
                .unwrap_or(Err(ApiError::BadResponse));
            let _ = tx.send(LookupOutcome { link, result });
        });
    }

    /// Ссылка последней проверки при запуске или «Повторить»; `None`, пока проверки нет.
    #[cfg(test)]
    fn pending_link(&self) -> Option<Link> {
        self.pending_link.clone()
    }

    /// Ссылка из списка настроек не читается: она могла испортиться только в файле,
    /// отредактированном руками, — показывает тот же отказ, что и сервис. Разбираемой
    /// ссылки нет, поэтому в строке состояния заглушка с пустым секретом: «Повторить»
    /// повторит проверку и снова честно покажет отказ.
    fn dead_link(&mut self, url: &str) {
        let link = Link {
            base: service_base(url).unwrap_or_default(),
            secret: String::new(),
        };
        if let Screen::Servers(servers) = &mut self.screen {
            servers.status = Status::Failed {
                link,
                error: ApiError::InvalidLink,
            };
        }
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

    /// Платформенное аудио: создаётся один раз на всё приложение. `None` — подсистема
    /// не открылась (причина в журнале); отказ не навсегда — следующая попытка разрешена
    /// по кулдауну `AUDIO_RETRY_AFTER` (см. `poll_audio`).
    fn platform_audio(&mut self) -> Option<Arc<livekit::prelude::PlatformAudio>> {
        if let Some(audio) = &self.shared_audio {
            return Some(Arc::clone(audio));
        }
        let now = Instant::now();
        if !self.audio_retry.due(now) {
            return None;
        }
        self.audio_retry.postpone(now);
        let _guard = self.rt().enter();
        match livekit::prelude::PlatformAudio::new() {
            Ok(audio) => {
                log::info!("аудиоподсистема запущена");
                disable_sdk_audio_processing(&audio);
                Some(Arc::new(audio))
            }
            Err(error) => {
                log::warn!("аудиоустройства недоступны: {error}");
                None
            }
        }
    }

    /// Что этому кадру делать с подсистемой: `WaitForAttempt` тоже вне лобби — ответ
    /// попытки собирает `poll_audio` независимо от экрана.
    fn audio_action(&self, now: Instant) -> AudioAction {
        let lobby_needs_audio = match &self.screen {
            Screen::Server(state) => match &state.view {
                ServerView::Lobby(lobby) => lobby.audio.as_ref().is_some_and(LobbyAudio::needs_audio),
                ServerView::Room(_) => false,
            },
            Screen::Servers(_) | Screen::Connect(_) => false,
        };
        if !lobby_needs_audio {
            return AudioAction::RetryLater;
        }
        if self.audio_attempt.is_some() {
            return AudioAction::WaitForAttempt;
        }
        if self.shared_audio.is_some() {
            return AudioAction::AttachExisting;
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
        // 1. Ответ попытки, если она в полёте.
        if let Some(rx) = self.audio_attempt.take() {
            match rx.try_recv() {
                Ok(Ok(audio)) => {
                    log::info!("аудиоподсистема запущена");
                    self.shared_audio = Some(audio);
                }
                Ok(Err(error)) => {
                    log::warn!("аудиоподсистема не поднялась: {error}");
                    self.audio_retry.postpone(Instant::now());
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    log::warn!("поток попытки аудио завершился без ответа");
                    self.audio_retry.postpone(Instant::now());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    // Ответа ещё нет: попытка остаётся в полёте.
                    self.audio_attempt = Some(rx);
                }
            }
        }
        // 2. Действие кадра.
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

    /// Аудио лобби: тракт стартует в tokio-контексте поверх общего платформенного аудио.
    /// Выбор устройств восстанавливается — он живёт, пока открыто приложение (решение 10).
    fn lobby_audio(&mut self) -> LobbyAudio {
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
