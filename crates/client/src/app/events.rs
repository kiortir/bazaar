//! События: помпаж каналов сессии и сервиса, применение ответов к состоянию экранов.

use std::time::Instant;

use crate::api::{self, Account, ApiError, RoomMember, ServerBrief, ServerInfo};
use crate::audio::devices::DeviceChoice;
use crate::session::{CONNECTION_CONNECTED, JoinError, SessionCommand, Sharing, UiEvent};
use crate::share::capture::CaptureTarget;
use crate::ui::screens::lobby::{Lobby, Poll};
use crate::ui::screens::login::{Login, LoginStatus};
use crate::ui::screens::profile::{NAME_NOT_SAVED, PASSWORD_CHANGED, WRONG_OLD_PASSWORD};
use crate::ui::screens::room::Room;
use crate::ui::screens::servers::{Servers, ServersStatus};
use crate::update::{UpdateOffer, UpdateUi};

use super::{ApiOutcome, App, LoginAttempt, PasswordWindow, PendingLeave, Screen, ServerState, ServerView};

/// Чей 401 вне входа (OW-24): старого токена в окне смены пароля или истёкшей
/// сессии. Один диспетчер решает для всех «401 вне входа» — иначе ветки расходятся.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StaleToken {
    /// Запрос ушёл со старым токеном: сессия заменяется перелогином, ответ не
    /// кончина сессии — повтор запроса уйдёт с новым токеном.
    OldToken,
    /// Сессия кончилась на самом деле: тихий выход (`session_expired`).
    Expired,
}

impl App {
    pub(crate) fn pump_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.apply_event(event);
        }
        while let Ok(outcome) = self.api_rx.try_recv() {
            self.apply_outcome(outcome);
        }
        #[cfg(windows)]
        if self
            .poll_device_settings()
            .and_then(|()| self.poll_delivery())
            .and_then(|()| self.poll_inputs())
            .and_then(|()| self.poll_queue())
            .and_then(|()| self.poll_history())
            .and_then(|()| self.poll_policy())
            == Err(ApiError::Unauthorized)
            && self.dispatch_unauthorized() == StaleToken::Expired
        {
            self.session_expired();
        }
    }

    /// Ответ сервиса (Р8–Р10): один разбор по вариантам `ApiOutcome`.
    fn apply_outcome(&mut self, outcome: ApiOutcome) {
        match outcome {
            ApiOutcome::Login { base, attempt, result } => self.apply_login(base, attempt, result),
            ApiOutcome::Me(result) => self.apply_me(result),
            ApiOutcome::Servers(result) => self.apply_servers(result),
            ApiOutcome::View { server, result } => self.apply_view(&server, result),
            ApiOutcome::RoomPoll { server, result } => self.apply_room_poll(&server, result),
            ApiOutcome::Name(result) => self.apply_name(result),
            ApiOutcome::Password { new, result } => self.apply_password(new, result),
            ApiOutcome::Leave { server, result } => self.apply_leave(&server, result),
        }
    }

    /// Ответ на «Войти» (Р9) и на авто-перелогин после смены пароля (Р15): чья это
    /// попытка, несёт `attempt` — ответ применяется только своей попытке.
    fn apply_login(&mut self, base: String, attempt: LoginAttempt, result: Result<api::Login, ApiError>) {
        // Ответ авто-перелогина применяется, только пока окно его ждёт: поздний
        // или догнавший уже вышедшего пользователя ответ — чужой, молча опускается.
        match attempt {
            LoginAttempt::Relogin => {
                if self.password_window == PasswordWindow::Relogining {
                    self.apply_relogin(result);
                }
                return;
            }
            LoginAttempt::Manual => {}
        }
        // Поздний ответ (пользователь уже ушёл с «Входа») не применяется; на «Входе»
        // ответ ждут только с «Подключаемся…» — успех перелогина, догнавший уже
        // вышедшего пользователя, в окно сам не входит.
        let Screen::Login(state) = &mut self.screen else {
            return;
        };
        if state.status != LoginStatus::Checking {
            return;
        }
        state.status = LoginStatus::Idle;
        let login = match result {
            Ok(login) => login,
            Err(error) => {
                // Тексты отказов — константы маршрутов учётных записей; у «Сервер
                // недоступен» экран сам рисует «Повторить» (`Login::retryable`).
                state.error = Some(error.message());
                return;
            }
        };
        // Адрес — тот, куда ушёл запрос (нормализованный в `handle_login_action`):
        // поле редактируется, пока идёт «Подключаемся…», и токен одного сервиса
        // не сохраняется с адресом другого.
        self.settings.service_url = base;
        self.settings.session_token = login.token;
        self.account = Some(login.account);
        #[cfg(windows)]
        self.start_devices();
        self.save_settings();
        self.screen = Screen::Servers(Servers::default());
        self.request_server_list();
    }

    /// Ответ авто-перелогина (Р15): успех — новый токен в конфиг, учётная запись
    /// свежая, тост и закрытие профиля; неудача — сессий больше нет (токен отозван
    /// сменой пароля): конец сессии через `session_expired` (OW-23) — во время
    /// встречи встреча закрывается первой, и за «Входом» не остаётся живых
    /// микрофона и записи; без встречи — обычный тихий выход.
    fn apply_relogin(&mut self, result: Result<api::Login, ApiError>) {
        self.password_window = PasswordWindow::None;
        if let Ok(login) = result {
            self.settings.session_token = login.token;
            self.account = Some(login.account);
            #[cfg(windows)]
            self.start_devices();
            self.save_settings();
            self.profile = None;
            self.toasts.push(PASSWORD_CHANGED.to_string());
        } else {
            self.session_expired();
        }
    }

    /// Ответ смены отображаемого имени (Р15): успех — учётная запись на окне
    /// обновляется сразу (строка пользователя и сайдбар рисуют из неё), своя плитка
    /// получает имя через `Room::apply_name`, диалог закрывается; тоста нет —
    /// подтверждение сам факт. Отказ — под секцией имени (Р17); 401 — сессия кончилась:
    /// тихий конец сессии (`session_expired`), а не резервный текст в диалоге.
    fn apply_name(&mut self, result: Result<Account, ApiError>) {
        match result {
            Ok(account) => {
                let display_name = account.display_name.clone();
                self.account = Some(account);
                if let Some(view) = self.room_view() {
                    view.apply_name(display_name);
                }
                self.profile = None;
            }
            Err(ApiError::Unauthorized) => self.session_expired(),
            Err(error) => {
                if let Some(profile) = self.profile.as_mut() {
                    profile.busy = false;
                    profile.name_error = Some(match error {
                        ApiError::Rejected => NAME_NOT_SAVED,
                        other => other.message(),
                    });
                }
            }
        }
    }

    /// Ответ смены пароля (Р15): успех — сервис отозвал все сессии учётки, окно
    /// перелогинивается само (`POST /api/login` с новым паролем); отказ — под секцией
    /// пароля (Р17); 401 — сессия кончилась до смены: тихий конец сессии, перелогин
    /// не заводится. Ответ перелогина придёт как `ApiOutcome::Login`.
    fn apply_password(&mut self, new: String, result: Result<(), ApiError>) {
        // Окно мёртво (из него вышли во время запроса — `sign_out_silently`) —
        // ответ чужой: ни авто-перелогина, ни ошибок мёртвого окна наружу
        // (ревью ветки уборки остатков, симметрично метке `LoginAttempt`).
        if self.password_window == PasswordWindow::None {
            return;
        }
        match result {
            Ok(()) => {
                // Смена прошла: окно продолжается авто-перелогином — его ответ
                // применится по метке `LoginAttempt::Relogin`.
                self.password_window = PasswordWindow::Relogining;
                let base = self.settings.service_url.clone();
                let username = self
                    .account
                    .as_ref()
                    .map(|account| account.username.clone())
                    .unwrap_or_default();
                self.request_login(base, username, new, LoginAttempt::Relogin);
            }
            Err(ApiError::Unauthorized) => self.session_expired(),
            Err(error) => {
                self.password_window = PasswordWindow::None;
                if let Some(profile) = self.profile.as_mut() {
                    profile.busy = false;
                    profile.password_error = Some(match error {
                        ApiError::Rejected => WRONG_OLD_PASSWORD,
                        other => other.message(),
                    });
                }
            }
        }
    }

    /// Ответ молчаливой проверки `/api/me` (Р8): учётная запись известна — за списком;
    /// 401 — сессии больше нет, тихий выход на «Вход» (в окне смены пароля — как
    /// сетевой сбой, см. `dispatch_unauthorized`); прочее — «Повторить», токен
    /// не тронут (сетевой сбой не равен 401).
    fn apply_me(&mut self, result: Result<Account, ApiError>) {
        match result {
            Ok(account) => {
                self.account = Some(account);
                #[cfg(windows)]
                self.start_devices();
                // Список запрашивается там, где его ждут: «Ваши серверы» в загрузке.
                if matches!(self.screen, Screen::Servers(_)) {
                    self.request_server_list();
                }
            }
            Err(ApiError::Unauthorized) => match self.dispatch_unauthorized() {
                StaleToken::Expired => self.session_expired(),
                // 401 от старого токена в окне смены пароля: сессия жива — как
                // сетевой сбой, «Сервер недоступен» с самоисцелением «Повторить».
                StaleToken::OldToken => {
                    if let Screen::Servers(servers) = &mut self.screen {
                        servers.status = ServersStatus::Unavailable;
                    }
                }
            },
            Err(_) => {
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.status = ServersStatus::Unavailable;
                }
            }
        }
    }

    /// Ответ списка «Ваших серверов» (Р10): показанный список — в порядке привычки
    /// (знакомые как привыкли, новые в конце в порядке сервиса), привычка
    /// дополняется и сохраняется; 401 — конец сессии (в окне смены пароля — как
    /// сетевой сбой, см. `dispatch_unauthorized`); прочий отказ — «Повторить».
    fn apply_servers(&mut self, result: Result<Vec<ServerBrief>, ApiError>) {
        // Поздний ответ (экран уже сменился) не применяется.
        if !matches!(self.screen, Screen::Servers(_)) {
            return;
        }
        match result {
            Ok(list) => {
                let list = by_habit(list, &self.settings.servers);
                let ids: Vec<String> = list.iter().map(|server| server.id.clone()).collect();
                self.settings.sync_server_order(&ids);
                self.save_settings();
                self.known_servers.clone_from(&list);
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.status = ServersStatus::Ready;
                    servers.list = list;
                }
            }
            Err(ApiError::Unauthorized) => match self.dispatch_unauthorized() {
                StaleToken::Expired => self.session_expired(),
                // 401 от старого токена в окне смены пароля: сессия жива — как
                // сетевой сбой, «Сервер недоступен» с самоисцелением «Повторить».
                StaleToken::OldToken => {
                    if let Screen::Servers(servers) = &mut self.screen {
                        servers.status = ServersStatus::Unavailable;
                    }
                }
            },
            Err(_) => {
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.status = ServersStatus::Unavailable;
                }
            }
        }
    }

    /// Тихий выход: токен стирается (и в файле), «Вход» открывается без сообщений,
    /// адрес остаётся предзаполненным. Уходящие намерения снимаются: пользователь
    /// вышел — покидать нечего; авто-перелогин — тоже, иначе его поздний успех вернул
    /// бы токен на «Вход». `pub(crate)`: тот же выход делает полный выход (`sign_out`)
    /// и принудительный выход после конца встречи (`meeting_left`); 401 вне входа
    /// приходит через `session_expired`.
    pub(crate) fn sign_out_silently(&mut self) {
        #[cfg(windows)]
        self.reset_devices();
        self.settings.session_token.clear();
        self.account = None;
        self.profile = None;
        self.password_window = PasswordWindow::None;
        self.pending = None;
        self.leave_ask = None;
        self.save_settings();
        self.screen = Screen::Login(Login {
            service_url: self.settings.service_url.clone(),
            ..Login::default()
        });
    }

    /// Сессия учётной записи кончилась на 401 вне входа (Р16): во время встречи встрече
    /// уходит выход без вопроса о записи, и после `Left` окно откроет «Вход» без
    /// сообщений; без встречи выход происходит сразу. Диалог профиля закрывается
    /// сразу: он о сессии, которой больше нет, — резервного текста в нём не бывает.
    fn session_expired(&mut self) {
        #[cfg(windows)]
        self.reset_devices();
        self.profile = None;
        if self.in_room() {
            self.forced_sign_out = true;
            self.send_command(SessionCommand::Leave);
            return;
        }
        self.commands = None;
        self.sign_out_silently();
    }

    /// Идёт ли смена пароля: запрос в полёте (`Changing`) или авто-перелогин
    /// (`Relogining`) — любое открытое состояние окна смены пароля (Р15).
    fn password_change_in_flight(&self) -> bool {
        self.password_window != PasswordWindow::None
    }

    /// Чей пришёл 401 вне входа (Р8, OW-24): в окне смены пароля сервис уже отозвал
    /// все сессии учётки, и 401 остальных запросов — от старого токена, а не конец
    /// сессии; вне окна — конец сессии.
    fn dispatch_unauthorized(&self) -> StaleToken {
        if self.password_change_in_flight() {
            StaleToken::OldToken
        } else {
            StaleToken::Expired
        }
    }

    /// Ответ на покидание сервера (Р16): успех — сервер забыт в порядке привычки и в
    /// последнем списке, каким бы ни был открытый экран (пока шло удаление, пользователь
    /// мог вернуться к «Вашим серверам» — оттуда он тоже исчезает); если всё ещё
    /// открыт тот сервер — «Ваши серверы» со строкой загрузки, список перечитается.
    /// Отказ — причина тостом, пользователь остаётся на сервере.
    fn apply_leave(&mut self, server: &str, result: Result<(), ApiError>) {
        // Экран должен быть тем сервером, чьё покидание отвечало: к нему привязаны
        // только закрытие и перечитывание.
        let same = matches!(&self.screen, Screen::Server(state) if state.id == server);
        match result {
            Ok(()) => {
                self.settings.forget_server(server);
                self.save_settings();
                self.known_servers.retain(|known| known.id != server);
                // Показанный список — копия последнего: чистится вместе с ним.
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.list.retain(|shown| shown.id != server);
                }
                if !same {
                    return;
                }
                self.screen = Screen::Servers(Servers::default());
                self.request_server_list();
            }
            Err(error) => {
                if same {
                    self.toasts.push(error.text());
                }
            }
        }
    }

    /// Ответ на открытие сервера (Р10): применяется, только пока окно ещё ждёт на
    /// «Ваших серверах» — успех и отказ одинаково. Поздний ответ (тихий 401-выход,
    /// другой открытый сервер) отбрасывается: лобби нельзя открыть с уже стёртым
    /// токеном сессии, а ответ открытого сервера его не трогает. `server` — чей запрос
    /// был: потеря доступа — потеря доступа к этому серверу.
    fn apply_view(&mut self, server: &str, result: Result<ServerInfo, ApiError>) {
        // Ответ применяется, только пока ждём: экран сменился — запрос доезжает впустую.
        if !matches!(self.screen, Screen::Servers(_)) {
            return;
        }
        match result {
            Ok(info) => self.open_server(info),
            Err(ApiError::Unauthorized) => match self.dispatch_unauthorized() {
                StaleToken::Expired => self.session_expired(),
                // 401 от старого токена в окне смены пароля: сессия жива — как
                // сетевой сбой, «Сервер недоступен» с самоисцелением «Повторить».
                StaleToken::OldToken => {
                    if let Screen::Servers(servers) = &mut self.screen {
                        servers.status = ServersStatus::Unavailable;
                    }
                }
            },
            Err(ApiError::Forbidden) => self.access_lost(server),
            Err(_) => {
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.status = ServersStatus::Unavailable;
                }
            }
        }
    }

    /// Сервис ответил на открытие (Р10): сервер поднимается в порядке привычки и
    /// сохраняется, окно открывает лобби с составом из ответа.
    fn open_server(&mut self, info: ServerInfo) {
        let ServerInfo { server, rooms, members } = info;
        let Some(room) = rooms.first().cloned() else {
            // Сервер без комнат — ответ, который не разобрать: как непрошедший запрос.
            log::warn!("сервис прислал сервер без комнат: {}", server.id);
            if let Screen::Servers(servers) = &mut self.screen {
                servers.status = ServersStatus::Unavailable;
            }
            return;
        };
        // Открытый сервер — первый в порядке привычки (Р10).
        self.settings.touch_server(&server.id);
        self.save_settings();
        self.known_servers.retain(|known| known.id != server.id);
        self.known_servers.insert(0, server.clone());
        let audio = self.lobby_audio();
        // Состав нужен и лобби, и состоянию сервера: с ним лобби строится заново
        // после комнаты (Р11), не дожидаясь нового ответа на открытие. Строку
        // пользователя сайдбар рисует по учётной записи окна (Р14).
        let lobby = Lobby::new(server.name.clone(), room, members.clone(), audio);
        self.screen = Screen::Server(ServerState {
            id: server.id.clone(),
            name: server.name.clone(),
            members,
            view: ServerView::Lobby(lobby),
        });
    }

    /// Ответ опроса «кто в комнате» (8.5, Р12): тот же лобби читает список; потеря
    /// доступа ведёт на «Ваших серверах» с тостом и перечитыванием списка, прочий
    /// отказ не мешает опросу продолжаться. 401 — сессия учётной записи кончилась:
    /// принудительный выход (Р16), даже если ответ опоздал к открытой встрече — кроме
    /// окна смены пароля: там 401 пришёл от старого токена и игнорируется.
    fn apply_room_poll(&mut self, server: &str, result: Result<Vec<RoomMember>, ApiError>) {
        if matches!(result, Err(ApiError::Unauthorized)) {
            // 401 от старого токена в окне смены пароля: опрос сам повторится.
            if let StaleToken::OldToken = self.dispatch_unauthorized() {
                return;
            }
            return self.session_expired();
        }
        // Пока ответ шёл, лобби могло закрыться или смениться: чужой ответ не применяется.
        let same_lobby = matches!(
            &self.screen,
            Screen::Server(state) if state.id == server && matches!(state.view, ServerView::Lobby(_))
        );
        if !same_lobby {
            return;
        }
        match result {
            Ok(rows) => {
                if let Screen::Server(state) = &mut self.screen {
                    let ServerView::Lobby(lobby) = &mut state.view else {
                        return;
                    };
                    lobby.present = rows;
                }
            }
            Err(ApiError::Forbidden) => self.access_lost(server),
            Err(_) => {} // сервис замолчал или ответил нечитаемо: список и ритм не трогаем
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
                #[cfg(windows)]
                self.queue_registration(&state);
                if let Some(view) = self.room_view() {
                    view.recording = state;
                }
            }
            UiEvent::Recorders(names) => {
                #[cfg(windows)]
                self.devices.refresh_policy();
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
            UiEvent::Sharing {
                session,
                state,
                generation,
            } => {
                // Событие прежнего поколения применяться не должно целиком — включая очистку
                // превью: это состояние показа, которого уже нет.
                if session == self.session_seq && generation >= self.sharing_generation {
                    self.sharing_generation = generation;
                    // Показа нет: кадры своего превью больше не нужны.
                    if !matches!(state, Sharing::Active(_) | Sharing::Starting) {
                        self.media.preview.clear();
                    }
                    if let Some(view) = self.room_view() {
                        view.sharing = state;
                    }
                }
            }
            UiEvent::Watching(identity) => {
                if let Some(view) = self.room_view() {
                    // Другой экран: кадр прежнего и его отказ не должны остаться на его месте.
                    view.watching_changed(identity);
                }
            }
            UiEvent::ShareFailed {
                session,
                generation,
                reason,
            } => {
                // Показ не начался: «Что показать» открывается снова с причиной (раздел 8).
                if session == self.session_seq
                    && generation == self.sharing_generation
                    && let Some(view) = self.room_view()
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
            // Обновление (§6): события модуля обновлений поверх любого экрана.
            UiEvent::UpdateFound { version, notes } => {
                // Только из Idle: повторная проверка диалог идущей установки не подменяет.
                if matches!(self.update, UpdateUi::Idle) {
                    self.update = UpdateUi::Offer(UpdateOffer { version, notes });
                }
            }
            UiEvent::UpdateInstalled => {
                // Только из Installing: позднее событие без установки диалог не открывает.
                if matches!(self.update, UpdateUi::Installing(_)) {
                    self.update = UpdateUi::Installed;
                }
            }
            UiEvent::UpdateFailed(reason) => {
                // Причина — тостом, диалог закрывается: состояние снова тихое.
                self.toasts.push(reason);
                self.update = UpdateUi::Idle;
            }
        }
    }

    /// Сессия подключилась: комната сменяет лобби; выбранные в приложении устройства
    /// применяются сразу, не дожидаясь списков (решение 10).
    fn room_connected(&mut self) {
        // Новая сессия — счётчик поколения заново: события новой встречи с малыми
        // номерами применяются.
        self.sharing_generation = 0;
        // Имя комнаты сессия берёт из цели входа, а цель — из лобби; комнате нужен `RoomInfo`
        // лобби — с идентификатором.
        let (server_name, info) = match &self.screen {
            Screen::Server(state) => match &state.view {
                ServerView::Lobby(lobby) => (state.name.clone(), lobby.room.clone()),
                ServerView::Room(_) => return,
            },
            _ => return,
        };
        // Своя плитка — по учётной записи (Р15): имя из токена сервиса догонит её при
        // следующем входе.
        let display_name = self
            .account
            .as_ref()
            .map(|account| account.display_name.clone())
            .unwrap_or_default();
        // Медиа остаются и у приложения: через них окно и сессия делят кадры показа.
        let mut view = Room::new(
            self.media.clone(),
            info,
            server_name,
            display_name,
            self.settings.enhanced_noise_suppression_on,
            // Кнопка входит в последнем известном состоянии, без мигания до первого события.
            self.settings.microphone_on,
        );
        #[cfg(windows)]
        {
            view.shared_recording = self.devices.room_enabled;
            view.recognition_paused = self.devices.registration_only();
            view.policy_unknown = self.devices.workers_supported();
        }
        #[cfg(not(windows))]
        {
            view.shared_recording = false;
        }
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

    /// Войти не удалось (8.6, Р12): потеря доступа (403/404 на токен связи) уводит с
    /// сервера — права больше нет; кончившаяся сессия учётной записи (401, Р16) —
    /// принудительный выход, а не отказ входа; прочий отказ остаётся в лобби под
    /// кнопкой, остановленный на входе тракт строится заново (платформенное аудио
    /// общее, пересборка `LobbyAudio` подсистему не трогает), а опрос начинается по
    /// расписанию с начала — он продолжается, пока открыто лобби (8.5). Отказ прежней
    /// попытки входа отбрасывается: пока он шёл, пользователь мог открыть новое лобби
    /// и войти снова.
    fn join_failed(&mut self, session: u64, error: JoinError) {
        if session != self.session_seq {
            return;
        }
        if matches!(error, JoinError::Forbidden) {
            // Право на связь потеряно: та же потеря доступа, что 403 на любом запросе
            // сервера (Р10). Сервер — тот, чьё лобби затеяло вход; без открытого сервера
            // останавливать опрос нечему, и потеря не к кому применить.
            let server = match &self.screen {
                Screen::Server(state) => state.id.clone(),
                _ => String::new(),
            };
            return self.access_lost(&server);
        }
        if matches!(error, JoinError::Unauthorized) {
            // Токен связи не выдан: сессия учётной записи кончилась (Р16) — тот же
            // принудительный выход, что 401 на любом запросе; встречи ещё нет, выход
            // происходит сразу.
            return self.session_expired();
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
    /// шагом 5). Если пользователь уже вышел («Выйти», «К серверам»), причина конца
    /// встречи — сообщением в лобби под кнопкой (раздел 8: «Запись не закрылась при выходе»).
    /// Конец прежней встречи отбрасывается: пока сессия дообиралась, окно могло открыть
    /// следующую — поздний `Left` иначе обнуил бы её канал команд и выкинул из комнаты.
    /// Принудительный выход (Р16) уводит на «Вход» без сообщений; отложенное намерение
    /// уходящего действия (Р16) исполняется.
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
        if self.forced_sign_out {
            // 401 во время встречи (Р16): токен стёрт, «Вход» без сообщений; запись к
            // этому моменту сессия закрыла — тост о папке приходит существующим путём.
            self.forced_sign_out = false;
            self.sign_out_silently();
            return;
        }
        // Уходящее действие из комнаты (Р16): встреча закрыта — намерение исполняется.
        // Открытый диалог покидания — намерение ещё не подтверждено: конец встречи
        // (обрыв, вытеснение) его не исполняет, диалог живёт в лобби и ждёт ответа.
        if self.leave_ask.is_none()
            && let Some(intent) = self.pending.take()
        {
            match intent {
                PendingLeave::ToServers => self.to_servers(),
                PendingLeave::LeaveServer => {
                    // Состав ещё есть: лобби открывается, пока удаление идёт фоном;
                    // отказ вернёт тост и оставит в лобби, успех — на «Ваших серверах».
                    let server = match &self.screen {
                        Screen::Server(state) => state.id.clone(),
                        _ => String::new(),
                    };
                    self.rebuild_lobby();
                    if !server.is_empty() {
                        self.request_leave(server);
                    }
                }
                PendingLeave::SignOut => self.sign_out(),
            }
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

    /// Лобби того же сервера заново: аудио с тем же выбором устройств, имя из учётной
    /// записи, комната — из комнаты, из которой вышли, состав — из ответа на открытие
    /// сервера (Р11): список постоянный, пока сервер открыт. Кто сейчас в комнате,
    /// набирается первым же опросом (Р12).
    pub(crate) fn rebuild_lobby(&mut self) {
        let (server_name, room, members) = match &self.screen {
            Screen::Server(state) => match &state.view {
                ServerView::Room(view) => (state.name.clone(), view.info.clone(), state.members.clone()),
                ServerView::Lobby(lobby) => (state.name.clone(), lobby.room.clone(), state.members.clone()),
            },
            _ => return,
        };
        let audio = self.lobby_audio();
        let lobby = Lobby::new(server_name, room, members, audio);
        if let Screen::Server(state) = &mut self.screen {
            state.view = ServerView::Lobby(lobby);
        }
    }

    /// Молчаливая проверка `/api/me` (Р8): учётная запись, затем список. Задача —
    /// обёртка над `spawn_blocking`: на тестовом `current_thread`-runtime обёртка не
    /// прокручивается и сеть не трогается (conventions §5).
    pub(crate) fn request_me(&mut self) {
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let tx = self.api_tx.clone();
        self.rt().spawn(async move {
            let result = tokio::task::spawn_blocking(move || api::me(&base, &token))
                .await
                .unwrap_or(Err(ApiError::Unavailable));
            let _ = tx.send(ApiOutcome::Me(result));
        });
    }

    /// Список «Ваших серверов» (Р10).
    pub(crate) fn request_server_list(&mut self) {
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let tx = self.api_tx.clone();
        self.rt().spawn(async move {
            let result = tokio::task::spawn_blocking(move || api::my_servers(&base, &token))
                .await
                .unwrap_or(Err(ApiError::Unavailable));
            let _ = tx.send(ApiOutcome::Servers(result));
        });
    }

    /// Открытие сервера (Р10): `server` — идентификатор из клика, он же ключ ответа.
    pub(crate) fn request_server_view(&mut self, server: String) {
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let tx = self.api_tx.clone();
        self.rt().spawn(async move {
            let id = server.clone();
            let result = tokio::task::spawn_blocking(move || api::server_view(&base, &token, &id))
                .await
                .unwrap_or(Err(ApiError::Unavailable));
            let _ = tx.send(ApiOutcome::View { server, result });
        });
    }

    /// Покидание сервера (Р16): `DELETE /api/my/servers/<id>`, `server` — идентификатор
    /// из намерения, он же ключ ответа. `pub(crate)`: запрос шлёт и ответ в
    /// подтверждении «Покинуть сервер?» (`actions`).
    pub(crate) fn request_leave(&mut self, server: String) {
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let tx = self.api_tx.clone();
        self.rt().spawn(async move {
            let id = server.clone();
            let result = tokio::task::spawn_blocking(move || api::leave_server(&base, &token, &id))
                .await
                .unwrap_or(Err(ApiError::Unavailable));
            let _ = tx.send(ApiOutcome::Leave { server, result });
        });
    }

    /// Вход: и «Войти» на экране входа, и авто-перелогин после смены пароля (Р15).
    /// Попытка (`attempt`) помечает ответ: применяется только своей попытке.
    /// `pub(crate)`: запрос шлёт и обработка «Войти» в `actions`.
    pub(crate) fn request_login(&mut self, base: String, username: String, password: String, attempt: LoginAttempt) {
        let tx = self.api_tx.clone();
        self.rt().spawn(async move {
            // Адрес уходит в запрос копией и возвращается с исходом: токен
            // сохраняется с ним, а не с полем экрана (Р9).
            let request_base = base.clone();
            let result = tokio::task::spawn_blocking(move || api::login(&request_base, &username, &password))
                .await
                .unwrap_or(Err(ApiError::Unavailable));
            let _ = tx.send(ApiOutcome::Login { base, attempt, result });
        });
    }

    /// Смена отображаемого имени (Р15): `PUT /api/me`, в ответ — учётная запись.
    /// `pub(crate)`: запрос шлёт обработка «Сохранить» в `actions`.
    pub(crate) fn request_name_change(&mut self, display_name: String) {
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let tx = self.api_tx.clone();
        self.rt().spawn(async move {
            let result = tokio::task::spawn_blocking(move || api::update_name(&base, &token, &display_name))
                .await
                .unwrap_or(Err(ApiError::Unavailable));
            let _ = tx.send(ApiOutcome::Name(result));
        });
    }

    /// Смена пароля (Р15): сервис отзывает все сессии учётки, включая текущую.
    /// `pub(crate)`: запрос шлёт обработка «Сменить пароль» в `actions`.
    pub(crate) fn request_password_change(&mut self, old: String, new: String) {
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let tx = self.api_tx.clone();
        self.rt().spawn(async move {
            // Пароль для исходящего запроса — своя копия: `new` уходит в исход, чтобы
            // авто-перелогин взял его оттуда (`ApiOutcome::Password` несёт новый пароль).
            let password = new.clone();
            let result = tokio::task::spawn_blocking(move || api::change_password(&base, &token, &old, &password))
                .await
                .unwrap_or(Err(ApiError::Unavailable));
            let _ = tx.send(ApiOutcome::Password { new, result });
        });
    }

    /// Опрос лобби (8.5): первый — сразу при открытии, дальше раз в 5 секунд, пока
    /// лобби открыто. Запрос уходит на канал, ответ разбирает `apply_room_poll`
    /// (Р12): контекст — сессия в настройках и идентификатор сервера из состояния.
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
        let (server_id, room_id) = match &self.screen {
            Screen::Server(state) => match &state.view {
                ServerView::Lobby(lobby) => (state.id.clone(), lobby.room.id.clone()),
                ServerView::Room(_) => return,
            },
            _ => return,
        };
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let tx = self.api_tx.clone();
        self.rt().spawn(async move {
            let id = server_id.clone();
            let result = tokio::task::spawn_blocking(move || api::room_participants(&base, &token, &id, &room_id))
                .await
                .unwrap_or(Err(ApiError::Unavailable));
            let _ = tx.send(ApiOutcome::RoomPoll {
                server: server_id,
                result,
            });
        });
    }

    /// Список мониторов и окон для «Что показать». Список нужен, только пока диалог
    /// его ждёт: после «Отмена» он окно не открывает.
    fn capture_sources(&mut self, result: Result<Vec<CaptureTarget>, String>) {
        if let Some(view) = self.room_view() {
            view.picker.listed(result);
        }
    }
}

/// Расставляет присланный список в порядке привычки (Р10): знакомые серверы — в
/// порядке `habit` (`settings.servers`), незнакомые — в конец. Сортировка устойчивая:
/// у незнакомых один ключ, и между собой они сохраняют порядок сервиса.
fn by_habit(mut list: Vec<ServerBrief>, habit: &[String]) -> Vec<ServerBrief> {
    list.sort_by_key(|server| habit.iter().position(|known| known == &server.id).unwrap_or(usize::MAX));
    list
}
