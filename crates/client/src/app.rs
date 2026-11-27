use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use kiotalk_core::{
    APP_NAME,
    link::{Link, service_base},
    settings::Settings,
};
use tokio::sync::mpsc;

use crate::api::{ApiError, Created, ServerInfo};
use crate::ui::screens::connect::{Connect, ConnectAction};
use crate::audio::devices::{DeviceChoice, LobbyAudio};
use crate::ui::screens::room::dialogs::{self, ExitQuestion};
use crate::ui::screens::connect::check::LinkCheck;
use crate::ui::screens::lobby::{Lobby, LobbyAction, Poll};
use crate::ui::screens::room::{Room, RoomAction, RoomMedia};
use crate::share::capture::CaptureTarget;
use crate::ui::screens::servers::{Servers, ServersAction, Status};
use crate::session::{self, CONNECTION_CONNECTED, JoinError, RecordingState, SessionCommand, SessionSink, Sharing, Target, UiEvent};
use crate::ui::toasts::{self, Toasts};

/// Столько окно ждёт выхода из встречи после подтверждения: не отпустила — закрывается и так.
const EXIT_GRACE: Duration = Duration::from_secs(5);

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

enum ServerView {
    Lobby(Lobby),
    Room(Room),
}

/// Желаемый вид окна по экрану (P5): заголовок, размер, минимум.
#[derive(Clone, Debug, PartialEq)]
struct DesiredWindow {
    title: String,
    size: (f32, f32),
    min: (f32, f32),
}

pub struct App {
    rt: tokio::runtime::Runtime,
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
    /// Короткие уведомления внизу слева.
    toasts: Toasts,
    /// Применённый вид окна: команды шлются только при смене экрана.
    window: Option<DesiredWindow>,
    /// Выход подтверждён, но встречу ещё не отпустило: закроемся не позже этого момента.
    exit_by: Option<Instant>,
    /// Окно закрывается: записи больше нет, файлы закрыты.
    closing: bool,
}

impl App {
    pub fn new(ctx: egui::Context) -> Self {
        crate::ui::theme::install(&ctx);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("не удалось запустить tokio");
        let (tx, rx) = mpsc::unbounded_channel();
        let (lookup_tx, lookup_rx) = mpsc::unbounded_channel();
        let (check_tx, check_rx) = mpsc::unbounded_channel();
        let (participants_tx, participants_rx) = mpsc::unbounded_channel();
        let (created_tx, created_rx) = mpsc::unbounded_channel();

        let settings_path = settings_path();
        let (settings, settings_error) = match Settings::load(&settings_path) {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(error.to_string())),
        };
        let mut app = Self {
            rt,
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
            toasts: Toasts::default(),
            window: None,
            exit_by: None,
            closing: false,
        };
        // Файл настроек не читается: пользователь узнаёт об этом тостом, дальше — пустой список.
        if let Some(error) = settings_error {
            log::warn!("{error}");
            app.toasts.push(error);
        }
        app.launch();
        app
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
        self.rt.spawn(async move {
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
        let link = Link { base: service_base(url).unwrap_or_default(), secret: String::new() };
        if let Screen::Servers(servers) = &mut self.screen {
            servers.status = Status::Failed { link, error: ApiError::InvalidLink };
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

    /// Аудио лобби: тракт и платформенное аудио стартуют в tokio-контексте. Выбор
    /// устройств восстанавливается — он живёт, пока открыто приложение (решение 10).
    fn lobby_audio(&mut self) -> LobbyAudio {
        let _guard = self.rt.enter();
        let mut audio = LobbyAudio::start(self.settings.microphone_on, self.settings.enhanced_noise_suppression_on);
        audio.select_microphone(self.choice.microphone.clone());
        audio.select_output(self.choice.output.clone());
        // Не переключившееся устройство (исчезло) из выбора уходит: выбор — то, что звучит.
        self.choice = audio.choice.clone();
        audio
    }

    fn send_command(&mut self, command: SessionCommand) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    fn pump_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.apply_event(event);
        }
        while let Ok(outcome) = self.lookup_rx.try_recv() {
            self.apply_lookup(outcome);
        }
        while let Ok((link, result)) = self.check_rx.try_recv() {
            if let Screen::Connect(connect) = &mut self.screen {
                connect.check.set_result(&link, &result);
            }
        }
        while let Ok(outcome) = self.participants_rx.try_recv() {
            self.apply_participants(outcome);
        }
        while let Ok(result) = self.created_rx.try_recv() {
            self.apply_created(result);
        }
    }

    fn apply_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Connected { room } => self.room_connected(room),
            UiEvent::ConnectionChanged(state) => {
                if let Some(view) = self.room_view() {
                    view.connection = state;
                }
            }
            UiEvent::Participants(rows) => {
                // Имена тостами после работы с комнатой: `room_view` занимает весь `self`.
                let ended = self.room_view().map(|view| {
                    let connected = view.connection == CONNECTION_CONNECTED;
                    // Конец чужого показа узнаётся по смене списка (6.2, 9.1).
                    let ended = view.participants_changed(rows, connected);
                    // Имя того, чей экран смотрят, остаётся и после выхода показывающего.
                    if let Some(row) = view.participants.iter().find(|row| Some(row.identity.as_str()) == view.watching.as_deref()) {
                        view.watched_name = Some(row.name.clone());
                    }
                    ended
                });
                for name in ended.unwrap_or_default() {
                    self.toasts.push(format!("{name} закончил(а) показ"));
                }
            }
            UiEvent::Devices { microphones, outputs, microphone, output } => {
                if let Some(view) = self.room_view() {
                    view.microphones = microphones;
                    view.outputs = outputs;
                    view.microphone = microphone.clone();
                    view.output = output.clone();
                }
                // Сессия отчиталась фактическим выбором (по спискам устройств) — он и
                // есть выбор приложения: лобби и следующий вход начнутся с него.
                self.choice = DeviceChoice { microphone, output };
            }
            UiEvent::Recording(state) => {
                if let Some(view) = self.room_view() {
                    view.recording = state;
                }
            }
            UiEvent::Recorders(names) => {
                if let Some(view) = self.room_view() {
                    let connected = view.connection == CONNECTION_CONNECTED;
                    for name in view.recorders_changed(names, connected) {
                        self.toasts.push(format!("{name} начал(а) запись"));
                    }
                }
            }
            UiEvent::EnhancedNoiseSuppression(on) => {
                // Тракт сам выключил улучшенное шумоподавление (ошибка) — окно синхронизируется.
                self.settings.enhanced_noise_suppression_on = on;
                self.save_settings();
                if let Some(view) = self.room_view() {
                    view.enhanced = on;
                }
            }
            UiEvent::CaptureSources(result) => {
                // Список нужен, только пока диалог его ждёт: после «Отмена» он окно не открывает.
                if let Some(view) = self.room_view() {
                    view.picker.listed(result);
                }
            }
            UiEvent::Sharing(sharing) => {
                // Показа нет: кадры своего превью больше не нужны.
                if !matches!(sharing, Sharing::Active(_) | Sharing::Starting) {
                    self.media.preview.clear();
                }
                if let Some(view) = self.room_view() {
                    view.sharing = sharing;
                }
            }
            UiEvent::Watching(identity) => {
                if let Some(view) = self.room_view() {
                    // Другой экран: кадр прежнего и его отказ не должны остаться на его месте.
                    view.watching_changed(identity);
                }
            }
            UiEvent::ShareFailed { reason } => {
                // Показ не начался: «Что показать» открывается снова с причиной (раздел 8).
                if let Some(view) = self.room_view()
                    && view.sharing == Sharing::Idle
                {
                    view.picker.failed(reason);
                }
            }
            UiEvent::ScreenFailed { name, reason } => {
                // Экран выбранного не принимается: сообщение в основную область (раздел 8).
                if let Some(view) = self.room_view() {
                    view.watched_name = Some(name.clone());
                    view.screen_error = Some((name, reason));
                }
            }
            UiEvent::JoinFailed(error) => self.join_failed(error),
            UiEvent::Left { notice } => self.meeting_left(notice),
            // Сообщения сессии — тосты: прежний жёлтый блок с «Скрыть» ушёл.
            UiEvent::Notice(text) => self.toasts.push(text),
            UiEvent::NoticeFolder { text, folder } => self.toasts.push_folder(text, folder),
            UiEvent::MicLevel(level) => {
                if let Some(view) = self.room_view() {
                    view.mic_level = level;
                }
            }
        }
    }

    /// Сессия подключилась: комната сменяет лобби; выбранные в приложении устройства
    /// применяются сразу, не дожидаясь списков (решение 10).
    fn room_connected(&mut self, _room: String) {
        // Имя комнаты сессия берёт из цели входа, а цель — из лобби; комнате нужен `RoomInfo`
        // лобби — с идентификатором.
        let (server_name, info, user_name) = match &self.screen {
            Screen::Server(state) => match &state.view {
                ServerView::Lobby(lobby) => (state.info.server.name.clone(), lobby.room.clone(), lobby.user_name.clone()),
                ServerView::Room(_) => return,
            },
            _ => return,
        };
        // Медиа остаются и у приложения: через них окно и сессия делят кадры показа.
        let view = Room::new(self.media.clone(), info, server_name, user_name, self.settings.enhanced_noise_suppression_on);
        if let Screen::Server(state) = &mut self.screen {
            state.view = ServerView::Room(view);
        }
        if let Some(microphone) = self.choice.microphone.clone() {
            self.send_command(SessionCommand::SelectMicrophone(microphone));
        }
        if let Some(output) = self.choice.output.clone() {
            self.send_command(SessionCommand::SelectOutput(output));
        }
    }

    /// Войти не удалось (8.6): неверная ссылка уводит с сервера — она больше не ведёт
    /// никуда; прочий отказ остаётся в лобби под кнопкой, брошенное на входе аудио
    /// строится заново (микрофон в настройках не менялся), а остановленный на входе
    /// опрос начинается по расписанию с начала — он продолжается, пока открыто лобби (8.5).
    fn join_failed(&mut self, error: JoinError) {
        if matches!(error, JoinError::InvalidLink) {
            let link = match &self.screen {
                Screen::Server(state) => state.link.clone(),
                _ => return,
            };
            return self.fail_server(link, ApiError::InvalidLink);
        }
        let on_lobby = matches!(&self.screen, Screen::Server(state) if matches!(state.view, ServerView::Lobby(_)));
        if !on_lobby {
            return;
        }
        // Аудио лобби при входе было брошено: без пересборки — «Микрофон выключен».
        let audio_gone = matches!(
            &self.screen,
            Screen::Server(state) if matches!(&state.view, ServerView::Lobby(lobby) if lobby.audio.is_none())
        );
        let audio = audio_gone.then(|| self.lobby_audio());
        let Screen::Server(state) = &mut self.screen else { return };
        let ServerView::Lobby(lobby) = &mut state.view else { return };
        lobby.joining = false;
        lobby.join_error = Some(error);
        lobby.poll = Poll::start(Instant::now());
        if let Some(audio) = audio {
            lobby.audio = Some(audio);
        }
    }

    /// Встреча закончилась. После подтверждённого закрытия окна окно закрывается. Обрыв связи
    /// в комнате открывает лобби того же сервера, причина — тостом (вход заново придёт с
    /// шагом 5). Если пользователь уже вышел («Выйти», «Выйти с сервера»), причина конца
    /// встречи — сообщением в лобби под кнопкой (раздел 8: «Запись не закрылась при выходе»).
    fn meeting_left(&mut self, notice: String) {
        self.question = None;
        let exit_confirmed = self.exit_by.take().is_some();
        self.commands = None;
        if exit_confirmed {
            // Запись закрыта, комнату отпустило: окно закрывается.
            self.closing = true;
            return;
        }
        let in_room = matches!(&mut self.screen, Screen::Server(state) if matches!(state.view, ServerView::Room(_)));
        if in_room {
            self.rebuild_lobby();
            if !notice.is_empty() {
                self.toasts.push(notice);
            }
            return;
        }
        if !notice.is_empty()
            && let Screen::Server(state) = &mut self.screen
            && let ServerView::Lobby(lobby) = &mut state.view
        {
            lobby.exit_notice = Some(notice);
        }
    }

    /// Лобби того же сервера заново: аудио с тем же выбором устройств и имя из настроек.
    fn rebuild_lobby(&mut self) {
        let (server_name, room) = match &self.screen {
            Screen::Server(state) => (state.info.server.name.clone(), state.info.rooms.first().cloned()),
            _ => return,
        };
        let Some(room) = room else { return };
        let user_name = self.settings.name.clone();
        let audio = self.lobby_audio();
        let lobby = Lobby::new(server_name, room, audio, user_name);
        if let Screen::Server(state) = &mut self.screen {
            state.view = ServerView::Lobby(lobby);
        }
    }

    /// Ответ проверки при запуске и «Повторить» — только тот, что ждёт текущий экран:
    /// пока запрос шёл, пользователь мог уйти на «Добавить сервер» или в лобби.
    fn apply_lookup(&mut self, outcome: LookupOutcome) {
        let waiting = matches!(&self.screen, Screen::Servers(servers) if servers.status == Status::Checking)
            && self.pending_link.as_ref() == Some(&outcome.link);
        if !waiting {
            return;
        }
        self.pending_link = None;
        match outcome.result {
            Ok(info) => self.open_server(outcome.link, info),
            Err(error) => {
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.status = Status::Failed { link: outcome.link, error };
                }
            }
        }
    }

    /// Ссылка перестала вести на сервер (запуск, опрос, вход): «Ваши серверы» со строкой
    /// состояния. Сервер в списке остаётся: помнить его или забыть — за пользователем.
    fn fail_server(&mut self, link: Link, error: ApiError) {
        self.question = None;
        self.commands = None;
        self.pending_link = None;
        self.screen = Screen::Servers(Servers { status: Status::Failed { link, error }, forget: None });
    }

    /// Сервис признал ссылку: сервер запоминается, окно открывает лобби (8.4).
    fn open_server(&mut self, link: Link, info: ServerInfo) {
        let Some(room) = info.rooms.first().cloned() else {
            // Сервер без комнат — ответ, который не разобрать (8.4).
            return self.fail_server(link, ApiError::BadResponse);
        };
        // Сервер ставится первым в список — новый добавляет. Адрес сервиса берётся
        // из первой ссылки, по которой вошли, если его ещё не задали.
        if self.settings.server_url.is_empty() {
            self.settings.server_url = link.base.clone();
        }
        self.settings.touch_server(&info.server.id, &info.server.name, &link.url());
        self.save_settings();
        let user_name = self.settings.name.clone();
        let audio = self.lobby_audio();
        let lobby = Lobby::new(info.server.name.clone(), room, audio, user_name);
        self.screen = Screen::Server(ServerState { link, info, view: ServerView::Lobby(lobby) });
    }

    /// Опрос лобби (8.5): первый — сразу при открытии, дальше раз в 5 секунд, пока
    /// лобби открыто. Запрос уходит на канал, ответ разбирает `apply_participants`.
    fn poll_lobby(&mut self) {
        let now = Instant::now();
        let due = match &mut self.screen {
            Screen::Server(state) => match &mut state.view {
                ServerView::Lobby(lobby) => lobby.poll.due(now),
                ServerView::Room(_) => false,
            },
            _ => false,
        };
        if !due {
            return;
        }
        let (link, room_id) = match &self.screen {
            Screen::Server(state) => match &state.view {
                ServerView::Lobby(lobby) => (state.link.clone(), lobby.room.id.clone()),
                ServerView::Room(_) => return,
            },
            _ => return,
        };
        let tx = self.participants_tx.clone();
        self.rt.spawn(async move {
            let fetch_room = room_id.clone();
            let result = tokio::task::spawn_blocking(move || crate::api::fetch_participants(&link, &fetch_room))
                .await
                .unwrap_or(Err(ApiError::ServerUnavailable));
            let _ = tx.send(ParticipantsOutcome { room_id, result });
        });
    }

    /// Ответ опроса: тот же лобби читает список; неверная ссылка уводит с сервера,
    /// прочий отказ не мешает опросу продолжаться (8.5).
    fn apply_participants(&mut self, outcome: ParticipantsOutcome) {
        let same_lobby = matches!(
            &self.screen,
            Screen::Server(state)
                if matches!(&state.view, ServerView::Lobby(lobby) if lobby.room.id == outcome.room_id)
        );
        if !same_lobby {
            return; // пока ответ шёл, лобби закрылось или сменилось
        }
        match outcome.result {
            Ok(rows) => {
                if let Screen::Server(state) = &mut self.screen {
                    let ServerView::Lobby(lobby) = &mut state.view else { return };
                    lobby.participants = rows;
                }
            }
            Err(ApiError::InvalidLink) => {
                let link = match &self.screen {
                    Screen::Server(state) => state.link.clone(),
                    _ => return,
                };
                self.fail_server(link, ApiError::InvalidLink);
            }
            Err(_) => {} // сервис замолчал или ответил нечитаемо: список и ритм не трогаем
        }
    }

    /// Ответ создания сервера (8.3): успех запоминает секрет, имя и сервер и открывает
    /// лобби; отказ виден в открытом диалоге — закрывшийся ответа не ждёт.
    fn apply_created(&mut self, result: Result<Created, ApiError>) {
        let success = match (&mut self.screen, result) {
            (Screen::Connect(connect), Ok(created)) => match connect.create.as_mut() {
                Some(create) => match Link::parse(&created.url) {
                    Ok(link) => {
                        // Сервис не возвращает секрет и имя пользователя: секрет — из формы
                        // диалога, имя — с экрана (решение 12).
                        let success = Some((
                            create.secret.clone(),
                            connect.name.trim().to_string(),
                            link,
                            ServerInfo { server: created.server, rooms: created.rooms },
                        ));
                        connect.create = None;
                        success
                    }
                    Err(_) => {
                        create.busy = false;
                        create.failed = Some(ApiError::BadResponse);
                        None
                    }
                },
                None => None, // диалог закрыли, пока запрос шёл
            },
            (Screen::Connect(connect), Err(error)) => {
                if let Some(create) = connect.create.as_mut() {
                    create.busy = false;
                    // 401 экран рисует под полем секрета, прочий отказ — над кнопками с «Повторить».
                    create.failed = Some(error);
                }
                None
            }
            _ => None,
        };
        let Some((secret, name, link, info)) = success else { return };
        self.settings.organizer_secret = secret;
        // «Создать» сохраняет имя, как «Войти» (решение 12), — но у диалога нет поля
        // для отказа: пустое имя после trim просто остаётся прежним.
        if !name.is_empty() {
            self.settings.name = name;
        }
        self.open_server(link, info);
    }

    /// Вход в комнату из лобби (8.6): лобби бросает аудио и опрос, сессия берёт токен
    /// и подключается; комната откроется с `UiEvent::Connected`.
    fn join_room(&mut self) {
        let Screen::Server(state) = &mut self.screen else { return };
        let ServerView::Lobby(lobby) = &mut state.view else { return };
        // Вход уже идёт (токен берётся до 10 секунд): клик по строке комнаты и второй
        // «Присоединиться» не спавнят вторую сессию.
        if lobby.joining {
            return;
        }
        lobby.joining = true;
        lobby.join_error = None;
        // Сообщение о прошлой встрече при входе в комнату снимается.
        lobby.exit_notice = None;
        lobby.poll.stop();
        // Тракт микрофона и платформенное аудио лобби больше не нужны: сессия откроет свои.
        drop(lobby.audio.take());
        let target = Target {
            link: state.link.clone(),
            server_name: state.info.server.name.clone(),
            room_id: lobby.room.id.clone(),
            room_name: lobby.room.name.clone(),
        };
        let (commands, receiver) = mpsc::unbounded_channel();
        self.commands = Some(commands);
        // Медиа остаются и у приложения: через них окно и сессия делят кадры показа.
        let media = RoomMedia::default();
        self.media = media.clone();
        let sink = SessionSink {
            events: self.tx.clone(),
            repaint: self.ctx.clone(),
            frame: media.frames.clone(),
            screen: media.screen.clone(),
            cursor: media.cursor.clone(),
            preview: media.preview.clone(),
            preview_target: media.preview_target.clone(),
        };
        // Микрофон входит в сохранённом состоянии: выключенный не публикуется вовсе,
        // вместо публикации с немедленным снятием.
        session::spawn(
            target,
            self.settings.name.clone(),
            self.settings.microphone_on,
            self.settings.enhanced_noise_suppression_on,
            sink,
            receiver,
            self.rt.handle(),
        );
    }

    /// «Покинуть встречу» (8.8): команда уходит сессии, лобби открывается не дожидаясь
    /// сети. Поздний конец встречи лобби не тревожит — см. `meeting_left`.
    fn leave_room(&mut self) {
        self.question = None;
        self.send_command(SessionCommand::Leave);
        self.rebuild_lobby();
    }

    /// «Выйти с сервера»: лобби бросается вместе с опросом — останавливать его отдельно
    /// (`poll.stop()`) незачем, бросается весь вид; окно возвращается к «Ваших серверах»
    /// без строки состояния, сервер остаётся в списке.
    fn exit_server(&mut self) {
        // Вопрос о выходе закрывается вместе с комнатой.
        self.question = None;
        self.commands = None;
        self.pending_link = None;
        self.screen = Screen::Servers(Servers::default());
    }

    fn handle_servers_action(&mut self, action: ServersAction) {
        match action {
            ServersAction::Enter(remembered) => match Link::parse(&remembered.url) {
                Ok(link) => self.check_link(link),
                Err(_) => self.dead_link(&remembered.url),
            },
            ServersAction::OpenConnect => {
                self.pending_link = None;
                // Повторное «Добавить сервер» открывается с уже введённым (зонтик, шаг 2);
                // впервые — свежий экран с именем из настроек.
                let connect = self.connect.take().unwrap_or_else(|| Connect {
                    link_text: String::new(),
                    check: LinkCheck::default(),
                    name: self.settings.name.clone(),
                    name_error: None,
                    create: None,
                });
                self.screen = Screen::Connect(connect);
            }
            // Вопрос о забывании экран ставит сам (`state.forget`): вариант остаётся
            // зарезервированным, машина состояний снимает вопрос по `Forget`/`CancelForget`.
            ServersAction::ForgetAsk(_) => {}
            ServersAction::Forget(id) => {
                // Забытый сервер, чья проверка ещё идёт (запуск или «Повторить»), ответа
                // не ждёт: ссылка снимается с проверки, и поздний ответ отбрасывается
                // сам — иначе он открыл бы лобби и вернул сервер в список.
                let forgotten_link = self
                    .settings
                    .servers
                    .iter()
                    .find(|server| server.id == id)
                    .and_then(|server| Link::parse(&server.url).ok());
                if self.pending_link.is_some() && self.pending_link.as_ref() == forgotten_link.as_ref() {
                    self.pending_link = None;
                    if let Screen::Servers(servers) = &mut self.screen {
                        servers.status = Status::None;
                    }
                }
                self.settings.forget_server(&id);
                self.save_settings();
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.forget = None;
                }
            }
            ServersAction::CancelForget => {
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.forget = None;
                }
            }
            ServersAction::Retry => {
                let link = match &self.screen {
                    Screen::Servers(servers) => match &servers.status {
                        Status::Failed { link, .. } => Some(link.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(link) = link {
                    self.check_link(link);
                }
            }
        }
    }

    fn handle_connect_action(&mut self, action: ConnectAction) {
        match action {
            ConnectAction::Back => {
                self.pending_link = None;
                // Введённое переживает «Назад»: экран целиком уходит в хранилище, а не
                // выбрасывается (зонтик, шаг 2, п. 4).
                let screen = std::mem::replace(&mut self.screen, Screen::Servers(Servers::default()));
                if let Screen::Connect(connect) = screen {
                    self.connect = Some(connect);
                }
            }
            ConnectAction::Join { name, link, info } => {
                // Имя запоминается: при следующем запуске оно уже стоит в поле (8.4).
                self.settings.name = name;
                self.save_settings();
                self.open_server(link, info);
            }
            // Диалог предзаполняет сам экран при рисовании — машине состояний делать нечего.
            ConnectAction::OpenCreate => {}
            ConnectAction::Check(link) => {
                let tx = self.check_tx.clone();
                self.rt.spawn(async move {
                    let checked = link.clone();
                    let result = tokio::task::spawn_blocking(move || crate::api::fetch_server(&checked))
                        .await
                        .unwrap_or(Err(ApiError::BadResponse));
                    let _ = tx.send((link, result));
                });
            }
            ConnectAction::Create { name, base, secret } => {
                // Форму проверил экран: запрос уходит, «Создать» ждёт ответа недоступной.
                if let Screen::Connect(connect) = &mut self.screen
                    && let Some(create) = connect.create.as_mut()
                {
                    create.busy = true;
                }
                let tx = self.created_tx.clone();
                self.rt.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || crate::api::create_server(&base, &secret, &name))
                        .await
                        .unwrap_or(Err(ApiError::BadResponse));
                    let _ = tx.send(result);
                });
            }
            // Диалог экран уже закрыл: поздний ответ отбрасывается в `apply_created`.
            ConnectAction::CancelCreate => {}
        }
    }

    fn handle_lobby_action(&mut self, action: LobbyAction) {
        match action {
            LobbyAction::Join | LobbyAction::RoomRow => self.join_room(),
            LobbyAction::ExitServer => self.exit_server(),
            LobbyAction::CopyLink => {
                let Screen::Server(state) = &mut self.screen else { return };
                let ServerView::Lobby(lobby) = &mut state.view else { return };
                // Пункт меню закрывает его: иначе меню остаётся раскрытым поверх лобби.
                lobby.chrome.menu_open = false;
                let url = state.link.url();
                self.ctx.copy_text(url);
                self.toasts.push("Ссылка скопирована".to_string());
            }
            LobbyAction::SelectMicrophone(id) => {
                let Screen::Server(state) = &mut self.screen else { return };
                let ServerView::Lobby(lobby) = &mut state.view else { return };
                let Some(audio) = lobby.audio.as_mut() else { return };
                audio.select_microphone(id);
                self.choice = audio.choice.clone();
            }
            LobbyAction::SelectOutput(id) => {
                let Screen::Server(state) = &mut self.screen else { return };
                let ServerView::Lobby(lobby) = &mut state.view else { return };
                let Some(audio) = lobby.audio.as_mut() else { return };
                audio.select_output(id);
                self.choice = audio.choice.clone();
            }
            LobbyAction::SaveName(name) => {
                let name = name.trim().to_string();
                // Пустое имя экран не пропускает (решение 19): до сюда не доходит.
                if name.is_empty() {
                    return;
                }
                self.settings.name = name.clone();
                self.save_settings();
                if let Screen::Server(state) = &mut self.screen {
                    let ServerView::Lobby(lobby) = &mut state.view else { return };
                    lobby.chrome.name_draft = None;
                    // Строка пользователя показывает сохранённое имя; комната увидит его
                    // при следующем входе — об этом и тост.
                    lobby.user_name = name;
                }
                self.toasts.push("Имя изменено. Новое имя появится при следующем входе в комнату".to_string());
            }
            LobbyAction::CancelName => {
                if let Screen::Server(state) = &mut self.screen {
                    let ServerView::Lobby(lobby) = &mut state.view else { return };
                    lobby.chrome.name_draft = None;
                }
            }
        }
    }

    fn handle_room_action(&mut self, action: RoomAction) {
        let command = match action {
            RoomAction::CopyLink => {
                // Пункт меню закрывает его: иначе меню остаётся раскрытым поверх комнаты.
                if let Some(view) = self.room_view() {
                    view.chrome.menu_open = false;
                }
                let url = match &self.screen {
                    Screen::Server(state) => state.link.url(),
                    _ => return,
                };
                self.ctx.copy_text(url);
                self.toasts.push("Ссылка скопирована".to_string());
                return;
            }
            RoomAction::ExitServer => {
                // «Выйти с сервера» при записи — тот же вопрос (решение 11).
                if self.recording_active() {
                    self.question = Some(ExitQuestion::LeaveServer);
                } else {
                    self.exit_server();
                }
                return;
            }
            RoomAction::SaveName(name) => {
                let name = name.trim().to_string();
                // Пустое имя экран не пропускает (решение 19): до сюда не доходит.
                if name.is_empty() {
                    return;
                }
                self.settings.name = name.clone();
                self.save_settings();
                if let Some(view) = self.room_view() {
                    view.chrome.name_draft = None;
                    // Строка пользователя показывает сохранённое имя; комната увидит его
                    // при следующем входе — об этом и тост.
                    view.user_name = name;
                }
                self.toasts.push("Имя изменено. Новое имя появится при следующем входе в комнату".to_string());
                return;
            }
            RoomAction::CancelName => {
                if let Some(view) = self.room_view() {
                    view.chrome.name_draft = None;
                }
                return;
            }
            RoomAction::StopRecording => SessionCommand::StopRecording,
            RoomAction::PickScreenSource => {
                if let Some(view) = self.room_view() {
                    view.picker.open();
                }
                self.send_command(SessionCommand::ListCaptureSources);
                return;
            }
            RoomAction::StartScreenShare(target) => {
                self.start_share(target);
                return;
            }
            RoomAction::StopScreenShare => SessionCommand::StopScreenShare,
            RoomAction::Watch(identity) => SessionCommand::Watch(identity),
            RoomAction::ToggleMicrophone => {
                let on = match self.room_view() {
                    Some(view) => !view.participants.iter().any(|row| row.is_self && row.microphone_on),
                    None => return,
                };
                // Состояние запоминается: следующий вход сразу публикует микрофон в нём.
                self.settings.microphone_on = on;
                self.save_settings();
                SessionCommand::SetMicrophone(on)
            }
            RoomAction::ToggleEnhanced => {
                // Состояние запоминается: следующий вход стартует тракт с тем же тумблером.
                let on = !self.settings.enhanced_noise_suppression_on;
                self.settings.enhanced_noise_suppression_on = on;
                self.save_settings();
                if let Some(view) = self.room_view() {
                    view.enhanced = on;
                }
                SessionCommand::SetEnhancedNoiseSuppression(on)
            }
            RoomAction::SelectMicrophone(id) => {
                // Выбор запоминается на время жизни приложения (решение 10): лобби и
                // следующий вход начнутся с него.
                self.choice.microphone = Some(id.clone());
                SessionCommand::SelectMicrophone(id)
            }
            RoomAction::SelectOutput(id) => {
                self.choice.output = Some(id.clone());
                SessionCommand::SelectOutput(id)
            }
            RoomAction::Leave => {
                // Идёт запись — сначала вопрос (6.5).
                if self.recording_active() {
                    self.question = Some(ExitQuestion::LeaveRoom);
                } else {
                    self.leave_room();
                }
                return;
            }
            // Диалог системный и модальный: окно ждёт выбора, встреча в это время идёт,
            // поэтому действие обрабатывает `ui`, где есть кадр окна.
            RoomAction::StartRecording => return,
        };
        self.send_command(command);
    }

    /// «Показывать» в диалоге: показ запускается, окно сразу показывает «запускается» (MVP 7.4).
    fn start_share(&mut self, target: CaptureTarget) {
        if let Some(view) = self.room_view() {
            view.sharing = Sharing::Starting;
        }
        self.send_command(SessionCommand::StartScreenShare { target });
    }

    /// Ответ в вопросе о выходе: подтверждение выполняет то, что пользователь собирался.
    fn answer_exit(&mut self, confirmed: bool) {
        let Some(question) = self.question.take() else { return };
        if !confirmed {
            return;
        }
        match question {
            // Лобби открывается сразу, не дожидаясь сети (8.8).
            ExitQuestion::LeaveRoom => self.leave_room(),
            ExitQuestion::LeaveServer => self.exit_server(),
            ExitQuestion::CloseWindow => {
                self.exit_by = Some(Instant::now() + EXIT_GRACE);
                // Сессия закроет запись до выхода из комнаты; окно дождётся события `Left`.
                self.send_command(SessionCommand::Leave);
            }
        }
    }

    /// Пользователь закрыл окно. Возвращает `true`, когда закрытие надо отменить: идёт
    /// запись — окно спрашивает (6.5); после подтверждения — окно ждёт, пока комната закроет
    /// запись и отпустит.
    fn close_requested(&mut self) -> bool {
        if self.exit_by.is_some() {
            return true;
        }
        if self.recording_active() {
            self.question = Some(ExitQuestion::CloseWindow);
            return true;
        }
        false
    }

    /// Загружает в текстуры комнаты новейшие кадры — чужого экрана и своего превью.
    fn refresh_room(&mut self, ctx: &egui::Context) {
        if let Some(view) = self.room_view() {
            view.refresh_textures(ctx);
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

    /// Желаемый вид окна по экрану (P5): вход — 760×600 и меньше не бывает, сервер —
    /// 1280×800 с минимумом 960×600.
    fn desired_window(&self) -> DesiredWindow {
        match &self.screen {
            Screen::Server(state) => DesiredWindow {
                title: format!("{} — {}", state.info.server.name, APP_NAME),
                size: (1280.0, 800.0),
                min: (960.0, 600.0),
            },
            _ => DesiredWindow { title: APP_NAME.to_string(), size: (760.0, 600.0), min: (760.0, 600.0) },
        }
    }

    /// Вид окна меняется только при смене экрана: команды каждый кадр не шлются.
    fn apply_window(&mut self, ctx: &egui::Context) {
        let desired = self.desired_window();
        if self.window.as_ref() == Some(&desired) {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(desired.title.clone()));
        let (width, height) = desired.size;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(width, height)));
        let (min_width, min_height) = desired.min;
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(min_width, min_height)));
        self.window = Some(desired);
    }
}

/// Системный выбор папки для записи: записи кладутся в её подпапку. По умолчанию — `Документы\Kiotalk`.
fn pick_recording_folder(frame: &eframe::Frame) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new().set_title("Куда сохранить запись");
    // Папки по умолчанию может ещё не быть: создаём, чтобы диалог открылся сразу в ней.
    let dialog = match default_recording_folder().filter(|folder| std::fs::create_dir_all(folder).is_ok()) {
        Some(folder) => dialog.set_directory(folder),
        None => dialog,
    };
    dialog.set_parent(frame).pick_folder()
}

/// `Документы\Kiotalk`.
fn default_recording_folder() -> Option<PathBuf> {
    dirs::document_dir().map(|documents| documents.join(kiotalk_core::RECORDINGS_DIR))
}

/// `%APPDATA%\kiotalk\config.toml`; на других системах — каталог настроек пользователя.
fn settings_path() -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var_os("APPDATA").map_or_else(|| std::env::temp_dir(), PathBuf::from);
        return base.join(APP_NAME).join("config.toml");
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => std::env::home_dir().unwrap_or_else(std::env::temp_dir).join(".config"),
    };
    base.join(APP_NAME).join("config.toml")
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_events();
        self.poll_lobby();
        self.refresh_room(ctx);
        self.apply_window(ctx);
        // Встреча не отпустила за отведённое время: закрываемся, запись к этому моменту цела.
        if self.exit_by.is_some_and(|by| Instant::now() >= by) {
            self.exit_by = None;
            self.closing = true;
        }
        if self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if ctx.input(|i| i.viewport().close_requested()) && self.close_requested() {
            // Идёт запись: закрытие отменяется, и окно спрашивает пользователя.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // Один клон контекста на кадр: экранам он нужен рядом с `&mut ui`.
        let ctx = ui.ctx().clone();
        let mut servers_actions = Vec::new();
        let mut connect_actions = Vec::new();
        let mut lobby_actions = Vec::new();
        let mut room_actions = Vec::new();
        match &mut self.screen {
            Screen::Servers(state) => servers_actions = crate::ui::screens::servers::show(ui, state, &self.settings),
            Screen::Connect(state) => connect_actions = crate::ui::screens::connect::show(ui, &ctx, state, &self.settings),
            Screen::Server(state) => match &mut state.view {
                ServerView::Lobby(lobby) => lobby_actions = crate::ui::screens::lobby::show(ui, &ctx, lobby),
                ServerView::Room(view) => {
                    room_actions = crate::ui::screens::room::show(ui, &ctx, view);
                    // «Что показать» рисуется поверх комнаты; «Показывать» отдаёт источник.
                    if let Some(target) = dialogs::show_what_to_show(&ctx, &mut view.picker) {
                        room_actions.push(RoomAction::StartScreenShare(target));
                    }
                }
            },
        }
        for action in servers_actions {
            self.handle_servers_action(action);
        }
        for action in connect_actions {
            self.handle_connect_action(action);
        }
        for action in lobby_actions {
            self.handle_lobby_action(action);
        }
        for action in room_actions {
            if let RoomAction::StartRecording = action {
                if let Some(parent) = pick_recording_folder(frame) {
                    self.send_command(SessionCommand::StartRecording { parent });
                }
            } else {
                self.handle_room_action(action);
            }
        }
        // Вопрос о выходе во время записи — поверх экрана (6.5).
        if let Some(question) = self.question
            && let Some(confirmed) = dialogs::show_exit_question(&ctx, question)
        {
            self.answer_exit(confirmed);
        }
        // Тосты — последними: поверх всего нарисованного; в комнате — над панелью управления (6.4).
        let bottom = if self.in_room() { toasts::ABOVE_DOCK } else { toasts::MARGIN };
        for folder in self.toasts.show_at(ui, &ctx, bottom) {
            open_folder(&folder);
        }
    }
}

/// Открывает папку записи в Проводнике — кнопка «Перейти» у тоста (решение 23).
fn open_folder(folder: &Path) {
    let opened = if cfg!(windows) {
        std::process::Command::new("explorer").arg(folder).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(folder).spawn()
    };
    if let Err(error) = opened {
        log::warn!("папка записи не открылась: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };

    use super::*;
    use std::sync::Arc;
    use crate::api::{ApiParticipant, RoomInfo, ServerBrief};
    use crate::ui::screens::connect::{Connect, CreateServer};
    use crate::audio::devices::DeviceChoice;
    use crate::ui::screens::room::dialogs::{ExitQuestion, Picker};
    use crate::ui::screens::connect::check::LinkCheck;
    use crate::ui::screens::lobby::{Lobby, LobbyAction};
    use crate::ui::screens::room::RoomAction;
    use crate::share::capture::{CaptureKind, CaptureTarget};
    use crate::ui::screens::servers::{Servers, ServersAction, Status};
    use crate::session::{JoinError, ParticipantRow};
    use kiotalk_core::settings::RememberedServer;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";
    const SERVICE: &str = "https://<service-domain>";

    /// Свой файл настроек на тест: окно сохраняет в него список серверов.
    fn settings_path() -> PathBuf {
        let unique = format!("kiotalk-app-{}-{}.toml", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        std::env::temp_dir().join(unique)
    }

    fn link() -> Link {
        Link::parse(URL).unwrap()
    }

    fn room() -> RoomInfo {
        RoomInfo { id: "default".into(), name: "Default".into() }
    }

    fn server() -> ServerInfo {
        ServerInfo { server: ServerBrief { id: "Ab3xYzQwEr12".into(), name: "Штаб".into() }, rooms: vec![room()] }
    }

    /// Приложение без чтения настроек пользователя. Runtime `current_thread`: задачи
    /// проверок (запуск, «Повторить», опрос) стоят в очереди, пока тест не прогонит
    /// runtime, — сеть в тестах не трогается. `LobbyAudio::start` требует tokio-контекст:
    /// лобби строится под `rt.enter()`.
    fn app() -> App {
        let (tx, rx) = mpsc::unbounded_channel();
        let (lookup_tx, lookup_rx) = mpsc::unbounded_channel();
        let (check_tx, check_rx) = mpsc::unbounded_channel();
        let (participants_tx, participants_rx) = mpsc::unbounded_channel();
        let (created_tx, created_rx) = mpsc::unbounded_channel();
        App {
            rt: tokio::runtime::Builder::new_current_thread().build().unwrap(),
            ctx: egui::Context::default(),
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
            settings: Settings::default(),
            settings_path: settings_path(),
            screen: Screen::Servers(Servers::default()),
            connect: None,
            pending_link: None,
            choice: DeviceChoice::default(),
            toasts: Toasts::default(),
            window: None,
            exit_by: None,
            closing: false,
        }
    }

    /// Приложение на запуске с одним запомненным сервером: проверка его ссылки началась.
    /// Имя в списке — прежнее: проверка обновит его по ответу сервиса.
    fn app_at_launch() -> App {
        let mut app = app();
        app.settings.servers = vec![RememberedServer { id: "Ab3xYzQwEr12".into(), name: "Старое имя".into(), url: URL.into() }];
        app.launch();
        app
    }

    /// Приложение в лобби «Штаба». Тракт микрофона не стартуется (`microphone_on: false`):
    /// тесты не занимают настоящий микрофон, платформенного аудио достаточно.
    fn app_in_lobby() -> App {
        let mut app = app();
        let audio = { let _guard = app.rt.enter(); LobbyAudio::start(false, false) };
        app.screen = Screen::Server(ServerState {
            link: link(),
            info: server(),
            view: ServerView::Lobby(Lobby::new("Штаб".into(), room(), audio, "Дима".into())),
        });
        app
    }

    /// Приложение в комнате: вход из лобби доведён до события `Connected`.
    fn app_in_room() -> App {
        let mut app = app_in_lobby();
        app.join_room();
        let _ = app.tx.send(UiEvent::Connected { room: "Default".to_string() });
        app.pump_events();
        app
    }

    fn me() -> ParticipantRow {
        ParticipantRow {
            identity: "me".into(),
            name: "Дима".into(),
            is_self: true,
            speaking: false,
            microphone_on: true,
            screen_on: false,
            screen_codec: String::new(),
        }
    }

    fn other(identity: &str, name: &str, screen_on: bool) -> ParticipantRow {
        ParticipantRow {
            identity: identity.into(),
            name: name.into(),
            is_self: false,
            speaking: false,
            microphone_on: true,
            screen_on,
            screen_codec: if screen_on { "VP9".into() } else { String::new() },
        }
    }

    /// Участники комнаты: пользователь, Анна и Борис; `anna_shares` — показывает ли Анна экран.
    fn participants(anna_shares: bool) -> Vec<ParticipantRow> {
        vec![me(), other("a", "Анна", anna_shares), other("b", "Борис", false)]
    }

    /// Приложение в комнате с Анной и Борисом. Список приходит событием сессии: трекер
    /// тостов о показе строится по событиям, как вживую.
    fn app_in_room_with(anna_shares: bool) -> App {
        let mut app = app_in_room();
        let _ = app.tx.send(UiEvent::Participants(participants(anna_shares)));
        app.pump_events();
        app
    }

    /// Идёт ли запись: её нельзя оборвать выходом без вопроса.
    fn start_recording(app: &mut App) {
        if let Some(view) = app.room_view() {
            view.recording = RecordingState::Active { folder: PathBuf::from("C:/Записи/встреча"), started_at: Instant::now() };
        }
    }

    /// Приложение на экране «Добавить сервер» с открытым диалогом «Создать сервер».
    fn app_in_connect() -> App {
        let mut app = app();
        app.screen = Screen::Connect(Connect {
            link_text: String::new(),
            check: LinkCheck::default(),
            name: "Дима".into(),
            name_error: None,
            create: Some(CreateServer {
                name: "Штаб".into(),
                secret: "organizer".into(),
                url: format!("{SERVICE}/sub"),
                ..Default::default()
            }),
        });
        app
    }

    /// Ответ проверки при запуске по ссылке, которая ушла последней.
    fn lookup(app: &App, result: Result<ServerInfo, ApiError>) -> LookupOutcome {
        LookupOutcome { link: app.pending_link().unwrap(), result }
    }

    #[test]
    fn launch_with_servers_checks_the_first_one_and_opens_the_lobby() {
        let mut app = app_at_launch();
        assert!(matches!(app.screen, Screen::Servers(_)), "запуск с серверами — «Ваши серверы» с проверкой");
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert_eq!(servers.status, Status::Checking, "первый сервер проверяется сразу");
        let _ = app.lookup_tx.send(lookup(&app, Ok(server())));
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        assert_eq!(state.info.server.name, "Штаб", "имя в списке обновилось по ответу сервиса");
        assert!(matches!(state.view, ServerView::Lobby(_)));
        assert!(app.settings.servers.first().map(|s| s.id.as_str()) == Some("Ab3xYzQwEr12"), "сервер запомнен");
    }

    #[test]
    fn launch_with_a_dead_link_shows_the_status_line() {
        let mut app = app_at_launch();
        let _ = app.lookup_tx.send(lookup(&app, Err(ApiError::InvalidLink)));
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert!(matches!(servers.status, Status::Failed { error: ApiError::InvalidLink, .. }));
    }

    #[test]
    fn remembered_server_with_an_unreadable_url_shows_the_status_line() {
        // Ссылку в списке пишет сам клиент — она всегда читается; испорченный вручную
        // файл настроек показывает тот же отказ, что и сервис: проверять нечего.
        let mut app = app();
        app.settings.servers = vec![RememberedServer { id: "x".into(), name: "Штаб".into(), url: "не ссылка".into() }];
        app.launch();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert!(matches!(servers.status, Status::Failed { error: ApiError::InvalidLink, .. }));
        assert!(app.pending_link.is_none(), "нечитаемую ссылку в проверку не берут");
    }

    #[test]
    fn checked_link_remembers_the_server_and_hands_the_room_to_the_session() {
        let path = settings_path();
        let mut app = app_at_launch();
        app.settings_path = path.clone();
        let _ = app.lookup_tx.send(lookup(&app, Ok(server())));
        app.pump_events();
        let remembered = RememberedServer { id: "Ab3xYzQwEr12".into(), name: "Штаб".into(), url: URL.into() };
        assert_eq!(app.settings.servers, vec![remembered.clone()], "сервер остаётся первым в списке");
        assert_eq!(app.settings.server_url, SERVICE, "адрес сервиса — из первой ссылки");
        // Список серверов переживёт перезапуск: он в файле настроек.
        assert_eq!(Settings::load(&path).unwrap().servers, vec![remembered.clone()]);
        // Повторный вход по той же ссылке не дублирует сервер.
        app.exit_server();
        app.handle_servers_action(ServersAction::Enter(remembered.clone()));
        let _ = app.lookup_tx.send(lookup(&app, Ok(server())));
        app.pump_events();
        assert_eq!(app.settings.servers, vec![remembered.clone()]);
        // Вход в комнату запускает сессию.
        app.join_room();
        assert!(app.commands.is_some(), "сессия комнаты запущена");
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert!(lobby.joining, "лобби показывает, что вход идёт");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn failed_link_check_returns_to_the_servers_screen_with_the_spec_text() {
        let mut app = app_at_launch();
        let _ = app.lookup_tx.send(lookup(&app, Err(ApiError::InvalidLink)));
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        let Status::Failed { link, error } = &servers.status else { panic!("ожидается строка состояния") };
        assert_eq!(*error, ApiError::InvalidLink);
        assert_eq!(error.text(), "Ссылка неверна. Попросите её у участников сервера.");
        assert_eq!(link.url(), URL, "«Повторить» знает, какую ссылку проверять");

        // Недоступный сервер отвечает с «Повторить»: она запускает проверку заново.
        let mut app = app_at_launch();
        let _ = app.lookup_tx.send(lookup(&app, Err(ApiError::ServerUnavailable)));
        app.pump_events();
        app.handle_servers_action(ServersAction::Retry);
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert_eq!(servers.status, Status::Checking, "«Повторить» запускает проверку заново");
        assert_eq!(app.pending_link().unwrap().url(), URL);
    }

    #[test]
    fn server_without_rooms_is_an_unreadable_answer() {
        let mut app = app_at_launch();
        let mut empty = server();
        empty.rooms.clear();
        let _ = app.lookup_tx.send(lookup(&app, Ok(empty)));
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        let Status::Failed { error, .. } = &servers.status else { panic!("ожидается строка состояния") };
        assert_eq!(*error, ApiError::BadResponse);
        assert_eq!(error.text(), "Сервер вернул нечитаемый ответ");
        assert!(!error.retryable(), "у нечитаемого ответа «Повторить» нет");
        assert!(app.commands.is_none(), "сессии без комнаты нет");
        assert_eq!(
            app.settings.servers.first().map(|s| s.name.as_str()),
            Some("Старое имя"),
            "сервер без комнат не запоминается: список не тронут"
        );
    }

    #[test]
    fn lobby_poll_stops_when_leaving_the_server() {
        let mut app = app_in_lobby();
        let now = Instant::now();
        let Screen::Server(state) = &mut app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &mut state.view else { panic!("ожидается лобби") };
        assert!(lobby.poll.due(now), "первый опрос сразу");
        // (запрос уходит из `logic`; здесь — сам факт остановки при выходе)
        app.exit_server();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert_eq!(servers.status, Status::None);
        // Сессия не запущена: опрос был единственной активностью.
        assert!(app.commands.is_none());
    }

    #[test]
    fn lobby_poll_answer_updates_the_participants_or_leaves_the_server() {
        let mut app = app_in_lobby();
        let rows = vec![ApiParticipant { identity: "a".into(), name: "Анна".into(), microphone_on: true, screen_on: false }];
        let _ = app.participants_tx.send(ParticipantsOutcome { room_id: "default".into(), result: Ok(rows) });
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert_eq!(lobby.participants.len(), 1, "список комнаты обновлён");
        // Ответ про другую комнату (лобби уже другое) не применяется.
        let _ = app.participants_tx.send(ParticipantsOutcome { room_id: "другая".into(), result: Ok(Vec::new()) });
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert_eq!(lobby.participants.len(), 1);
        // Ссылку сервис больше не знает: лобби уводит на «Ваши серверы» со строкой.
        let _ = app.participants_tx.send(ParticipantsOutcome { room_id: "default".into(), result: Err(ApiError::InvalidLink) });
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert!(matches!(servers.status, Status::Failed { error: ApiError::InvalidLink, .. }));
    }

    #[test]
    fn join_failure_routes_by_kind() {
        let mut app = app_in_lobby();
        app.join_room(); // starting session: commands is Some
        let _ = app.tx.send(UiEvent::JoinFailed(JoinError::Unavailable));
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("остаёмся на сервере") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert_eq!(lobby.join_error, Some(JoinError::Unavailable));
        assert!(!lobby.joining);

        let mut app = app_in_lobby();
        app.join_room();
        let _ = app.tx.send(UiEvent::JoinFailed(JoinError::InvalidLink));
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("403 ведёт на «Ваши серверы»") };
        assert!(matches!(servers.status, Status::Failed { error: ApiError::InvalidLink, .. }));
        assert!(app.commands.is_none(), "сессия закрыта");
    }

    /// После неудачного входа лобби снова с аудио и опросом: брошенный на входе тракт
    /// построен заново, потому что в настройках микрофон не выключали, а остановленный
    /// на входе опрос начался по расписанию с начала (8.5).
    #[test]
    fn failed_join_rebuilds_the_lobby_audio_and_poll() {
        let mut app = app_in_lobby();
        app.join_room();
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert!(lobby.poll.stopped(), "на входе опрос остановлен");
        let _ = app.tx.send(UiEvent::JoinFailed(JoinError::Unavailable));
        app.pump_events();
        let Screen::Server(state) = &mut app.screen else { panic!("остаёмся на сервере") };
        let ServerView::Lobby(lobby) = &mut state.view else { panic!("ожидается лобби") };
        assert!(lobby.audio.is_some(), "аудио лобби построено заново");
        assert!(!lobby.poll.stopped(), "опрос продолжается, пока открыто лобби");
        let now = Instant::now();
        assert!(lobby.poll.due(now), "первый опрос — сразу");
    }

    #[test]
    fn second_join_does_not_start_a_second_session() {
        let mut app = app_in_lobby();
        app.join_room();
        let frames = Arc::clone(&app.media.frames);
        // Вход уже идёт: клик по строке комнаты и второй «Присоединиться» сессию не
        // перезапускают — очередь кадров осталась та же.
        app.join_room();
        assert!(Arc::ptr_eq(&frames, &app.media.frames), "вторая сессия не спавнилась");
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert!(lobby.joining, "вход по-прежнему идёт");
    }

    /// Спека сервера 11.1: «Выйти» закрывает комнату без сети.
    #[test]
    fn leaving_while_reconnecting_returns_to_the_lobby_at_once() {
        let mut app = app_in_room();
        let _ = app.tx.send(UiEvent::ConnectionChanged("Переподключение…".to_string()));
        app.pump_events();
        assert_eq!(app.room_view().unwrap().connection, "Переподключение…");
        app.handle_room_action(RoomAction::Leave);
        assert!(
            matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })),
            "лобби открылось, не дожидаясь сети"
        );
        assert!(app.commands.is_some(), "сессия жива: команда Leave ушла, комната закроется сама");
        // Поздний конец встречи лобби не тревожит.
        let _ = app.tx.send(UiEvent::Left { notice: String::new() });
        app.pump_events();
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })));
        assert!(app.commands.is_none(), "встреча закончилась");
    }

    #[test]
    fn leaving_with_a_recording_asks_first() {
        let mut app = app_in_room();
        start_recording(&mut app);
        app.handle_room_action(RoomAction::Leave);
        assert!(
            matches!(app.screen, Screen::Server(ServerState { view: ServerView::Room(_), .. })),
            "запись идёт: комната остаётся, пока пользователь не ответит"
        );
        assert_eq!(app.question, Some(ExitQuestion::LeaveRoom));
        app.answer_exit(false);
        assert_eq!(app.question, None, "«Отмена» закрывает вопрос");
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Room(_), .. })), "после «Отмена» пользователь в комнате");
        app.handle_room_action(RoomAction::Leave);
        app.answer_exit(true);
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })), "после «Выйти» — лобби");
        assert_eq!(app.question, None);
    }

    #[test]
    fn leaving_the_server_with_a_recording_asks_the_same_question() {
        let mut app = app_in_room();
        app.settings.servers = vec![RememberedServer { id: "Ab3xYzQwEr12".into(), name: "Штаб".into(), url: URL.into() }];
        start_recording(&mut app);
        app.handle_room_action(RoomAction::ExitServer);
        assert_eq!(app.question, Some(ExitQuestion::LeaveServer));
        assert!(matches!(app.screen, Screen::Server(_)), "до ответа всё на месте");
        app.answer_exit(true);
        assert!(matches!(app.screen, Screen::Servers(_)), "«Выйти» завершает исходное действие — «Ваши серверы» (решение 11)");
        assert_eq!(app.settings.servers.first().map(|s| s.name.as_str()), Some("Штаб"), "сервер остаётся в списке");
    }

    #[test]
    fn closing_the_window_with_a_recording_asks_and_then_waits_for_the_room() {
        let mut app = app_in_room();
        start_recording(&mut app);
        assert!(app.close_requested(), "закрытие отменяется");
        assert_eq!(app.question, Some(ExitQuestion::CloseWindow), "закрытие заменено вопросом (решение 21)");
        assert!(app.exit_by.is_none(), "окно пока не закрывается");
        app.answer_exit(true);
        assert!(app.exit_by.is_some(), "после подтверждения окно ждёт комнату — запись закрывается");
        assert!(app.close_requested(), "повторное закрытие тоже отменяется, пока комната не отпустит");
        let _ = app.tx.send(UiEvent::Left { notice: String::new() });
        app.pump_events();
        assert!(app.closing, "комната отпустила — окно закрывается");
        // Без записи окно закрывается сразу, без вопроса.
        let mut app = app_in_room();
        assert!(!app.close_requested());
        assert_eq!(app.question, None);
    }

    #[test]
    fn another_recorder_is_announced_once() {
        let mut app = app_in_room();
        // Сообщение о записи повторяется раз в 5 секунд — тост один.
        for _ in 0..3 {
            let _ = app.tx.send(UiEvent::Recorders(vec!["Вера".to_string()]));
            app.pump_events();
        }
        let shown = app.toasts.texts(Instant::now()).iter().filter(|text| **text == "Вера начал(а) запись").count();
        assert_eq!(shown, 1, "тост о чужой записи — один раз при появлении пишущего");
        assert_eq!(app.room_view().unwrap().recorders, vec!["Вера".to_string()]);
    }

    #[test]
    fn ended_share_is_announced_unless_reconnecting() {
        let mut app = app_in_room_with(true);
        let _ = app.tx.send(UiEvent::Participants(participants(false)));
        app.pump_events();
        assert!(
            app.toasts.texts(Instant::now()).contains(&"Анна закончил(а) показ"),
            "показ кончился — тост"
        );
        // Собственное переподключение: строки исчезают и возвращаются — молча.
        let mut app = app_in_room_with(true);
        let _ = app.tx.send(UiEvent::ConnectionChanged("Переподключение…".to_string()));
        let _ = app.tx.send(UiEvent::Participants(vec![me()]));
        let _ = app.tx.send(UiEvent::ConnectionChanged(session::CONNECTION_CONNECTED.to_string()));
        let _ = app.tx.send(UiEvent::Participants(participants(true)));
        app.pump_events();
        assert!(app.toasts.texts(Instant::now()).is_empty(), "переподключение не даёт тостов о конце показа");
    }

    #[test]
    fn notices_become_toasts_and_a_folder_toast_knows_where_to_go() {
        let mut app = app_in_room();
        let _ = app.tx.send(UiEvent::NoticeFolder {
            text: "Запись остановлена. Файлы: C:/Записи/встреча".to_string(),
            folder: PathBuf::from("C:/Записи/встреча"),
        });
        let _ = app.tx.send(UiEvent::Notice("Не удалось начать запись: мало места".to_string()));
        app.pump_events();
        let now = Instant::now();
        assert_eq!(
            app.toasts.texts(now),
            ["Запись остановлена. Файлы: C:/Записи/встреча", "Не удалось начать запись: мало места"]
        );
        assert_eq!(
            app.toasts.folders(now),
            [("Запись остановлена. Файлы: C:/Записи/встреча".to_string(), PathBuf::from("C:/Записи/встреча"))]
        );
    }

    #[test]
    fn recording_closed_on_exit_is_a_toast_in_the_lobby() {
        // Решение 23: после «Выйти» с записью тост с папкой приходит уже в лобби.
        let mut app = app_in_room();
        app.handle_room_action(RoomAction::Leave);
        let _ = app.tx.send(UiEvent::NoticeFolder {
            text: "Запись остановлена. Файлы: C:/Записи/встреча".to_string(),
            folder: PathBuf::from("C:/Записи/встреча"),
        });
        app.pump_events();
        assert!(app.toasts.texts(Instant::now()).contains(&"Запись остановлена. Файлы: C:/Записи/встреча"));
    }

    #[test]
    fn share_failure_reopens_the_picker_with_the_reason() {
        let mut app = app_in_room();
        let monitor = CaptureTarget { kind: CaptureKind::Screen, id: 1, label: "Монитор 1".to_string() };
        app.handle_room_action(RoomAction::PickScreenSource);
        let _ = app.tx.send(UiEvent::CaptureSources(Ok(vec![monitor.clone()])));
        app.pump_events();
        // «Показывать» в диалоге: выбор и подтверждение запоминают источник — иначе
        // `failed` не откроет диалог снова с прежним выбором.
        let confirmed = {
            let view = app.room_view().unwrap();
            view.picker.choose(&monitor);
            view.picker.confirm()
        };
        app.start_share(confirmed.expect("источник выбран"));
        assert_eq!(app.room_view().unwrap().sharing, Sharing::Starting);
        // Сессия сначала снимает «запускается», потом называет причину.
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Idle));
        let _ = app.tx.send(UiEvent::ShareFailed { reason: "захватчик не смог начать захват".to_string() });
        app.pump_events();
        let view = app.room_view().unwrap();
        assert_eq!(view.sharing, Sharing::Idle);
        assert!(matches!(&view.picker.state, Picker::Listed { error: Some(reason), chosen: Some(chosen), .. } if reason == "захватчик не смог начать захват" && *chosen == monitor), "диалог открыт снова с причиной и прежним выбором");
        assert!(app.toasts.texts(Instant::now()).is_empty(), "тоста нет: причина — в диалоге");
    }

    #[test]
    fn screen_failure_is_cleared_by_a_frame_or_a_new_choice() {
        let mut app = app_in_room_with(true);
        let _ = app.tx.send(UiEvent::Watching(Some("a".into())));
        let _ = app.tx.send(UiEvent::ScreenFailed { name: "Анна".to_string(), reason: "тик".to_string() });
        app.pump_events();
        let view = app.room_view().unwrap();
        assert_eq!(view.screen_error, Some(("Анна".to_string(), "тик".to_string())), "отказ — в основную область");
        assert_eq!(view.watched_name.as_deref(), Some("Анна"), "имя помнится для шапки");
        let generation = app.media.frames.generation();
        app.media.frames.replace(generation, (8, 8), egui::ColorImage::filled([8, 8], egui::Color32::WHITE));
        let ctx = app.ctx.clone();
        app.refresh_room(&ctx);
        assert_eq!(app.room_view().unwrap().screen_error, None, "кадр пришёл — отказ снят");
    }

    #[test]
    fn recording_failure_on_exit_lands_in_the_lobby_under_the_button() {
        let mut app = app_in_room();
        app.handle_room_action(RoomAction::Leave);
        let _ = app.tx.send(UiEvent::Left { notice: "Запись остановлена с ошибкой: тик".to_string() });
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("лобби") };
        assert_eq!(lobby.exit_notice.as_deref(), Some("Запись остановлена с ошибкой: тик"), "сообщение в лобби под кнопкой (раздел 8)");
        assert!(!app.toasts.texts(Instant::now()).iter().any(|text| text.contains("ошибкой")), "тоста нет: сообщение стоит в лобби");
        // Новый вход снимает сообщение.
        app.handle_lobby_action(LobbyAction::Join);
        let Screen::Server(state) = &app.screen else { panic!("сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("лобби") };
        assert_eq!(lobby.exit_notice, None);
    }

    #[test]
    fn lost_connection_opens_the_lobby_with_a_toast() {
        let mut app = app_in_room();
        let _ = app.tx.send(UiEvent::Left { notice: "Связь с комнатой потеряна".to_string() });
        app.pump_events();
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })));
        assert!(app.toasts.texts(Instant::now()).contains(&"Связь с комнатой потеряна"), "причина — тостом");
    }

    #[test]
    fn question_does_not_outlive_the_room() {
        let mut app = app_in_room();
        start_recording(&mut app);
        app.handle_room_action(RoomAction::Leave);
        assert!(app.question.is_some());
        // Обрыв связи снял вопрос вместе с комнатой.
        let _ = app.tx.send(UiEvent::Left { notice: String::new() });
        app.pump_events();
        assert_eq!(app.question, None);
        assert!(app.commands.is_none());
    }

    #[test]
    fn late_room_events_after_leaving_change_nothing() {
        let mut app = app_in_room();
        app.handle_room_action(RoomAction::Leave);
        let _ = app.tx.send(UiEvent::MicLevel(0.7));
        let _ = app.tx.send(UiEvent::ScreenFailed { name: "Анна".to_string(), reason: "тик".to_string() });
        let _ = app.tx.send(UiEvent::Recorders(vec!["Вера".to_string()]));
        app.pump_events();
        assert!(app.room_view().is_none(), "комнаты нет");
        assert!(app.toasts.texts(Instant::now()).is_empty(), "о записи чужого в лобби не говорят");
    }

    #[test]
    fn copy_link_shows_the_toast() {
        let mut app = app_in_lobby();
        {
            let Screen::Server(state) = &mut app.screen else { panic!("ожидается сервер") };
            let ServerView::Lobby(lobby) = &mut state.view else { panic!("ожидается лобби") };
            lobby.chrome.menu_open = true;
        }
        app.handle_lobby_action(LobbyAction::CopyLink);
        assert!(app.toasts.texts(Instant::now()).iter().any(|t| *t == "Ссылка скопирована"));
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert!(!lobby.chrome.menu_open, "меню сервера закрылось по клику пункта");
        // Буфер обмена проверяется живой приёмкой: без окна вставки нет.
    }

    #[test]
    fn saved_name_lands_in_the_settings_and_shows_the_toast() {
        let mut app = app_in_lobby();
        app.handle_lobby_action(LobbyAction::SaveName("Дима".into()));
        assert_eq!(app.settings.name, "Дима");
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert_eq!(lobby.chrome.name_draft, None, "поповер имени закрылся");
        assert_eq!(lobby.user_name, "Дима", "строка пользователя показывает сохранённое имя");
        assert!(app.toasts.texts(Instant::now()).iter().any(|t| *t == "Имя изменено. Новое имя появится при следующем входе в комнату"));
    }

    #[test]
    fn create_success_saves_the_secret_and_opens_the_lobby() {
        let mut app = app_in_connect();
        let secret = "organizer";
        let created = Created {
            server: ServerBrief { id: "Ab3xYzQwEr12".into(), name: "Штаб".into() },
            rooms: vec![room()],
            url: URL.into(),
        };
        let _ = app.created_tx.send(Ok(created));
        app.pump_events();
        assert_eq!(app.settings.organizer_secret, secret);
        assert_eq!(app.settings.name, "Дима", "«Создать» сохраняет имя с экрана (решение 12)");
        assert_eq!(app.settings.server_url, SERVICE, "адрес сервиса — из первого созданного");
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })));
        assert_eq!(app.settings.servers.first().map(|s| s.name.as_str()), Some("Штаб"));
    }

    #[test]
    fn create_does_not_save_an_empty_name() {
        let mut app = app_in_connect();
        let Screen::Connect(connect) = &mut app.screen else { panic!("ожидается «Добавить сервер»") };
        connect.name = "   ".into();
        app.settings.name = "Анна".into();
        let created = Created {
            server: ServerBrief { id: "Ab3xYzQwEr12".into(), name: "Штаб".into() },
            rooms: vec![room()],
            url: URL.into(),
        };
        let _ = app.created_tx.send(Ok(created));
        app.pump_events();
        assert_eq!(app.settings.name, "Анна", "пустое имя после trim не сохраняется");
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })), "сервер открывается");
    }

    #[test]
    fn create_failure_lands_in_the_dialog() {
        let mut app = app_in_connect();
        let _ = app.created_tx.send(Err(ApiError::BadOrganizerSecret));
        app.pump_events();
        let Screen::Connect(connect) = &app.screen else { panic!("ожидается «Добавить сервер»") };
        let create = connect.create.as_ref().expect("диалог открыт");
        assert_eq!(create.failed, Some(ApiError::BadOrganizerSecret), "401 экран рисует под полем секрета");

        let mut app = app_in_connect();
        let _ = app.created_tx.send(Err(ApiError::ServerUnavailable));
        app.pump_events();
        let Screen::Connect(connect) = &app.screen else { panic!("ожидается «Добавить сервер»") };
        let create = connect.create.as_ref().expect("диалог открыт");
        assert_eq!(create.failed, Some(ApiError::ServerUnavailable), "недоступен — над кнопками с «Повторить»");

        // Текст 401 рисует сам экран: отказ в `failed` показывается под полем секрета.
        let ctx = egui::Context::default();
        let mut connect = Connect {
            link_text: String::new(),
            check: LinkCheck::default(),
            name: String::new(),
            name_error: None,
            create: Some(CreateServer {
                name: "Штаб".into(),
                secret: "с".into(),
                url: SERVICE.into(),
                busy: false,
                failed: Some(ApiError::BadOrganizerSecret),
                ..Default::default()
            }),
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
            ..Default::default()
        };
        ctx.run_ui(input.clone(), |ui| {
            let _ = crate::ui::screens::connect::show(ui, &ctx, &mut connect, &Settings::default());
        })
        .drop_without_applying_deltas();
        let mut output = ctx.run_ui(input, |ui| {
            let _ = crate::ui::screens::connect::show(ui, &ctx, &mut connect, &Settings::default());
        });
        let shapes: Vec<_> = output.shapes.drain(..).collect();
        output.drop_without_applying_deltas();
        assert!(
            shapes.iter().any(|clipped| matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text() == "Неверный секрет организатора")),
            "«Неверный секрет организатора» не нарисован под полем секрета"
        );
    }

    /// Идёт ли запись: её нельзя оборвать закрытием окна без вопроса.
    #[test]
    fn only_active_recording_blocks_closing() {
        let with_recording = |recording| {
            let mut app = app_in_room();
            if let Some(view) = app.room_view() {
                view.recording = recording;
            }
            app
        };
        assert!(
            with_recording(RecordingState::Active { folder: PathBuf::from("C:/Записи"), started_at: Instant::now() })
                .recording_active()
        );
        assert!(!with_recording(RecordingState::Finished(PathBuf::from("C:/Записи"))).recording_active());
        assert!(!with_recording(RecordingState::Idle).recording_active());
        assert!(!app_in_lobby().recording_active(), "в лобби записи нет");
        assert!(!app_in_connect().recording_active(), "на входе записи нет");
    }

    #[test]
    fn screen_events_update_the_room_view() {
        let mut app = app_in_room();
        let target = CaptureTarget { kind: CaptureKind::Screen, id: 1, label: "Монитор 1".to_string() };
        {
            let view = app.room_view().expect("встреча открыта");
            view.picker.open();
        }
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Active("Монитор 1".to_string())));
        let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
        let _ = app.tx.send(UiEvent::CaptureSources(Ok(vec![target.clone()])));
        app.pump_events();
        let view = app.room_view().expect("встреча открыта");
        assert_eq!(view.sharing, Sharing::Active("Монитор 1".to_string()));
        assert_eq!(view.watching.as_deref(), Some("a"));
        assert_eq!(view.picker.state, Picker::Listed { sources: vec![target], chosen: None, error: None });
    }

    #[test]
    fn source_list_opens_only_a_picker_that_is_waiting() {
        let mut app = app_in_room();
        let target = CaptureTarget { kind: CaptureKind::Window, id: 7, label: "Документ".to_string() };
        // Пользователь уже передумал: список не открывает окно заново.
        let _ = app.tx.send(UiEvent::CaptureSources(Ok(vec![target])));
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Starting));
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Idle));
        app.pump_events();
        let view = app.room_view().expect("встреча открыта");
        assert!(view.picker.is_closed(), "поздний список после закрытого диалога диалог не открывает");
        assert_eq!(view.sharing, Sharing::Idle);
    }

    #[test]
    fn new_frame_reaches_the_texture_until_the_choice_changes() {
        let mut app = app_in_room();
        {
            let view = app.room_view().expect("встреча открыта");
            view.watching = Some("a".to_string());
        }
        app.media.frames.replace(app.media.frames.generation(), (8, 8), egui::ColorImage::filled([8, 8], egui::Color32::WHITE));
        let ctx = app.ctx.clone();
        app.refresh_room(&ctx);
        let view = app.room_view().expect("встреча открыта");
        assert_eq!(view.screen.size(), Some((8, 8)), "кадр загружен в текстуру");

        // Тот же выбор повторно: кадр остаётся.
        let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
        let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
        app.pump_events();
        let view = app.room_view().expect("встреча открыта");
        assert_eq!(view.screen.size(), Some((8, 8)));

        // Другой выбор: прежний кадр сбрасывается.
        let _ = app.tx.send(UiEvent::Watching(Some("b".to_string())));
        app.pump_events();
        let view = app.room_view().expect("встреча открыта");
        assert_eq!(view.watching.as_deref(), Some("b"));
        assert_eq!(view.screen.size(), None, "кадр прежнего экрана сброшен");
    }

    #[test]
    fn forgetting_the_server_being_checked_ignores_the_late_answer() {
        let mut app = app_at_launch();
        let remembered = app.settings.servers[0].clone();
        let pending = app.pending_link().unwrap();
        // Проверка запуска ещё идёт, а пользователь уже забыл сервер.
        app.handle_servers_action(ServersAction::Forget(remembered.id.clone()));
        assert!(app.settings.servers.is_empty(), "сервер забыт");
        assert_eq!(app.pending_link(), None, "проверка снята");
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert_eq!(servers.status, Status::None, "строка состояния снята");
        // Поздний ответ не открывает лобби и не возвращает сервер в список.
        let _ = app.lookup_tx.send(LookupOutcome { link: pending, result: Ok(server()) });
        app.pump_events();
        assert!(matches!(app.screen, Screen::Servers(_)), "лобби не открылось");
        assert!(app.settings.servers.is_empty(), "сервер не вернулся в список");
    }

    #[test]
    fn back_and_back_into_connect_keeps_the_typed_link() {
        let mut app = app();
        app.handle_servers_action(ServersAction::OpenConnect);
        let Screen::Connect(connect) = &mut app.screen else { panic!("ожидается «Добавить сервер»") };
        connect.link_text = URL.into();
        connect.name = "Дима".into();
        connect.check.on_edit(URL, Instant::now());
        app.handle_connect_action(ConnectAction::Back);
        app.handle_servers_action(ServersAction::OpenConnect);
        let Screen::Connect(connect) = &mut app.screen else { panic!("ожидается «Добавить сервер»") };
        assert_eq!(connect.link_text, URL, "введённая ссылка на месте");
        assert_eq!(connect.name, "Дима", "имя тоже сохранилось");
        // Проверка продолжается с того же места: созревшая ссылка уйдёт в запрос.
        let link = connect.check.due(Instant::now() + Duration::from_millis(400));
        assert_eq!(link.map(|l| l.url()), Some(URL.to_string()), "состояние проверки сохранено");
    }

    #[test]
    fn window_kind_follows_the_screen() {
        let entry = DesiredWindow { title: "kiotalk".into(), size: (760.0, 600.0), min: (760.0, 600.0) };
        let server = DesiredWindow { title: "Штаб — kiotalk".into(), size: (1280.0, 800.0), min: (960.0, 600.0) };
        assert_eq!(app().desired_window(), entry, "вход — узкое окно без уменьшения");
        assert_eq!(
            app_in_connect().desired_window(),
            entry,
            "«Добавить сервер» — тоже вход"
        );
        assert_eq!(app_in_lobby().desired_window(), server, "сервер — широкое окно с минимумом");
    }
}
