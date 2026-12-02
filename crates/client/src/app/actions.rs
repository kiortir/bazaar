//! Действия пользователя: обработка `*Action` экранов и переходы машины состояний
//! (вход, выход, показ, вопросы о выходе).

use std::time::Instant;

use tokio::sync::mpsc;

use crate::api::accounts;
use crate::audio::devices::LobbyAudio;
use crate::session::{self, SessionCommand, SessionSink, Sharing, Target};
use crate::share::capture::CaptureTarget;
use crate::ui::screens::lobby::LobbyAction;
use crate::ui::screens::login::{LoginAction, LoginStatus, NO_SERVER};
use crate::ui::screens::room::dialogs::ExitQuestion;
use crate::ui::screens::room::{RoomAction, RoomMedia};
use crate::ui::screens::servers::{Servers, ServersAction, ServersStatus};

use super::{ApiOutcome, App, EXIT_GRACE, Screen, ServerView};

impl App {
    /// Вход в комнату из лобби (8.6): лобби передаёт сессии тёплый тракт и останавливает
    /// опрос, сессия берёт токен и подключается; комната откроется с `UiEvent::Connected`.
    pub(crate) fn join_room(&mut self) {
        let Screen::Server(state) = &mut self.screen else {
            return;
        };
        let ServerView::Lobby(lobby) = &mut state.view else {
            return;
        };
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
        // Новая встреча — новый номер: её конечные события отличимы от поздних концов прежних.
        self.session_seq += 1;
        let session = self.session_seq;
        // Тёплый тракт лобби уходит сессии живым: публикация переиспользует его без старта
        // захвата. Платформенное аудио не роняется (одно на приложение, см.
        // `App::shared_audio`): сессия пользуется им по `Arc` — teardown инстанса отключает
        // подсистему целиком, и лобби виснет на следующем запросе устройств (инцидент
        // 2026-11-27).
        let audio = lobby.audio.as_ref().and_then(LobbyAudio::audio);
        let warm = lobby.audio.as_mut().and_then(LobbyAudio::take_tract);
        let room_id = lobby.room.id.clone();
        let room_name = lobby.room.name.clone();
        // Цель сессии пока собирается по старой форме мира ссылок (совместимость до
        // задачи 5 плана У6): база — адрес сервиса, секрет пуст — токен связи запросит
        // сервис по сессии, когда вход в комнату переедет на `api::room_token`.
        let target = Target {
            link: crate::compat::Link {
                base: self.settings.service_url.clone(),
                secret: String::new(),
            },
            server_name: state.name.clone(),
            room_id,
            room_name,
        };
        // Имя в комнате — отображаемое имя учётной записи; до ответа сервиса его не
        // бывает только в тестах. Параметр уйдёт у сессии в задаче 5 (имя ставит сервис).
        let name = self
            .account
            .as_ref()
            .map(|account| account.display_name.clone())
            .unwrap_or_default();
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
        // Handle не держится: задача сессии живёт независимо от окна, её конец приходит
        // событием `Left`; прерывать встречу извне окно не делает.
        drop(session::spawn(
            target,
            name,
            self.settings.microphone_on,
            self.settings.enhanced_noise_suppression_on,
            warm,
            audio,
            sink,
            receiver,
            session,
            self.rt().handle(),
        ));
    }

    /// «Покинуть встречу» (8.8): команда уходит сессии, лобби открывается не дожидаясь
    /// сети. Поздний конец встречи лобби не тревожит — см. `meeting_left`.
    fn leave_room(&mut self) {
        self.question = None;
        self.send_command(SessionCommand::Leave);
        self.rebuild_lobby();
    }

    /// «К серверам»: лобби бросается вместе с опросом — останавливать его отдельно
    /// (`poll.stop()`) незачем, бросается весь вид; окно возвращается к «Ваших серверах»
    /// с последним известным списком, без сети (Р8). Сервер остаётся в списке, состав
    /// сохраняется.
    // «почему»: `to_*` у clippy — преобразование по ссылке; здесь это переход машины
    // состояний: съедает текущий вид сервера и канал команд, поэтому `&mut self`.
    #[expect(
        clippy::wrong_self_convention,
        reason = "переход машины, а не преобразование: см. док-комментарий"
    )]
    pub(crate) fn to_servers(&mut self) {
        // Вопрос о выходе закрывается вместе с комнатой.
        self.question = None;
        self.commands = None;
        self.screen = Screen::Servers(Servers {
            status: ServersStatus::Ready,
            list: self.known_servers.clone(),
        });
    }

    /// Права на сервер потеряны (403/404 на открытие или опрос, Р10): тост с текстом
    /// отказа, опрос лобби останавливается, «Ваши серверы» со строкой загрузки — список
    /// перечитывается, и сервер, которого больше нет, из него вычистится. Общий
    /// обработчик для ответов `View` и `RoomPoll`.
    ///
    /// `server` — идентификатор из ответа: свой опрос останавливается, пока лобби ещё
    /// на экране; чужой или поздний ответ опроса не трогает, сам он отбрасывается по
    /// месту (у `View` — ожидание на «Ваших серверах», у `RoomPoll` — совпадение
    /// открытого сервера).
    pub(crate) fn access_lost(&mut self, server: &str) {
        self.question = None;
        self.commands = None;
        if let Screen::Server(state) = &mut self.screen
            && state.id == server
            && let ServerView::Lobby(lobby) = &mut state.view
        {
            lobby.poll.stop();
        }
        self.toasts.push(accounts::ApiError::Forbidden.message().to_string());
        self.screen = Screen::Servers(Servers::default());
        self.request_server_list();
    }

    /// «Войти» на экране входа: адрес разбирается без сети, запрос уходит фоновой
    /// задачей, экран переходит в «Подключаемся…» (Р9).
    pub(crate) fn handle_login_action(&mut self, action: LoginAction) {
        let LoginAction::SignIn = action;
        let Screen::Login(state) = &mut self.screen else {
            return;
        };
        // Кнопку и Enter проверил экран (`Login::ready`), машина проверяет ещё раз:
        // действие может прийти из «Повторить» с теми же полями.
        if !state.ready() {
            return;
        }
        // Разбор адреса — чистая функция без сети: нечитаемый адрес отказывает сразу,
        // без запроса и без запоминания (Р9).
        let Some(base) = accounts::normalize_service_url(&state.service_url) else {
            state.error = Some(NO_SERVER);
            return;
        };
        state.status = LoginStatus::Checking;
        state.error = None;
        let username = state.username.trim().to_string();
        let password = state.password.trim().to_string();
        let tx = self.api_tx.clone();
        self.rt().spawn(async move {
            let result = tokio::task::spawn_blocking(move || accounts::login(&base, &username, &password))
                .await
                .unwrap_or(Err(accounts::ApiError::Unavailable));
            let _ = tx.send(ApiOutcome::Login(result));
        });
    }

    pub(crate) fn handle_servers_action(&mut self, action: ServersAction) {
        match action {
            ServersAction::Enter(server) => {
                let Screen::Servers(servers) = &mut self.screen else {
                    return;
                };
                // Пока ответ идёт, экран показывает строку загрузки: список появился,
                // клик принял — прежний список больше не рисуется (прототип 5.1).
                servers.status = ServersStatus::Loading;
                self.request_server_view(server.id);
            }
            ServersAction::Retry => {
                let Screen::Servers(servers) = &mut self.screen else {
                    return;
                };
                // «Повторить» — вся цепочка заново: проверка сессии, затем список (Р8).
                servers.status = ServersStatus::Loading;
                self.request_me();
            }
        }
    }

    pub(crate) fn handle_lobby_action(&mut self, action: LobbyAction) {
        match action {
            LobbyAction::Join | LobbyAction::RoomRow => self.join_room(),
            LobbyAction::ToServers => self.to_servers(),
            LobbyAction::SelectMicrophone(id) => {
                let Screen::Server(state) = &mut self.screen else {
                    return;
                };
                let ServerView::Lobby(lobby) = &mut state.view else {
                    return;
                };
                let Some(audio) = lobby.audio.as_mut() else { return };
                audio.select_microphone(id);
                self.choice = audio.choice.clone();
            }
            LobbyAction::SelectOutput(id) => {
                let Screen::Server(state) = &mut self.screen else {
                    return;
                };
                let ServerView::Lobby(lobby) = &mut state.view else {
                    return;
                };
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
                // Имя живёт до ответа сервиса: профиль меняет `PUT /api/me` (задача 7
                // плана У6), в конфиге имени больше нет.
                if let Screen::Server(state) = &mut self.screen {
                    let ServerView::Lobby(lobby) = &mut state.view else {
                        return;
                    };
                    lobby.chrome.name_draft = None;
                    // Строка пользователя показывает сохранённое имя; комната увидит его
                    // при следующем входе — об этом и тост.
                    lobby.user_name = name;
                }
                self.toasts
                    .push("Имя изменено. Новое имя появится при следующем входе в комнату".to_string());
            }
            LobbyAction::CancelName => {
                if let Screen::Server(state) = &mut self.screen {
                    let ServerView::Lobby(lobby) = &mut state.view else {
                        return;
                    };
                    lobby.chrome.name_draft = None;
                }
            }
        }
    }

    pub(crate) fn handle_room_action(&mut self, action: RoomAction) {
        let command = match action {
            RoomAction::ToServers => {
                // «К серверам» при записи — тот же вопрос (решение 11).
                if self.recording_active() {
                    self.question = Some(ExitQuestion::ToServers);
                } else {
                    self.to_servers();
                }
                return;
            }
            RoomAction::SaveName(name) => {
                let name = name.trim().to_string();
                // Пустое имя экран не пропускает (решение 19): до сюда не доходит.
                if name.is_empty() {
                    return;
                }
                // Имя живёт до ответа сервиса: профиль меняет `PUT /api/me` (задача 7
                // плана У6), в конфиге имени больше нет.
                if let Some(view) = self.room_view() {
                    view.chrome.name_draft = None;
                    // Строка пользователя показывает сохранённое имя; комната увидит его
                    // при следующем входе — об этом и тост.
                    view.user_name = name;
                }
                self.toasts
                    .push("Имя изменено. Новое имя появится при следующем входе в комнату".to_string());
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
                // Источник состояния — кнопка, не список участников: событие сессии.
                let on = match self.room_view() {
                    Some(view) => !view.mic_on,
                    None => return,
                };
                // Оптимистичный отклик: новое состояние рисуем сразу; «в процессе»
                // ставит и снимает сессия, клик его не трогает.
                if let Some(view) = self.room_view() {
                    view.mic_on = on;
                }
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
    pub(crate) fn start_share(&mut self, target: CaptureTarget) {
        if let Some(view) = self.room_view() {
            view.sharing = Sharing::Starting;
        }
        self.send_command(SessionCommand::StartScreenShare { target });
    }

    /// Ответ в вопросе о выходе: подтверждение выполняет то, что пользователь собирался.
    pub(crate) fn answer_exit(&mut self, confirmed: bool) {
        let Some(question) = self.question.take() else { return };
        if !confirmed {
            return;
        }
        match question {
            // Лобби открывается сразу, не дожидаясь сети (8.8).
            ExitQuestion::LeaveRoom => self.leave_room(),
            ExitQuestion::ToServers => self.to_servers(),
            ExitQuestion::CloseWindow => {
                self.exit_by = Some(Instant::now() + EXIT_GRACE);
                // Сессия закроет запись до выхода из комнаты; окно дождётся события `Left`.
                self.send_command(SessionCommand::Leave);
            }
        }
    }
}
