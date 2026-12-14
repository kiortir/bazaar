//! Действия пользователя: обработка `*Action` экранов и переходы машины состояний
//! (вход, выход, показ, вопросы о выходе).

use std::time::Instant;

use tokio::sync::mpsc;

use crate::api;
use crate::audio::devices::LobbyAudio;
use crate::session::{self, SessionCommand, SessionSink, Sharing, Target};
use crate::share::capture::CaptureTarget;
use crate::ui::screens::leave_ask::LeaveAsk;
use crate::ui::screens::lobby::LobbyAction;
use crate::ui::screens::login::{LoginAction, LoginStatus, NO_SERVER};
use crate::ui::screens::profile::{Profile, ProfileAction};
use crate::ui::screens::room::dialogs::ExitQuestion;
use crate::ui::screens::room::{RoomAction, RoomMedia};
use crate::ui::screens::servers::{Servers, ServersAction, ServersStatus};
use crate::ui::screens::shell::UserLineAction;

use super::{App, EXIT_GRACE, LoginAttempt, PasswordWindow, PendingLeave, Screen, ServerView};

impl App {
    /// Вход в комнату из лобби (8.6, Р12): лобби передаёт сессии тёплый тракт и
    /// останавливает опрос, сессия берёт у сервиса токен связи по сессии учётной записи
    /// и подключается; комната откроется с `UiEvent::Connected`.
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
        // Цель входа: сессия учётной записи (адрес, токен) и комната открытого сервера.
        // Личность и имя в `LiveKit` ставит сервис в токене связи.
        #[cfg(windows)]
        let shared = {
            self.devices.room_enabled = self.devices.meetings_supported();
            self.devices.room_enabled
        };
        #[cfg(not(windows))]
        let shared = false;
        let target = Target {
            service_url: self.settings.service_url.clone(),
            session_token: self.settings.session_token.clone(),
            server_id: state.id.clone(),
            room_id: lobby.room.id.clone(),
            room_name: lobby.room.name.clone(),
            server_name: state.name.clone(),
            journal: self.account.as_ref().and_then(|account| {
                let root = dirs::data_local_dir()?.join(kiotalk_core::APP_NAME).join("meetings");
                Some(
                    crate::meetings::journal::Journal::new(&root, &self.settings.service_url, &account.id)
                        .with_registration(shared),
                )
            }),
        };
        #[cfg(windows)]
        self.devices.join_policy(target.journal.clone());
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

    /// Уходящее действие из комнаты (Р16): идёт запись — сначала существующий вопрос
    /// о записи (6.5), намерение ставится после подтверждения; иначе встреча
    /// закрывается сразу, а намерение исполняется на `UiEvent::Left`.
    fn leave_from_room(&mut self, intent: PendingLeave) {
        if self.recording_active() {
            self.question = Some(match intent {
                PendingLeave::ToServers => ExitQuestion::ToServers,
                PendingLeave::LeaveServer => ExitQuestion::LeaveServer,
                PendingLeave::SignOut => ExitQuestion::SignOut,
            });
            return;
        }
        self.close_meeting_with(intent);
    }

    /// Запись уже согласована (или её нет): встреча закрывается существующей командой,
    /// намерение ставится до закрытия и исполняется на `UiEvent::Left` (Р16).
    fn close_meeting_with(&mut self, intent: PendingLeave) {
        self.pending = Some(intent);
        self.send_command(SessionCommand::Leave);
    }

    /// «К серверам»: лобби бросается вместе с опросом — останавливать его отдельно
    /// (`poll.stop()`) незачем, бросается весь вид; окно возвращается к «Ваших серверах»
    /// с последним известным списком, без сети (Р8). Сервер остаётся в списке, состав
    /// сохраняется. Из комнаты приходит как `PendingLeave::ToServers` после конца
    /// встречи (`meeting_left`).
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
            chrome: crate::ui::screens::shell::Chrome::default(),
        });
    }

    /// Права на сервер потеряны (403/404 на открытие или опрос, Р10): тост с текстом
    /// отказа, опрос лобби останавливается, «Ваши серверы» со строкой загрузки — список
    /// перечитывается, и сервер, которого больше нет, из него вычистится. Общий
    /// обработчик для ответов `View` и `RoomPoll`. Подтверждение «Покинуть сервер?» и
    /// его намерение закрываются вместе с сервером: покидать уже нечего.
    ///
    /// `server` — идентификатор из ответа: свой опрос останавливается, пока лобби ещё
    /// на экране; чужой или поздний ответ опроса не трогает, сам он отбрасывается по
    /// месту (у `View` — ожидание на «Ваших серверах», у `RoomPoll` — совпадение
    /// открытого сервера).
    pub(crate) fn access_lost(&mut self, server: &str) {
        self.question = None;
        self.leave_ask = None;
        self.pending = None;
        self.commands = None;
        if let Screen::Server(state) = &mut self.screen
            && state.id == server
            && let ServerView::Lobby(lobby) = &mut state.view
        {
            lobby.poll.stop();
        }
        self.toasts.push(api::ApiError::Forbidden.message().to_string());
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
        let Some(base) = api::normalize_service_url(&state.service_url) else {
            state.error = Some(NO_SERVER);
            return;
        };
        state.status = LoginStatus::Checking;
        state.error = None;
        let username = state.username.trim().to_string();
        // Пароль — как введён: пробелы по краям могут быть его частью (смена пароля
        // передаёт содержимое как есть), обрезаются только логин и адрес.
        let password = state.password.clone();
        // Запрос — общий с авто-перелогином: оба ответа приходят как `ApiOutcome::Login`
        // (Р15), чья это попытка, помечает `LoginAttempt`.
        self.request_login(base, username, password, LoginAttempt::Manual);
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
            // Строка пользователя на «Ваших серверах» (Р14).
            ServersAction::User(action) => self.handle_user_line_action(action),
            #[cfg(windows)]
            ServersAction::Meetings => self.open_meetings(),
        }
    }

    pub(crate) fn handle_lobby_action(&mut self, action: LobbyAction) {
        match action {
            LobbyAction::Join | LobbyAction::RoomRow => self.join_room(),
            LobbyAction::ToServers => self.to_servers(),
            // Подтверждение — на обеих поверхностях (поправка ревью): из лобби после
            // него удаление уходит сразу.
            LobbyAction::LeaveServer => self.ask_to_leave_server(),
            LobbyAction::User(action) => self.handle_user_line_action(action),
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
        }
    }

    /// «Покинуть сервер» (Р16, поправка ревью): пункт меню на обеих поверхностях сразу
    /// открывает подтверждение «Покинуть сервер?» (У5 5.6) — модально, до закрытия
    /// встречи. Намерение ставится до ответа: «Отмена» его снимет, встречу оно не
    /// трогает.
    fn ask_to_leave_server(&mut self) {
        let Screen::Server(state) = &self.screen else {
            return;
        };
        self.pending = Some(PendingLeave::LeaveServer);
        self.leave_ask = Some(LeaveAsk {
            server: state.name.clone(),
        });
    }

    /// «Выйти из учётной записи» — полный поток (Р16): в комнате встреча закрывается
    /// прежде (при записи — существующий вопрос), намерение исполняется на `Left`;
    /// вне комнаты — токен стёрт сразу, «Вход», logout фоном.
    pub(crate) fn handle_user_line_action(&mut self, action: UserLineAction) {
        match action {
            // Поповер открыла сама `user_line` — окну делать нечего.
            UserLineAction::ShowMenu => {}
            UserLineAction::Profile => self.open_profile(),
            UserLineAction::SignOut => {
                if self.in_room() {
                    self.leave_from_room(PendingLeave::SignOut);
                } else {
                    self.sign_out();
                }
            }
        }
    }

    /// Полный выход из учётной записи (Р16): токен стёрт локально сразу, «Вход» с
    /// предзаполненным адресом и пустыми полями; `POST /api/logout` уходит фоном без
    /// ожидания — ответ окно не ждёт, экран меняется ещё до него. `pub(crate)`: тот же
    /// выход делает конец встречи с отложенным намерением `SignOut` (`meeting_left`).
    pub(crate) fn sign_out(&mut self) {
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        self.sign_out_silently();
        // Ответ logout не интересен: пользователь уже вышел, и экран на него не реагирует.
        self.rt().spawn(async move {
            let _ = tokio::task::spawn_blocking(move || api::logout(&base, &token)).await;
        });
    }

    /// Открывает диалог профиля с текущим именем учётной записи; без учётной записи
    /// диалога нет (Р8).
    fn open_profile(&mut self) {
        let Some(account) = self.account.as_ref() else {
            return;
        };
        self.profile = Some(Profile::new(account.display_name.clone()));
    }

    /// «Сохранить», «Сменить пароль» и «Закрыть» в профиле (Р15): запросы уходят
    /// фоном, `busy` держит кнопки обеих секций до ответа.
    pub(crate) fn handle_profile_action(&mut self, action: ProfileAction) {
        match action {
            ProfileAction::Close => self.profile = None,
            #[cfg(windows)]
            ProfileAction::Devices => self.open_devices(),
            #[cfg(windows)]
            ProfileAction::Recognition => self.open_recognition(),
            ProfileAction::SaveName => {
                let Some(profile) = self.profile.as_mut() else {
                    return;
                };
                // Кнопку проверил экран (`name_ready`), машина проверяет ещё раз:
                // имя уходит после trim (сервис отбрасывает края и отклонил бы иное).
                if !profile.name_ready() || profile.busy {
                    return;
                }
                let name = profile.name.trim().to_string();
                profile.busy = true;
                self.request_name_change(name);
            }
            ProfileAction::ChangePassword => {
                let Some(profile) = self.profile.as_mut() else {
                    return;
                };
                if !profile.password_ready() || profile.busy {
                    return;
                }
                let old = profile.old_password.clone();
                let new = profile.new_password.clone();
                profile.busy = true;
                // Окно смены пароля открывается здесь, а не в диалоге: диалог
                // можно закрыть, не дожидаясь ответа (OW-24).
                self.password_window = PasswordWindow::Changing;
                self.request_password_change(old, new);
            }
        }
    }

    pub(crate) fn handle_room_action(&mut self, action: RoomAction) {
        let command = match action {
            RoomAction::ToServers => {
                // «К серверам» из комнаты (Р16): при записи — сначала вопрос (решение 11),
                // иначе встреча закрывается, переход — на конец встречи.
                self.leave_from_room(PendingLeave::ToServers);
                return;
            }
            RoomAction::LeaveServer => {
                // «Покинуть сервер» из комнаты (поправка ревью): как и в лобби, пункт
                // меню сразу открывает подтверждение (У5 5.6) — модально, не трогая
                // встречу; Confirm продолжит обычным закрытием встречи.
                self.ask_to_leave_server();
                return;
            }
            RoomAction::User(action) => {
                // Действия строки пользователя — не команды сессии, обрабатываются окном.
                self.handle_user_line_action(action);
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
            // Уходящие действия (Р16): встреча закрывается, намерение исполняется на `Left`.
            ExitQuestion::ToServers => self.close_meeting_with(PendingLeave::ToServers),
            ExitQuestion::LeaveServer => self.close_meeting_with(PendingLeave::LeaveServer),
            ExitQuestion::SignOut => self.close_meeting_with(PendingLeave::SignOut),
            ExitQuestion::CloseWindow => {
                self.exit_by = Some(Instant::now() + EXIT_GRACE);
                // Сессия закроет запись до выхода из комнаты; окно дождётся события `Left`.
                self.send_command(SessionCommand::Leave);
            }
        }
    }

    /// Ответ в подтверждении «Покинуть сервер?» (У5 5.6) — по образцу `answer_exit`.
    /// Подтверждение на обеих поверхностях (поправка ревью): из комнаты — обычное
    /// закрытие встречи (при записи — существующий вопрос), удаление уйдёт после
    /// `Left`; из лобби — удаление сразу. «Отмена» (фон, Esc) снимает намерение,
    /// и ничего не уходит.
    pub(crate) fn answer_pending(&mut self, confirmed: bool) {
        self.leave_ask = None;
        let Some(pending) = self.pending.take() else { return };
        if !confirmed {
            return;
        }
        // Через подтверждение проходит только покидание: «К серверам» и «Выйти из
        // учётной записи» из лобби исполняются сразу при выборе.
        let PendingLeave::LeaveServer = pending else {
            return;
        };
        if self.in_room() {
            self.leave_from_room(PendingLeave::LeaveServer);
            return;
        }
        let Screen::Server(state) = &self.screen else {
            return;
        };
        self.request_leave(state.id.clone());
    }
}
