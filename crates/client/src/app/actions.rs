//! Действия пользователя: обработка `*Action` экранов и переходы машины состояний
//! (вход, выход, показ, вопросы о выходе).

use std::time::Instant;

use tokio::sync::mpsc;

use kiotalk_core::link::Link;

use crate::api::ApiError;
use crate::audio::devices::LobbyAudio;
use crate::session::{self, SessionCommand, SessionSink, Sharing, Target};
use crate::share::capture::CaptureTarget;
use crate::ui::screens::connect::check::LinkCheck;
use crate::ui::screens::connect::{Connect, ConnectAction};
use crate::ui::screens::lobby::LobbyAction;
use crate::ui::screens::room::dialogs::ExitQuestion;
use crate::ui::screens::room::{RoomAction, RoomMedia};
use crate::ui::screens::servers::{Servers, ServersAction, Status};

use super::{App, EXIT_GRACE, Screen, ServerView};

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
        // Handle не держится: задача сессии живёт независимо от окна, её конец приходит
        // событием `Left`; прерывать встречу извне окно не делает.
        drop(session::spawn(
            target,
            self.settings.name.clone(),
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

    /// «Выйти с сервера»: лобби бросается вместе с опросом — останавливать его отдельно
    /// (`poll.stop()`) незачем, бросается весь вид; окно возвращается к «Ваших серверах»
    /// без строки состояния, сервер остаётся в списке.
    pub(crate) fn exit_server(&mut self) {
        // Вопрос о выходе закрывается вместе с комнатой.
        self.question = None;
        self.commands = None;
        self.pending_link = None;
        self.screen = Screen::Servers(Servers::default());
    }

    pub(crate) fn handle_servers_action(&mut self, action: ServersAction) {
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

    pub(crate) fn handle_connect_action(&mut self, action: ConnectAction) {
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
            // Диалог предзаполняет сам экран при рисовании (`OpenCreate`); после `CancelCreate`
            // поздний ответ отбрасывается в `apply_created` — машине состояний делать нечего.
            ConnectAction::OpenCreate | ConnectAction::CancelCreate => {}
            ConnectAction::Check(link) => {
                let tx = self.check_tx.clone();
                self.rt().spawn(async move {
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
                self.rt().spawn(async move {
                    let result = tokio::task::spawn_blocking(move || crate::api::create_server(&base, &secret, &name))
                        .await
                        .unwrap_or(Err(ApiError::BadResponse));
                    let _ = tx.send(result);
                });
            }
        }
    }

    pub(crate) fn handle_lobby_action(&mut self, action: LobbyAction) {
        match action {
            LobbyAction::Join | LobbyAction::RoomRow => self.join_room(),
            LobbyAction::ExitServer => self.exit_server(),
            LobbyAction::CopyLink => {
                let Screen::Server(state) = &mut self.screen else {
                    return;
                };
                let ServerView::Lobby(lobby) = &mut state.view else {
                    return;
                };
                // Пункт меню закрывает его: иначе меню остаётся раскрытым поверх лобби.
                lobby.chrome.menu_open = false;
                let url = state.link.url();
                self.ctx.copy_text(url);
                self.toasts.push("Ссылка скопирована".to_string());
            }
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
                self.settings.name.clone_from(&name);
                self.save_settings();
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
                self.settings.name.clone_from(&name);
                self.save_settings();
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
            ExitQuestion::LeaveServer => self.exit_server(),
            ExitQuestion::CloseWindow => {
                self.exit_by = Some(Instant::now() + EXIT_GRACE);
                // Сессия закроет запись до выхода из комнаты; окно дождётся события `Left`.
                self.send_command(SessionCommand::Leave);
            }
        }
    }
}
