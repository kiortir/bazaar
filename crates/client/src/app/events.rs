//! События: помпаж каналов сессии и сервиса, применение ответов к состоянию экранов.

use std::time::Instant;

use kiotalk_core::link::Link;

use crate::api::{ApiError, Created, ServerInfo};
use crate::audio::devices::DeviceChoice;
use crate::session::{CONNECTION_CONNECTED, JoinError, SessionCommand, Sharing, UiEvent};
use crate::share::capture::CaptureTarget;
use crate::ui::screens::lobby::{Lobby, Poll};
use crate::ui::screens::room::Room;
use crate::ui::screens::servers::{Servers, Status};

use super::{App, LookupOutcome, ParticipantsOutcome, Screen, ServerState, ServerView};

impl App {
    pub(crate) fn pump_events(&mut self) {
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

    #[expect(
        clippy::too_many_lines,
        reason = "разбор событий сессии — монолитный диспетчер: ветка — одно присваивание состояния окна"
    )]
    fn apply_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Connected { .. } => self.room_connected(),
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
                    if let Some(row) = view
                        .participants
                        .iter()
                        .find(|row| Some(row.identity.as_str()) == view.watching.as_deref())
                    {
                        view.watched_name = Some(row.name.clone());
                    }
                    ended
                });
                for name in ended.unwrap_or_default() {
                    self.toasts.push(format!("{name} закончил(а) показ"));
                }
            }
            UiEvent::Devices {
                microphones,
                outputs,
                microphone,
                output,
            } => {
                if let Some(view) = self.room_view() {
                    view.microphones = microphones;
                    view.outputs = outputs;
                    view.microphone.clone_from(&microphone);
                    view.output.clone_from(&output);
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
            UiEvent::CaptureSources(result) => self.capture_sources(result),
            UiEvent::CaptureThumbnail { kind, id, image } => {
                if let Some(view) = self.room_view() {
                    view.picker.thumbnail(kind, id, image);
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
            UiEvent::JoinFailed { error, session } => self.join_failed(session, error),
            UiEvent::Left { notice, session } => self.meeting_left(session, notice),
            // Сообщения сессии — тосты: прежний жёлтый блок с «Скрыть» ушёл.
            UiEvent::Notice(text) => self.toasts.push(text),
            UiEvent::NoticeFolder { text, folder } => self.toasts.push_folder(text, folder),
            UiEvent::MicLevel(level) => {
                if let Some(view) = self.room_view() {
                    view.mic_level = level;
                }
            }
            // Сессия подтвердила оптимистичный клик или вернула кнопку на факт:
            // настройку не трогаем — её ведёт действие.
            UiEvent::Microphone { on, pending } => {
                if let Some(view) = self.room_view() {
                    view.microphone_changed(on, pending);
                }
            }
        }
    }

    /// Сессия подключилась: комната сменяет лобби; выбранные в приложении устройства
    /// применяются сразу, не дожидаясь списков (решение 10).
    fn room_connected(&mut self) {
        // Имя комнаты сессия берёт из цели входа, а цель — из лобби; комнате нужен `RoomInfo`
        // лобби — с идентификатором.
        let (server_name, info, user_name) = match &self.screen {
            Screen::Server(state) => match &state.view {
                ServerView::Lobby(lobby) => (
                    state.info.server.name.clone(),
                    lobby.room.clone(),
                    lobby.user_name.clone(),
                ),
                ServerView::Room(_) => return,
            },
            _ => return,
        };
        // Медиа остаются и у приложения: через них окно и сессия делят кадры показа.
        let view = Room::new(
            self.media.clone(),
            info,
            server_name,
            user_name,
            self.settings.enhanced_noise_suppression_on,
            // Кнопка входит в последнем известном состоянии, без мигания до первого события.
            self.settings.microphone_on,
        );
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
    /// никуда; прочий отказ остаётся в лобби под кнопкой, остановленный на входе тракт
    /// строится заново (платформенное аудио общее, пересборка `LobbyAudio` подсистему
    /// не трогает), а опрос начинается по расписанию с начала — он продолжается, пока
    /// открыто лобби (8.5). Отказ прежней попытки входа отбрасывается: пока он шёл,
    /// пользователь мог открыть новый лобби и войти снова.
    fn join_failed(&mut self, session: u64, error: JoinError) {
        if session != self.session_seq {
            return;
        }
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
        // Тракт лобби остановлен на входе: строим заново поверх того же платформенного аудио
        // (до borrow экрана — lobby_audio занимает self целиком).
        let audio = self.lobby_audio();
        let Screen::Server(state) = &mut self.screen else {
            return;
        };
        let ServerView::Lobby(lobby) = &mut state.view else {
            return;
        };
        lobby.joining = false;
        lobby.join_error = Some(error);
        lobby.poll = Poll::start(Instant::now());
        lobby.audio = Some(audio);
    }

    /// Встреча закончилась. После подтверждённого закрытия окна окно закрывается. Обрыв связи
    /// в комнате открывает лобби того же сервера, причина — тостом (вход заново придёт с
    /// шагом 5). Если пользователь уже вышел («Выйти», «Выйти с сервера»), причина конца
    /// встречи — сообщением в лобби под кнопкой (раздел 8: «Запись не закрылась при выходе»).
    /// Конец прежней встречи отбрасывается: пока сессия дообиралась, окно могло открыть
    /// следующую — поздний `Left` иначе обнуил бы её канал команд и выкинул из комнаты.
    fn meeting_left(&mut self, session: u64, notice: String) {
        if session != self.session_seq {
            return;
        }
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
    pub(crate) fn rebuild_lobby(&mut self) {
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
                    servers.status = Status::Failed {
                        link: outcome.link,
                        error,
                    };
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
        self.screen = Screen::Servers(Servers {
            status: Status::Failed { link, error },
            forget: None,
        });
    }

    /// Сервис признал ссылку: сервер запоминается, окно открывает лобби (8.4).
    pub(crate) fn open_server(&mut self, link: Link, info: ServerInfo) {
        let Some(room) = info.rooms.first().cloned() else {
            // Сервер без комнат — ответ, который не разобрать (8.4).
            return self.fail_server(link, ApiError::BadResponse);
        };
        // Сервер ставится первым в список — новый добавляет. Адрес сервиса берётся
        // из первой ссылки, по которой вошли, если его ещё не задали.
        if self.settings.server_url.is_empty() {
            self.settings.server_url.clone_from(&link.base);
        }
        self.settings
            .touch_server(&info.server.id, &info.server.name, &link.url());
        self.save_settings();
        let user_name = self.settings.name.clone();
        let audio = self.lobby_audio();
        let lobby = Lobby::new(info.server.name.clone(), room, audio, user_name);
        self.screen = Screen::Server(ServerState {
            link,
            info,
            view: ServerView::Lobby(lobby),
        });
    }

    /// Опрос лобби (8.5): первый — сразу при открытии, дальше раз в 5 секунд, пока
    /// лобби открыто. Запрос уходит на канал, ответ разбирает `apply_participants`.
    pub(crate) fn poll_lobby(&mut self) {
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
        self.rt().spawn(async move {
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
                    let ServerView::Lobby(lobby) = &mut state.view else {
                        return;
                    };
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
                Some(create) => {
                    if let Ok(link) = Link::parse(&created.url) {
                        // Сервис не возвращает секрет и имя пользователя: секрет — из формы
                        // диалога, имя — с экрана (решение 12).
                        let success = Some((
                            create.secret.clone(),
                            connect.name.trim().to_string(),
                            link,
                            ServerInfo {
                                server: created.server,
                                rooms: created.rooms,
                            },
                        ));
                        connect.create = None;
                        success
                    } else {
                        create.busy = false;
                        create.failed = Some(ApiError::BadResponse);
                        None
                    }
                }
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
        let Some((secret, name, link, info)) = success else {
            return;
        };
        self.settings.organizer_secret = secret;
        // «Создать» сохраняет имя, как «Войти» (решение 12), — но у диалога нет поля
        // для отказа: пустое имя после trim просто остаётся прежним.
        if !name.is_empty() {
            self.settings.name = name;
        }
        self.open_server(link, info);
    }

    /// Список мониторов и окон для «Что показать». Список нужен, только пока диалог
    /// его ждёт: после «Отмена» он окно не открывает.
    fn capture_sources(&mut self, result: Result<Vec<CaptureTarget>, String>) {
        if let Some(view) = self.room_view() {
            view.picker.listed(result);
        }
    }
}
