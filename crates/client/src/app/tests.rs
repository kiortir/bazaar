//! Тесты машины состояний окна: события сессии, ответы сервиса, действия экранов, закрытие.
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use kiotalk_core::settings::Settings;

use super::testkit::{
    SERVER_ID, SERVICE, TOKEN, account, app, app_at_launch, app_in_lobby, brief, lobby_without_pending_requests, me,
    open_server, participants, room_member, serve_once, server_info, shtab, signed_in,
};
use super::*;
use crate::api;
use crate::api::ApiError;
use crate::session::{self, JoinError, Sharing};
use crate::share::capture::{CaptureKind, CaptureTarget};
use crate::ui::screens::leave_ask::LeaveAsk;
use crate::ui::screens::lobby::LobbyAction;
use crate::ui::screens::login::{self, Login, LoginAction, LoginStatus};
use crate::ui::screens::profile::{self, ProfileAction};
use crate::ui::screens::room::RoomAction;
use crate::ui::screens::room::dialogs::ExitQuestion;
use crate::ui::screens::room::pickers::Picker;
use crate::ui::screens::servers::{ServersAction, ServersStatus};
use crate::ui::screens::shell::UserLineAction;
use crate::update::UpdateOffer;

/// Приложение в комнате: вход из лобби доведён до события `Connected`.
fn app_in_room() -> App {
    let mut app = app_in_lobby();
    app.join_room();
    let _ = app.tx.send(UiEvent::Connected {
        room: "Default".to_string(),
    });
    app.pump_events();
    app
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
        view.recording = RecordingState::Active {
            folder: PathBuf::from("C:/Записи/встреча"),
            started_at: Instant::now(),
        };
    }
}

/// Ответ сервиса в окно и кадр помпы — как окно делает каждый кадр.
fn feed_outcome(app: &mut App, outcome: ApiOutcome) {
    let _ = app.api_tx.send(outcome);
    app.pump_events();
}

/// Команды, ушедшие в сессию с последнего осушения подменённого канала.
fn drain(rx: &mut mpsc::UnboundedReceiver<SessionCommand>) -> Vec<SessionCommand> {
    let mut sent = Vec::new();
    while let Ok(command) = rx.try_recv() {
        sent.push(command);
    }
    sent
}

/// Экран «Вход» с заполненными полями: адрес без схемы, логин и пароль.
fn login_filled() -> Login {
    Login {
        service_url: "talk.example.com".into(),
        username: "dima".into(),
        password: "пароль".into(),
        ..Login::default()
    }
}

/// «Вход» с заполненными полями после «Войти»: проверка идёт.
fn app_signing_in() -> App {
    let mut app = app_at_launch();
    app.screen = Screen::Login(login_filled());
    app.handle_login_action(LoginAction::SignIn);
    app
}

/// Ответ успешного входа: адрес запроса — `talk.example.com`, с добавленной схемой;
/// токен-образец и учётная запись Димы.
fn login_ok() -> ApiOutcome {
    ApiOutcome::Login {
        base: "https://talk.example.com".into(),
        attempt: LoginAttempt::Manual,
        result: Ok(api::Login {
            token: TOKEN.into(),
            account: account(),
        }),
    }
}

/// Отказ входа: адрес запроса тот же, что у `login_ok`.
fn login_err(error: ApiError) -> ApiOutcome {
    ApiOutcome::Login {
        base: "https://talk.example.com".into(),
        attempt: LoginAttempt::Manual,
        result: Err(error),
    }
}

/// Тексты кадра с положением и размером: по ним тесты целятся мышью.
type Texts = Vec<(String, egui::Pos2, egui::Vec2)>;

/// Один кадр экрана «Вход» в окне 760×600 с событиями ввода: действия и тексты кадра.
fn login_frame(ctx: &egui::Context, state: &mut Login, events: Vec<egui::Event>) -> (Vec<LoginAction>, Texts) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
        events,
        ..Default::default()
    };
    let mut actions = Vec::new();
    let mut output = ctx.run_ui(input, |ui| actions = login::show(ui, state));
    let shapes = std::mem::take(&mut output.shapes);
    output.drop_without_applying_deltas();
    let texts = shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.pos, text.galley.size())),
            _ => None,
        })
        .collect();
    (actions, texts)
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    }
}

/// Прямоугольник надписи после двух прогревочных кадров (первый раскладывает виджеты).
fn text_rect(ctx: &egui::Context, state: &mut Login, label: &str) -> egui::Rect {
    let _ = login_frame(ctx, state, Vec::new());
    let (_, texts) = login_frame(ctx, state, Vec::new());
    texts.iter().find(|(text, _, _)| text == label).map_or_else(
        || panic!("«{label}» не нарисован"),
        |(_, pos, size)| egui::Rect::from_min_size(*pos, *size),
    )
}

/// Клик по точке над последним кадром: кадры нажатия и отпускания, действия последнего.
fn click_login_at(ctx: &egui::Context, state: &mut Login, pos: egui::Pos2) -> Vec<LoginAction> {
    let _ = login_frame(ctx, state, vec![press(pos, true)]);
    let (actions, _) = login_frame(ctx, state, vec![press(pos, false)]);
    actions
}

/// Печатает текст в поле под подписью: клик внутрь поля, затем событие ввода.
fn type_into_field(ctx: &egui::Context, state: &mut Login, label: &str, text: &str) {
    let rect = text_rect(ctx, state, label);
    // Поле начинается под подписью (её высота и интервал 8) и тянется на всю ширину
    // ряда (616 из 760 минус поля экрана и запас `field`). Клик — у правого края поля:
    // там текст кончается, курсор встаёт в конец, и ввод дописывается, а не вставляется
    // в середину заполненного адреса.
    let inside = egui::pos2(rect.left() + 560.0, rect.bottom() + 8.0 + 16.0);
    let _ = click_login_at(ctx, state, inside);
    let _ = login_frame(ctx, state, vec![egui::Event::Text(text.to_string())]);
}

#[test]
fn launch_without_token_opens_login() {
    let launched = app_at_launch();
    let Screen::Login(state) = &launched.screen else {
        panic!("без токена открывается «Вход»")
    };
    assert_eq!(state.status, LoginStatus::Idle);
    assert_eq!(state.error, None, "первый запуск — без строки ошибки");
    assert!(
        state.service_url.is_empty() && state.username.is_empty() && state.password.is_empty(),
        "все поля пусты"
    );

    // Адрес вводили раньше — он предзаполнен.
    let mut app = app();
    app.settings.service_url = SERVICE.into();
    app.launch();
    let Screen::Login(state) = &app.screen else {
        panic!("без токена открывается «Вход»")
    };
    assert_eq!(state.service_url, SERVICE, "адрес предзаполнен из настроек");
}

#[test]
fn launch_with_token_opens_servers_and_checks_silently() {
    let mut app = app();
    app.settings.session_token = TOKEN.into();
    app.launch();
    let Screen::Servers(servers) = &app.screen else {
        panic!("с токеном открываются «Ваши серверы»")
    };
    assert_eq!(
        servers.status,
        ServersStatus::Loading,
        "список грузится, пока идёт проверка"
    );
    assert_eq!(servers.list, [] as [ServerBrief; 0]);
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "проверка молчалива: ни тостов, ни сообщений"
    );
    assert_eq!(app.settings.session_token, TOKEN, "токен на месте");
    assert!(app.account.is_none(), "учётная запись станет известна из ответа");

    // Проверка прошла: учётная запись известна, список приходит следом — в порядке
    // сервиса, потому что привычка пуста: первый запуск на этой машине (Р10, ревью У6 I1).
    feed_outcome(&mut app, ApiOutcome::Me(Ok(account())));
    assert_eq!(app.account, Some(account()));
    feed_outcome(&mut app, ApiOutcome::Servers(Ok(vec![brief("b", "Кладовка"), shtab()])));
    let Screen::Servers(servers) = &app.screen else {
        panic!("после проверки — «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready);
    assert_eq!(servers.list, [brief("b", "Кладовка"), shtab()]);
    assert_eq!(
        app.settings.servers,
        ["b", SERVER_ID],
        "порядок сервиса записан в привычку"
    );
    assert!(app.toasts.texts(Instant::now()).is_empty(), "успех — молча");
}

/// Порядок «Ваших серверов» — привычка, а не сервиса (Р10, ревью У6 I1): знакомые
/// серверы стоят в порядке привычки независимо от того, как их отдал сервис, новые
/// уходят в конец в порядке сервиса; привычка дополняется и сохраняется.
#[test]
fn habit_order_wins_on_refresh() {
    let ids = |list: &[ServerBrief]| list.iter().map(|server| server.id.clone()).collect::<Vec<_>>();
    let mut app = app();
    app.settings.session_token = TOKEN.into();
    app.settings.service_url = SERVICE.into();
    // Привычка с прошлых запусков: кладовка, потом штаб.
    app.settings.servers = vec!["b".into(), SERVER_ID.into()];
    app.launch();
    feed_outcome(&mut app, ApiOutcome::Me(Ok(account())));
    // Сервис отдал другой порядок и новый сервер.
    feed_outcome(
        &mut app,
        ApiOutcome::Servers(Ok(vec![shtab(), brief("b", "Кладовка"), brief("c", "Переговорка")])),
    );
    let Screen::Servers(servers) = &app.screen else {
        panic!("после проверки — «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready);
    assert_eq!(
        ids(&servers.list),
        ["b", SERVER_ID, "c"],
        "знакомые — в порядке привычки, новый — в конце"
    );
    assert_eq!(
        ids(&app.known_servers),
        ["b", SERVER_ID, "c"],
        "последний список — в порядке привычки"
    );
    assert_eq!(
        app.settings.servers,
        ["b", SERVER_ID, "c"],
        "привычка дополнена новым сервером"
    );
    assert_eq!(
        Settings::load(&app.settings_path).unwrap().servers,
        ["b", SERVER_ID, "c"],
        "и сохранена в config.toml"
    );

    // Перечитывание («Повторить», потеря доступа) привычку не сбивает.
    app.handle_servers_action(ServersAction::Retry);
    feed_outcome(&mut app, ApiOutcome::Me(Ok(account())));
    feed_outcome(
        &mut app,
        ApiOutcome::Servers(Ok(vec![brief("c", "Переговорка"), shtab(), brief("b", "Кладовка")])),
    );
    let Screen::Servers(servers) = &app.screen else {
        panic!("после повтора — «Ваши серверы»")
    };
    assert_eq!(
        ids(&servers.list),
        ["b", SERVER_ID, "c"],
        "перечитанный список — снова в порядке привычки"
    );
}

#[test]
fn silent_me_unauthorized_wipes_token_and_opens_login_without_messages() {
    let mut app = app();
    app.settings.session_token = TOKEN.into();
    app.settings.service_url = SERVICE.into();
    app.launch();
    feed_outcome(&mut app, ApiOutcome::Me(Err(ApiError::Unauthorized)));
    let Screen::Login(state) = &app.screen else {
        panic!("401 открывает «Вход»")
    };
    assert_eq!(state.error, None, "без строки ошибки");
    assert_eq!(state.status, LoginStatus::Idle);
    assert_eq!(state.service_url, SERVICE, "адрес предзаполнен");
    assert!(app.toasts.texts(Instant::now()).is_empty(), "без сообщений");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert!(app.account.is_none());
    // И в файле: следующему запуску нечего проверять.
    let saved = Settings::load(&app.settings_path).unwrap();
    assert!(saved.session_token.is_empty(), "токен стёрт и в config.toml");
    assert_eq!(saved.service_url, SERVICE, "адрес остаётся предзаполненным");
}

/// Сетевой сбой при валидном токене — не 401 (Review Focus 1): токен не стирается,
/// «Ваши серверы» остаются со строкой «Сервер недоступен» и «Повторить».
#[test]
fn silent_me_unavailable_keeps_token_and_offers_retry() {
    let mut app = app();
    app.settings.session_token = TOKEN.into();
    app.settings.service_url = SERVICE.into();
    app.save_settings();
    app.launch();
    feed_outcome(&mut app, ApiOutcome::Me(Err(ApiError::Unavailable)));
    let Screen::Servers(servers) = &app.screen else {
        panic!("сетевой сбой не уводит с «Ваших серверов»")
    };
    assert_eq!(
        servers.status,
        ServersStatus::Unavailable,
        "«Сервер недоступен» с «Повторить»"
    );
    assert_eq!(app.settings.session_token, TOKEN, "токен валиден — его не стирают");
    assert_eq!(
        Settings::load(&app.settings_path).unwrap().session_token,
        TOKEN,
        "и в config.toml токен на месте"
    );
    assert!(app.account.is_none(), "учётная запись так и не получена");

    // «Повторить» — снова проверка и список: строка загрузки, токен тот же.
    app.handle_servers_action(ServersAction::Retry);
    let Screen::Servers(servers) = &app.screen else {
        panic!("повтор остаётся на «Ваших серверах»")
    };
    assert_eq!(servers.status, ServersStatus::Loading);
    assert_eq!(app.settings.session_token, TOKEN);
    feed_outcome(&mut app, ApiOutcome::Me(Ok(account())));
    feed_outcome(&mut app, ApiOutcome::Servers(Ok(vec![shtab()])));
    let Screen::Servers(servers) = &app.screen else {
        panic!("после повтора — «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready, "повтор удался");
    assert_eq!(servers.list, [shtab()]);
    assert_eq!(app.account, Some(account()));
}

#[test]
fn servers_retry_repeats_me_and_list() {
    let mut app = signed_in(&[shtab()]);
    // Список перечитывался (например, после потери доступа) и сервис не ответил.
    feed_outcome(&mut app, ApiOutcome::Servers(Err(ApiError::Unavailable)));
    let Screen::Servers(servers) = &app.screen else {
        panic!("недоступность списка остаётся на «Ваших серверах»")
    };
    assert_eq!(servers.status, ServersStatus::Unavailable);

    // «Повторить» — вся цепочка заново: сначала проверка сессии, затем список.
    app.handle_servers_action(ServersAction::Retry);
    let Screen::Servers(servers) = &app.screen else {
        panic!("повтор остаётся на «Ваших серверах»")
    };
    assert_eq!(servers.status, ServersStatus::Loading, "пока проверка идёт — грузится");
    let anna = Account {
        display_name: "Анна".into(),
        ..account()
    };
    feed_outcome(&mut app, ApiOutcome::Me(Ok(anna.clone())));
    assert_eq!(app.account, Some(anna), "учётная запись обновлена проверкой");
    feed_outcome(&mut app, ApiOutcome::Servers(Ok(vec![brief("c", "Переговорка")])));
    let Screen::Servers(servers) = &app.screen else {
        panic!("после повтора — «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready);
    assert_eq!(servers.list, [brief("c", "Переговорка")], "список перечитан");
    assert_eq!(app.settings.servers, ["c"], "исчезнувший сервер вычищен из порядка");

    // Повтор при недоступном сервисе снова даёт «Сервер недоступен».
    app.handle_servers_action(ServersAction::Retry);
    feed_outcome(&mut app, ApiOutcome::Me(Err(ApiError::Unavailable)));
    let Screen::Servers(servers) = &app.screen else {
        panic!("недоступность остаётся на «Ваших серверах»")
    };
    assert_eq!(servers.status, ServersStatus::Unavailable);
}

#[test]
fn login_success_stores_token_account_and_service_url() {
    let mut app = app_signing_in();
    let Screen::Login(state) = &app.screen else {
        panic!("пока идёт проверка — «Вход»")
    };
    assert_eq!(state.status, LoginStatus::Checking, "«Подключаемся…»");
    assert_eq!(state.error, None);
    assert!(app.settings.session_token.is_empty(), "до ответа токена нет");

    feed_outcome(&mut app, login_ok());
    assert_eq!(app.settings.session_token, TOKEN, "токен сохранён");
    assert_eq!(
        app.settings.service_url, "https://talk.example.com",
        "адрес сохранён нормализованным — без схемы считается https"
    );
    assert_eq!(app.account, Some(account()), "учётная запись — из ответа");
    let Screen::Servers(servers) = &app.screen else {
        panic!("после входа — «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Loading, "список грузится");
    let saved = Settings::load(&app.settings_path).unwrap();
    assert_eq!(
        (saved.session_token.as_str(), saved.service_url.as_str()),
        (TOKEN, "https://talk.example.com"),
        "токен и адрес ушли в config.toml"
    );
    assert!(app.toasts.texts(Instant::now()).is_empty(), "успех — молча");
}

/// Адрес сохраняется тот, куда ушёл запрос (Р9, ревью У6 M2): поля редактируемы,
/// пока идёт «Подключаемся…», — токен сервиса A не сохраняется с адресом B.
#[test]
fn login_saves_the_address_the_request_went_to() {
    let mut app = app_signing_in();
    // Запрос ушёл на talk.example.com; пока идёт проверка, поле адреса поправили.
    let Screen::Login(state) = &mut app.screen else {
        panic!("пока идёт проверка — «Вход»")
    };
    state.service_url = "other.example.com".into();
    feed_outcome(&mut app, login_ok());
    assert_eq!(app.settings.session_token, TOKEN, "токен сохранён");
    assert_eq!(
        app.settings.service_url, "https://talk.example.com",
        "адрес — тот, куда ушёл запрос, а не текущее поле"
    );
    assert_eq!(
        Settings::load(&app.settings_path).unwrap().service_url,
        "https://talk.example.com",
        "и в config.toml"
    );
    assert!(matches!(app.screen, Screen::Servers(_)), "после входа — «Ваши серверы»");
}

/// Пароль уходит как введён (ревью У6 I2): пробелы по краям — часть пароля, а не
/// мусор ввода; обрезаются только логин и адрес. Настоящий запрос — на сервер-петлю.
#[test]
fn login_sends_the_password_exactly_as_typed() {
    let account = r#"{"id":"me-id","username":"dima","display_name":"Дима","is_admin":false}"#;
    let (base, request) = serve_once("200 OK", &format!(r#"{{"token":"{TOKEN}","account":{account}}}"#));
    let mut app = app();
    app.screen = Screen::Login(Login {
        service_url: base.clone(),
        username: "  dima  ".into(),
        password: "  пароль с краями  ".into(),
        ..Login::default()
    });
    app.handle_login_action(LoginAction::SignIn);
    // Задача запроса прогоняется на runtime окна до исхода — как `target_carries_session_context`.
    let outcome = {
        let rt = app.rt.as_ref().unwrap();
        let rx = &mut app.api_rx;
        rt.block_on(async {
            loop {
                match rx.recv().await {
                    Some(outcome @ ApiOutcome::Login { .. }) => break outcome,
                    Some(_) => {}
                    None => panic!("канал исходов закрылся без ответа на вход"),
                }
            }
        })
    };
    let ApiOutcome::Login {
        base: gone,
        attempt: LoginAttempt::Manual,
        result: Ok(login),
    } = outcome
    else {
        panic!("вход на сервер-петлю — исход Ok ручной попытки: {outcome:?}")
    };
    assert_eq!(gone, base, "исход несёт адрес, куда ушёл запрос (ревью У6 M2)");
    assert_eq!(login.token, TOKEN);
    let sent = request.recv().unwrap();
    let (head, body) = sent.split_once("\r\n\r\n").unwrap();
    assert!(head.to_lowercase().starts_with("post /api/login http/1.1"), "{head}");
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "username": "dima", "password": "  пароль с краями  " }),
        "логин — после trim, пароль — как введён"
    );
}

#[test]
fn login_bad_credentials_shows_error_and_keeps_fields() {
    let mut app = app_signing_in();
    feed_outcome(&mut app, login_err(ApiError::BadCredentials));
    let Screen::Login(state) = &app.screen else {
        panic!("после отказа — «Вход»")
    };
    assert_eq!(state.status, LoginStatus::Idle, "проверка закончилась");
    assert_eq!(state.error, Some(login::BAD_CREDENTIALS));
    assert_eq!(
        (
            state.service_url.as_str(),
            state.username.as_str(),
            state.password.as_str()
        ),
        ("talk.example.com", "dima", "пароль"),
        "поля остаются как ввели"
    );
    assert!(app.settings.session_token.is_empty(), "токена нет");
    assert!(app.account.is_none());
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "отказ — в строке состояния, не тостом"
    );
}

#[test]
fn login_unavailable_shows_retry() {
    let mut app = app_signing_in();
    feed_outcome(&mut app, login_err(ApiError::Unavailable));
    let Screen::Login(state) = &app.screen else {
        panic!("после отказа — «Вход»")
    };
    assert_eq!(state.status, LoginStatus::Idle);
    assert_eq!(state.error, Some(login::NO_SERVER), "«Сервер недоступен»");

    // Экран рисует причину с «Повторить», и клик по нему — снова «Войти».
    let ctx = egui::Context::default();
    let mut screen = login_filled();
    screen.error = Some(login::NO_SERVER);
    let (_, texts) = login_frame(&ctx, &mut screen, Vec::new());
    assert!(
        texts.iter().any(|(text, _, _)| text == "Сервер недоступен"),
        "причина нарисована"
    );
    let retry = text_rect(&ctx, &mut screen, "Повторить").center();
    let actions = click_login_at(&ctx, &mut screen, retry);
    assert!(
        actions.contains(&LoginAction::SignIn),
        "«Повторить» — тот же вход с теми же полями"
    );

    // Повтор ушёл в машину: снова проверка, затем успех.
    app.handle_login_action(LoginAction::SignIn);
    let Screen::Login(state) = &app.screen else {
        panic!("повтор — «Вход»")
    };
    assert_eq!(state.status, LoginStatus::Checking, "повтор — снова проверка");
    assert_eq!(state.error, None);
    feed_outcome(&mut app, login_ok());
    assert!(
        matches!(app.screen, Screen::Servers(_)),
        "повтор удался — «Ваши серверы»"
    );
    assert_eq!(app.settings.session_token, TOKEN);

    // Адрес, который не разбирается даже со схемой, — та же строка без запроса.
    let mut app = app_at_launch();
    let Screen::Login(state) = &mut app.screen else {
        panic!("«Вход»")
    };
    state.service_url = "://".into();
    state.username = "dima".into();
    state.password = "пароль".into();
    app.handle_login_action(LoginAction::SignIn);
    let Screen::Login(state) = &app.screen else {
        panic!("«Вход»")
    };
    assert_eq!(state.status, LoginStatus::Idle, "запрос не уходил");
    assert_eq!(state.error, Some(login::NO_SERVER));
    assert!(
        app.settings.service_url.is_empty(),
        "неразобравшийся адрес не запоминается"
    );
}

#[test]
fn editing_any_login_field_clears_the_error() {
    let ctx = egui::Context::default();
    for label in ["Адрес сервиса", "Логин", "Пароль"] {
        let mut state = login_filled();
        state.error = Some(login::BAD_CREDENTIALS);
        type_into_field(&ctx, &mut state, label, "я");
        assert_eq!(state.error, None, "правка поля «{label}» снимает ошибку");
        assert!(
            [&state.service_url, &state.username, &state.password]
                .iter()
                .any(|value| value.ends_with('я')),
            "правка «{label}» дошла до поля"
        );
    }
}

#[test]
fn sign_in_button_disabled_until_all_fields_filled() {
    let ctx = egui::Context::default();
    let filled = |service: &str, username: &str, password: &str| Login {
        service_url: service.into(),
        username: username.into(),
        password: password.into(),
        ..Login::default()
    };
    for (state, enabled) in [
        (filled("", "", ""), false),
        (filled("talk.example.com", "", ""), false),
        (filled("talk.example.com", "dima", ""), false),
        (filled("", "dima", "пароль"), false),
        (filled("talk.example.com", "  ", "пароль"), false),
        (filled("talk.example.com", "dima", "пароль"), true),
    ] {
        let mut state = state;
        let button = text_rect(&ctx, &mut state, "Войти").center();
        let actions = click_login_at(&ctx, &mut state, button);
        assert_eq!(
            actions.contains(&LoginAction::SignIn),
            enabled,
            "поля {:?}: «Войти» {}",
            (&state.service_url, &state.username, &state.password),
            if enabled {
                "нажимается"
            } else {
                "неактивна"
            }
        );
    }
    // Пока идёт проверка — тоже неактивна.
    let mut state = login_filled();
    state.status = LoginStatus::Checking;
    let button = text_rect(&ctx, &mut state, "Войти").center();
    assert!(!click_login_at(&ctx, &mut state, button).contains(&LoginAction::SignIn));
}

#[test]
fn opening_server_touches_order_and_saves() {
    let list = vec![shtab(), brief("b", "Кладовка"), brief("c", "Переговорка")];
    let mut app = signed_in(&list);
    assert_eq!(
        app.settings.servers,
        [SERVER_ID, "b", "c"],
        "привычка пуста — порядок сервиса записан в привычку"
    );

    open_server(&mut app, &list[2]);
    let Screen::Server(state) = &app.screen else {
        panic!("сервер открыт")
    };
    assert_eq!(state.name, "Переговорка", "имя — из ответа сервиса");
    assert!(matches!(state.view, ServerView::Lobby(_)), "открытие — лобби");
    assert_eq!(app.settings.servers, ["c", SERVER_ID, "b"], "открытый сервер — первый");
    assert_eq!(
        Settings::load(&app.settings_path).unwrap().servers,
        ["c", SERVER_ID, "b"],
        "порядок сохранён в config.toml"
    );
    assert_eq!(
        app.known_servers,
        [list[2].clone(), list[0].clone(), list[1].clone()],
        "список в порядке привычки — последний открытый сверху"
    );
}

#[test]
fn opening_removed_server_toasts_and_reloads_list() {
    let list = vec![shtab(), brief("b", "Кладовка")];
    let mut app = signed_in(&list);
    app.handle_servers_action(ServersAction::Enter(list[0].clone()));
    feed_outcome(
        &mut app,
        ApiOutcome::View {
            server: SERVER_ID.into(),
            result: Err(ApiError::Forbidden),
        },
    );
    assert!(
        app.toasts
            .texts(Instant::now())
            .contains(&"Доступа к этому серверу нет"),
        "причина — тостом"
    );
    let Screen::Servers(servers) = &app.screen else {
        panic!("остаёмся на «Ваших серверах»")
    };
    assert_eq!(servers.status, ServersStatus::Loading, "список перечитывается");
    assert_eq!(app.settings.servers, [SERVER_ID, "b"], "порядок не тронут");

    // Сервис больше не знает сервер: перечитанный список без него, порядок вычищен.
    feed_outcome(&mut app, ApiOutcome::Servers(Ok(vec![list[1].clone()])));
    let Screen::Servers(servers) = &app.screen else {
        panic!("«Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready);
    assert_eq!(servers.list, [list[1].clone()]);
    assert_eq!(app.settings.servers, ["b"], "исчезнувший сервер вычищен из порядка");
}

#[test]
fn lobby_poll_stops_when_leaving_the_server() {
    let mut app = app_in_lobby();
    let now = Instant::now();
    let Screen::Server(state) = &mut app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &mut state.view else {
        panic!("ожидается лобби")
    };
    assert!(lobby.poll.due(now), "первый опрос сразу");
    // (запрос уходит из `logic`; здесь — сам факт остановки при выходе)
    app.to_servers();
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready, "список показан сразу, без сети");
    assert_eq!(servers.list, [shtab()], "последний список с сервиса");
    // Сессия не запущена: опрос был единственной активностью.
    assert!(app.commands.is_none());
}

#[test]
fn lobby_poll_answer_updates_the_present_or_leaves_the_server() {
    let mut app = app_in_lobby();
    let rows = vec![room_member("a", "Анна", true)];
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Ok(rows.clone()),
        },
    );
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert_eq!(lobby.present, rows, "кто в комнате — из опроса");
    assert_eq!(lobby.members.len(), 2, "состав — из ответа на открытие");

    // Ответ про другой сервер не применяется.
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: "другой".into(),
            result: Ok(Vec::new()),
        },
    );
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert_eq!(lobby.present, rows);

    // Права на сервер потеряны: «Ваши серверы» с тостом, список перечитывается.
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Err(ApiError::Forbidden),
        },
    );
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Loading);
    assert!(
        app.toasts
            .texts(Instant::now())
            .contains(&"Доступа к этому серверу нет"),
        "причина — тостом"
    );

    // Прочий отказ опроса не мешает: остаёмся в лобби, ритм не тронут.
    let mut app = app_in_lobby();
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Err(ApiError::Unavailable),
        },
    );
    let Screen::Server(state) = &app.screen else {
        panic!("сервис замолчал — лобби остаётся")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert!(!lobby.poll.stopped(), "опрос продолжается");
}

/// Потеря доступа по опросу (Р10, общий обработчик): тост, «Ваши серверы» со строкой
/// загрузки, перечитанный список встаёт на экран; поздний опрос того же сервера после
/// потери доступа больше ничего не делает — сервер уже закрыт.
#[test]
fn access_lost_returns_to_servers_with_toast_and_reloads() {
    let mut app = app_in_lobby();
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Err(ApiError::Forbidden),
        },
    );
    assert!(
        app.toasts
            .texts(Instant::now())
            .contains(&"Доступа к этому серверу нет"),
        "причина — тостом"
    );
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Loading, "список перечитывается");

    // Перечитанный список встаёт на экран.
    feed_outcome(&mut app, ApiOutcome::Servers(Ok(vec![shtab()])));
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready);
    assert_eq!(servers.list, [shtab()]);

    // Поздний опрос закрытого сервера не применяется: ни экрана, ни второго тоста.
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Err(ApiError::Forbidden),
        },
    );
    assert!(matches!(app.screen, Screen::Servers(_)), "сервер закрыт");
    assert_eq!(
        app.toasts
            .texts(Instant::now())
            .iter()
            .filter(|text| **text == "Доступа к этому серверу нет")
            .count(),
        1,
        "тост о потере доступа — один"
    );
}

/// Право на связь потеряно (Р12, 403/404 на токен связи): отказ входа — та же потеря
/// доступа, что 403 на любом запросе сервера: тост, «Ваши серверы» со строкой
/// загрузки, сессия закрыта.
#[test]
fn join_failure_routes_forbidden_to_access_lost() {
    let mut app = app_in_lobby();
    app.join_room();
    let _ = app.tx.send(UiEvent::JoinFailed {
        error: JoinError::Forbidden,
        session: 1,
    });
    app.pump_events();
    let Screen::Servers(servers) = &app.screen else {
        panic!("потеря права ведёт на «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Loading, "список перечитывается");
    assert!(
        app.toasts
            .texts(Instant::now())
            .contains(&"Доступа к этому серверу нет"),
        "причина — тостом"
    );
    assert!(app.commands.is_none(), "сессия закрыта");
}

/// Цель входа доходит до сессии (Р12): запрос токена связи уходит по маршруту
/// открытого сервера и комнаты с токеном сессии учётной записи. Локальный сервис
/// отвечает 403 — вход кончается потерей доступа, `LiveKit` не трогается.
#[test]
fn target_carries_session_context() {
    let (base, request) = serve_once("403 Forbidden", r#"{"error":"forbidden"}"#);
    let mut app = lobby_without_pending_requests();
    app.settings.service_url = base;
    app.join_room();
    // Задача сессии прогоняется на runtime окна до исхода: токен связи спрашивается и
    // падает с 403 — дальше подключение к `LiveKit` не начинается. Событие вычитывается
    // из канала и возвращается в него: машину состояния прогоняет `pump_events`, как вживую.
    let failed = {
        let rt = app.rt.as_ref().unwrap();
        let rx = &mut app.rx;
        rt.block_on(async {
            loop {
                match rx.recv().await {
                    Some(event @ UiEvent::JoinFailed { .. }) => break event,
                    // Чужие события до исхода входа не приходят; на всякий случай ждём дальше.
                    Some(_) => {}
                    None => panic!("канал окна закрылся без исхода входа"),
                }
            }
        })
    };
    let UiEvent::JoinFailed { ref error, session } = failed else {
        panic!("исход входа — отказ")
    };
    assert_eq!(session, 1, "исход первой попытки");
    assert_eq!(error, &JoinError::Forbidden, "403 сервиса — потеря доступа");
    let _ = app.tx.send(failed);
    // Контекст цели в ушедшем запросе: маршрут сервера и комнаты, Bearer сессии, тела нет —
    // личность и имя участника ставит сервис.
    let request = request.recv().unwrap();
    let (head, body) = request.split_once("\r\n\r\n").unwrap();
    let head = head.to_lowercase();
    assert!(
        head.starts_with(&format!(
            "post /api/servers/{}/rooms/default/token http/1.1",
            SERVER_ID.to_lowercase()
        )),
        "{head}"
    );
    assert!(head.contains(&format!("authorization: bearer {TOKEN}")), "{head}");
    assert!(body.is_empty(), "тела нет: имя и identity ставит сервис");

    // Отказ применён машиной: потеря доступа — тост и «Ваши серверы» со строкой загрузки.
    app.pump_events();
    let Screen::Servers(servers) = &app.screen else {
        panic!("потеря права ведёт на «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Loading, "список перечитывается");
    assert!(
        app.toasts
            .texts(Instant::now())
            .contains(&"Доступа к этому серверу нет"),
        "причина — тостом"
    );
    assert!(app.commands.is_none(), "сессия закрыта");
}

/// После неудачного входа лобби снова с аудио и опросом: брошенный на входе тракт
/// построен заново, потому что в настройках микрофон не выключали, а остановленный
/// на входе опрос начался по расписанию с начала (8.5).
#[test]
fn failed_join_rebuilds_the_lobby_audio_and_poll() {
    let mut app = app_in_lobby();
    app.join_room();
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert!(lobby.poll.stopped(), "на входе опрос остановлен");
    let _ = app.tx.send(UiEvent::JoinFailed {
        error: JoinError::Unavailable,
        session: 1,
    });
    app.pump_events();
    let Screen::Server(state) = &mut app.screen else {
        panic!("остаёмся на сервере")
    };
    let ServerView::Lobby(lobby) = &mut state.view else {
        panic!("ожидается лобби")
    };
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
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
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
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Lobby(_),
                ..
            })
        ),
        "лобби открылось, не дожидаясь сети"
    );
    assert!(
        app.commands.is_some(),
        "сессия жива: команда Leave ушла, комната закроется сама"
    );
    // Поздний конец встречи лобби не тревожит.
    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    assert!(matches!(
        app.screen,
        Screen::Server(ServerState {
            view: ServerView::Lobby(_),
            ..
        })
    ));
    assert!(app.commands.is_none(), "встреча закончилась");
}

#[test]
fn late_left_of_a_previous_session_is_dropped() {
    // Пользователь вышел и тут же вошёл снова: пока прежняя сессия дообиралась, окно
    // открыло новую. Поздний `Left` прежней не обнуляет канал команд новой и не
    // выкидывает из комнаты (иначе повторный вход сразу «выпадал» бы в лобби).
    let mut app = app_in_room();
    app.session_seq = 2;
    let _ = app.tx.send(UiEvent::Left {
        notice: "Связь с комнатой потеряна".to_string(),
        session: 1,
    });
    app.pump_events();
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "поздний конец прежней встречи не выкидывает из новой"
    );
    assert!(app.commands.is_some(), "канал команд новой встречи жив");
}

#[test]
fn a_stale_sharing_event_from_the_previous_share_is_dropped() {
    let mut app = app_in_room();
    let generation = app.media.preview.generation();
    app.media.preview.replace(
        generation,
        (8, 8),
        egui::ColorImage::filled([8, 8], egui::Color32::WHITE),
    );
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Starting,
        generation: 2,
    });
    app.pump_events();
    // Поздний Idle показа прежнего поколения: окно остаётся в «запускается»,
    // событие отбрасывается целиком — превью не чистится.
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Idle,
        generation: 1,
    });
    app.pump_events();
    assert_eq!(app.room_view().expect("встреча открыта").sharing, Sharing::Starting);
    assert!(
        !app.media.preview.is_empty(),
        "превью при отброшенном событии не чистится"
    );
}

#[test]
fn a_sharing_event_of_the_current_generation_applies() {
    let mut app = app_in_room();
    let generation = app.media.preview.generation();
    app.media.preview.replace(
        generation,
        (8, 8),
        egui::ColorImage::filled([8, 8], egui::Color32::WHITE),
    );
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Starting,
        generation: 1,
    });
    app.pump_events();
    assert_eq!(app.room_view().expect("встреча открыта").sharing, Sharing::Starting);
    // Завершение текущего поколения: состояние возвращается к покою, превью чистится.
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Idle,
        generation: 1,
    });
    app.pump_events();
    assert_eq!(app.room_view().expect("встреча открыта").sharing, Sharing::Idle);
    assert!(app.media.preview.is_empty(), "Idle текущего поколения чистит превью");
}

#[test]
fn a_new_meeting_resets_the_sharing_generation() {
    let mut app = app_in_room();
    let previous = app.session_seq;
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Active("Монитор 1".to_string()),
        generation: 5,
    });
    app.pump_events();
    // Выход в лобби и новая встреча: счётчик приложения сброшен — события новой
    // сессии с малыми поколениями применяются.
    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: app.session_seq,
    });
    app.pump_events();
    app.join_room();
    let _ = app.tx.send(UiEvent::Connected {
        room: "Default".to_string(),
    });
    app.pump_events();
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Starting,
        generation: 0,
    });
    app.pump_events();
    assert_eq!(app.room_view().expect("встреча открыта").sharing, Sharing::Starting);
    // Снятие старой публикации завершается уже после старта в новой комнате.
    let active = Sharing::Active("Окно".into());
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: active.clone(),
        generation: 1,
    });
    app.media.preview.replace(
        app.media.preview.generation(),
        (8, 8),
        egui::ColorImage::filled([8, 8], egui::Color32::WHITE),
    );
    let _ = app.tx.send(UiEvent::Sharing {
        session: previous,
        state: Sharing::Idle,
        generation: 5,
    });
    app.pump_events();
    assert_eq!(app.sharing_generation, 1);
    assert_eq!(app.room_view().expect("встреча открыта").sharing, active);
    assert!(!app.media.preview.is_empty());
}

#[test]
fn late_join_failure_of_a_previous_attempt_is_dropped() {
    // Отказ прежней попытки входа не ставит ошибку в лобби новой попытки.
    let mut app = app_in_lobby();
    app.session_seq = 3;
    let _ = app.tx.send(UiEvent::JoinFailed {
        error: JoinError::Unavailable,
        session: 2,
    });
    app.pump_events();
    let Screen::Server(state) = &app.screen else {
        panic!("лобби открыто")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("лобби, не экран входа")
    };
    assert!(lobby.join_error.is_none(), "поздний отказ прежней попытки не показан");
    assert!(!lobby.joining, "новая попытка не числится идущей");
}

#[test]
fn leaving_with_a_recording_asks_first() {
    let mut app = app_in_room();
    start_recording(&mut app);
    app.handle_room_action(RoomAction::Leave);
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "запись идёт: комната остаётся, пока пользователь не ответит"
    );
    assert_eq!(app.question, Some(ExitQuestion::LeaveRoom));
    app.answer_exit(false);
    assert_eq!(app.question, None, "«Отмена» закрывает вопрос");
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "после «Отмена» пользователь в комнате"
    );
    app.handle_room_action(RoomAction::Leave);
    app.answer_exit(true);
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Lobby(_),
                ..
            })
        ),
        "после «Выйти» — лобби"
    );
    assert_eq!(app.question, None);
}

#[test]
fn leaving_to_servers_with_a_recording_asks_the_same_question() {
    let mut app = app_in_room();
    start_recording(&mut app);
    app.handle_room_action(RoomAction::ToServers);
    assert_eq!(app.question, Some(ExitQuestion::ToServers));
    assert!(matches!(app.screen, Screen::Server(_)), "до ответа всё на месте");
    app.answer_exit(true);
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "подтверждение закрывает встречу — переход по-прежнему впереди (Р16)"
    );
    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    assert!(
        matches!(app.screen, Screen::Servers(_)),
        "«Выйти» завершает исходное действие — «К серверам» (решение 11)"
    );
    assert_eq!(
        app.settings.servers,
        [SERVER_ID],
        "сервер остаётся в списке — состав сохраняется"
    );
    let Screen::Servers(servers) = &app.screen else {
        panic!("«Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready, "список показан сразу");
    assert_eq!(servers.list, [shtab()]);
}

#[test]
fn closing_the_window_with_a_recording_asks_and_then_waits_for_the_room() {
    let mut app = app_in_room();
    start_recording(&mut app);
    assert!(app.close_requested(), "закрытие отменяется");
    assert_eq!(
        app.question,
        Some(ExitQuestion::CloseWindow),
        "закрытие заменено вопросом (решение 21)"
    );
    assert!(app.exit_by.is_none(), "окно пока не закрывается");
    app.answer_exit(true);
    assert!(
        app.exit_by.is_some(),
        "после подтверждения окно ждёт комнату — запись закрывается"
    );
    assert!(
        app.close_requested(),
        "повторное закрытие тоже отменяется, пока комната не отпустит"
    );
    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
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
    let shown = app
        .toasts
        .texts(Instant::now())
        .iter()
        .filter(|text| **text == "Вера начал(а) запись")
        .count();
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
    let _ = app
        .tx
        .send(UiEvent::ConnectionChanged(session::CONNECTION_CONNECTED.to_string()));
    let _ = app.tx.send(UiEvent::Participants(participants(true)));
    app.pump_events();
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "переподключение не даёт тостов о конце показа"
    );
}

#[test]
fn notices_become_toasts_and_a_folder_toast_knows_where_to_go() {
    let mut app = app_in_room();
    let _ = app.tx.send(UiEvent::NoticeFolder {
        text: "Запись остановлена. Файлы: C:/Записи/встреча".to_string(),
        folder: PathBuf::from("C:/Записи/встреча"),
    });
    let _ = app
        .tx
        .send(UiEvent::Notice("Не удалось начать запись: мало места".to_string()));
    app.pump_events();
    let now = Instant::now();
    assert_eq!(
        app.toasts.texts(now),
        [
            "Запись остановлена. Файлы: C:/Записи/встреча",
            "Не удалось начать запись: мало места"
        ]
    );
    assert_eq!(
        app.toasts.folders(now),
        [(
            "Запись остановлена. Файлы: C:/Записи/встреча".to_string(),
            PathBuf::from("C:/Записи/встреча")
        )]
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
    assert!(
        app.toasts
            .texts(Instant::now())
            .contains(&"Запись остановлена. Файлы: C:/Записи/встреча")
    );
}

#[test]
fn share_failure_reopens_the_picker_with_the_reason() {
    let mut app = app_in_room();
    let monitor = CaptureTarget {
        kind: CaptureKind::Screen,
        id: 1,
        label: "Монитор 1".to_string(),
    };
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
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Idle,
        generation: 2,
    });
    for (session, generation) in [(app.session_seq - 1, 2), (app.session_seq, 1)] {
        let _ = app.tx.send(UiEvent::ShareFailed {
            session,
            generation,
            reason: "ошибка прошлого показа".into(),
        });
        app.pump_events();
        assert!(app.room_view().unwrap().picker.is_closed());
    }
    let _ = app.tx.send(UiEvent::ShareFailed {
        session: app.session_seq,
        generation: 2,
        reason: "захватчик не смог начать захват".to_string(),
    });
    app.pump_events();
    let view = app.room_view().unwrap();
    assert_eq!(view.sharing, Sharing::Idle);
    assert!(
        matches!(&view.picker.state, Picker::Listed { error: Some(reason), chosen: Some(chosen), .. } if reason == "захватчик не смог начать захват" && *chosen == monitor),
        "диалог открыт снова с причиной и прежним выбором"
    );
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "тоста нет: причина — в диалоге"
    );
}

#[test]
fn screen_failure_is_cleared_by_a_frame_or_a_new_choice() {
    let mut app = app_in_room_with(true);
    let _ = app.tx.send(UiEvent::Watching(Some("a".into())));
    let _ = app.tx.send(UiEvent::ScreenFailed {
        name: "Анна".to_string(),
        reason: "тик".to_string(),
    });
    app.pump_events();
    let view = app.room_view().unwrap();
    assert_eq!(
        view.screen_error,
        Some(("Анна".to_string(), "тик".to_string())),
        "отказ — в основную область"
    );
    assert_eq!(view.watched_name.as_deref(), Some("Анна"), "имя помнится для шапки");
    let generation = app.media.frames.generation();
    app.media.frames.replace(
        generation,
        (8, 8),
        egui::ColorImage::filled([8, 8], egui::Color32::WHITE),
    );
    let ctx = app.ctx.clone();
    app.room_view().expect("встреча открыта").refresh_textures(&ctx);
    assert_eq!(app.room_view().unwrap().screen_error, None, "кадр пришёл — отказ снят");
}

#[test]
fn recording_failure_on_exit_lands_in_the_lobby_under_the_button() {
    let mut app = app_in_room();
    app.handle_room_action(RoomAction::Leave);
    let _ = app.tx.send(UiEvent::Left {
        notice: "Запись остановлена с ошибкой: тик".to_string(),
        session: 1,
    });
    app.pump_events();
    let Screen::Server(state) = &app.screen else {
        panic!("сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("лобби")
    };
    assert_eq!(
        lobby.exit_notice.as_deref(),
        Some("Запись остановлена с ошибкой: тик"),
        "сообщение в лобби под кнопкой (раздел 8)"
    );
    assert!(
        !app.toasts
            .texts(Instant::now())
            .iter()
            .any(|text| text.contains("ошибкой")),
        "тоста нет: сообщение стоит в лобби"
    );
    // Новый вход снимает сообщение.
    app.handle_lobby_action(LobbyAction::Join);
    let Screen::Server(state) = &app.screen else {
        panic!("сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("лобби")
    };
    assert_eq!(lobby.exit_notice, None);
}

#[test]
fn lost_connection_opens_the_lobby_with_a_toast() {
    let mut app = app_in_room();
    let _ = app.tx.send(UiEvent::Left {
        notice: "Связь с комнатой потеряна".to_string(),
        session: 1,
    });
    app.pump_events();
    assert!(matches!(
        app.screen,
        Screen::Server(ServerState {
            view: ServerView::Lobby(_),
            ..
        })
    ));
    assert!(
        app.toasts.texts(Instant::now()).contains(&"Связь с комнатой потеряна"),
        "причина — тостом"
    );
}

#[test]
fn question_does_not_outlive_the_room() {
    let mut app = app_in_room();
    start_recording(&mut app);
    app.handle_room_action(RoomAction::Leave);
    assert!(app.question.is_some());
    // Обрыв связи снял вопрос вместе с комнатой.
    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    assert_eq!(app.question, None);
    assert!(app.commands.is_none());
}

#[test]
fn late_room_events_after_leaving_change_nothing() {
    let mut app = app_in_room();
    app.handle_room_action(RoomAction::Leave);
    let _ = app.tx.send(UiEvent::MicLevel(0.7));
    let _ = app.tx.send(UiEvent::ScreenFailed {
        name: "Анна".to_string(),
        reason: "тик".to_string(),
    });
    let _ = app.tx.send(UiEvent::Recorders(vec!["Вера".to_string()]));
    app.pump_events();
    assert!(app.room_view().is_none(), "комнаты нет");
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "о записи чужого в лобби не говорят"
    );
}

#[test]
fn микрофонное_событие_обновляет_кнопку() {
    let mut app = app_in_room();
    let _ = app.tx.send(UiEvent::Microphone {
        on: true,
        pending: true,
    });
    app.pump_events();
    let view = app.room_view().expect("ожидается комната");
    assert!(view.mic_on, "кнопка включена");
    assert!(view.mic_pending, "приказ в работе — «в процессе»");
    let _ = app.tx.send(UiEvent::Microphone {
        on: false,
        pending: false,
    });
    app.pump_events();
    let view = app.room_view().expect("ожидается комната");
    assert!(!view.mic_on, "сессия вернула кнопку на факт");
    assert!(!view.mic_pending, "«в процессе» снят");
}

// --- профиль: строка пользователя, поповер, диалог (задача 7 плана У6, Р14–Р18) ---

/// Открывает профиль действием поповера строки пользователя.
fn open_profile(app: &mut App) {
    app.handle_user_line_action(UserLineAction::Profile);
    assert!(app.profile.is_some(), "диалог профиля открыт");
}

/// Имя в диалоге изменено: черновик готов к «Сохранить».
fn rename_draft(app: &mut App, name: &str) {
    let profile = app.profile.as_mut().expect("диалог профиля открыт");
    profile.name = name.to_string();
    profile.name_dirty = true;
}

/// Пароли в диалоге заполнены.
fn password_draft(app: &mut App, old: &str, new: &str) {
    let profile = app.profile.as_mut().expect("диалог профиля открыт");
    profile.old_password = old.to_string();
    profile.new_password = new.to_string();
}

/// Ответ успешного входа с данным токеном — авто-перелогин после смены пароля.
/// Адрес запроса — тот, что хранится в настройках окна.
fn relogin_ok(token: &str) -> ApiOutcome {
    ApiOutcome::Login {
        base: SERVICE.into(),
        attempt: LoginAttempt::Relogin,
        result: Ok(api::Login {
            token: token.into(),
            account: account(),
        }),
    }
}

/// Отказ авто-перелогина: сессий больше нет — токен отозван сменой пароля.
/// Адрес запроса — тот, что хранится в настройках окна.
fn relogin_err(error: ApiError) -> ApiOutcome {
    ApiOutcome::Login {
        base: SERVICE.into(),
        attempt: LoginAttempt::Relogin,
        result: Err(error),
    }
}

/// Успех смены имени (Р15): учётная запись на окне обновляется сразу — строка
/// пользователя и сайдбар рисуют из неё, своя плитка в комнате получает новое имя;
/// диалог закрывается, тоста нет (подтверждение — сам факт).
#[test]
fn profile_save_updates_account_immediately() {
    let mut app = app_in_room();
    open_profile(&mut app);
    rename_draft(&mut app, "Дима Петров");
    app.handle_profile_action(ProfileAction::SaveName);
    assert!(
        app.profile.as_ref().is_some_and(|profile| profile.busy),
        "запрос в полёте — диалог держит busy"
    );
    let mut renamed = account();
    renamed.display_name = "Дима Петров".into();
    feed_outcome(&mut app, ApiOutcome::Name(Ok(renamed)));
    assert_eq!(
        app.account.as_ref().map(|account| account.display_name.as_str()),
        Some("Дима Петров"),
        "учётная запись обновилась сразу"
    );
    assert_eq!(
        app.room_view().map(|view| view.display_name.as_str()),
        Some("Дима Петров"),
        "своя плитка в комнате показывает новое имя не дожидаясь следующего входа"
    );
    assert!(app.profile.is_none(), "диалог закрылся");
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "тоста нет: подтверждение — сам факт обновления UI (Р15)"
    );
}

/// Отказ смены имени (Р17): 400 — клиентская формулировка «Не удалось сохранить имя».
#[test]
fn profile_save_rejected_maps_to_client_wording() {
    let mut app = app_in_lobby();
    open_profile(&mut app);
    rename_draft(&mut app, "Дима Петров");
    app.handle_profile_action(ProfileAction::SaveName);
    feed_outcome(&mut app, ApiOutcome::Name(Err(ApiError::Rejected)));
    let profile = app.profile.as_ref().expect("диалог остаётся открытым");
    assert_eq!(
        profile.name_error,
        Some(profile::NAME_NOT_SAVED),
        "400 смены имени — «Не удалось сохранить имя»"
    );
    assert!(!profile.busy, "ответ пришёл — кнопки вернулись");
}

/// Отказ смены пароля (Р17): 400 — «Старый пароль неверен» под секцией.
#[test]
fn password_400_shows_wrong_old_password() {
    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Err(ApiError::Rejected),
        },
    );
    let profile = app.profile.as_ref().expect("диалог остаётся открытым");
    assert_eq!(
        profile.password_error,
        Some(profile::WRONG_OLD_PASSWORD),
        "400 смены пароля после локальной проверки — неверный старый (Р17)"
    );
    assert!(!profile.busy, "ответ пришёл — кнопки вернулись");
}

/// Успех смены пароля (Р15): авто-перелогин, новый токен — в конфиг, тост
/// «Пароль изменён», диалог закрывается.
#[test]
fn password_success_relogins_and_keeps_token() {
    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    // Смена прошла: сервис отозвал все сессии учётки — окно перелогинивается само.
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Ok(()),
        },
    );
    assert_eq!(app.password_window, PasswordWindow::Relogining, "авто-перелогин пошёл");
    feed_outcome(&mut app, relogin_ok("новый-токен"));
    assert_eq!(
        app.settings.session_token, "новый-токен",
        "новый токен сохранён в конфиг"
    );
    assert!(app.profile.is_none(), "диалог закрылся");
    assert!(
        app.toasts.texts(Instant::now()).contains(&profile::PASSWORD_CHANGED),
        "тост «Пароль изменён»"
    );
    assert!(
        matches!(app.screen, Screen::Server(_)),
        "пользователь остаётся там, где был: перелогин экраны не меняет"
    );
}

/// Авто-перелогин не удался (Р15): токен стёрт, «Вход» — как Р8.
#[test]
fn password_relogin_failure_opens_login() {
    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Ok(()),
        },
    );
    feed_outcome(&mut app, relogin_err(ApiError::BadCredentials));
    assert!(
        matches!(app.screen, Screen::Login(_)),
        "неудавшийся авто-перелогин — экран «Вход»"
    );
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert!(app.account.is_none(), "учётной записи больше нет");
    assert!(app.profile.is_none(), "диалог не переживает выход");
}

/// 401 в профиле (Р8, ревью У6 I3): смена имени или пароля на отозванной сессии —
/// конец сессии, а не отказ в диалоге: диалог закрыт без резервного текста, «Вход»,
/// токен стёрт, без сообщений; перелогин не заводится.
#[test]
fn name_401_and_password_401_expire_session_quietly() {
    let mut app = app_in_lobby();
    open_profile(&mut app);
    rename_draft(&mut app, "Дима Петров");
    app.handle_profile_action(ProfileAction::SaveName);
    feed_outcome(&mut app, ApiOutcome::Name(Err(ApiError::Unauthorized)));
    assert!(matches!(app.screen, Screen::Login(_)), "401 имени — «Вход»");
    assert!(app.profile.is_none(), "диалог закрыт — резервного текста в нём нет");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert!(app.account.is_none(), "учётной записи больше нет");
    assert!(app.toasts.texts(Instant::now()).is_empty(), "тихо: без тостов");
    assert_eq!(
        Settings::load(&app.settings_path).unwrap().session_token,
        "",
        "токен стёрт и в config.toml"
    );

    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Err(ApiError::Unauthorized),
        },
    );
    assert!(matches!(app.screen, Screen::Login(_)), "401 пароля — «Вход»");
    assert!(app.profile.is_none(), "диалог закрыт — резервного текста в нём нет");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert_eq!(
        app.password_window,
        PasswordWindow::None,
        "перелогин не заводится: сессия кончилась"
    );
    assert!(app.toasts.texts(Instant::now()).is_empty(), "тихо: без тостов");
}

/// 401 в профиле во время встречи (Р16, ревью У6 I3): тот же принудительный выход, что
/// 401 опроса, — встрече уходит выход без вопроса о записи, диалог закрывается сразу,
/// на `Left` — «Вход» без сообщений.
#[test]
fn name_401_in_room_closes_the_meeting_first() {
    let mut app = app_in_room();
    let (commands, mut rx) = mpsc::unbounded_channel();
    app.commands = Some(commands);
    start_recording(&mut app);
    open_profile(&mut app);
    rename_draft(&mut app, "Дима Петров");
    app.handle_profile_action(ProfileAction::SaveName);
    feed_outcome(&mut app, ApiOutcome::Name(Err(ApiError::Unauthorized)));
    assert!(app.forced_sign_out, "принудительный выход");
    assert_eq!(
        drain(&mut rx),
        vec![SessionCommand::Leave],
        "встреча закрывается без вопроса о записи"
    );
    assert_eq!(app.question, None, "никаких вопросов — сессии больше нет");
    assert!(app.profile.is_none(), "диалог закрыт сразу, без резервного текста");
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "до конца встречи комната открыта"
    );
    assert_eq!(app.settings.session_token, TOKEN, "токен стирается после конца встречи");

    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    assert!(matches!(app.screen, Screen::Login(_)), "после `Left` — «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert!(!app.forced_sign_out, "флаг принудительного выхода снят");
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "«Вход» открывается без сообщений"
    );
}

/// Неудавшийся перелогин из комнаты (OW-23, ревью У6): смена пароля прошла — сессии
/// отозваны, авто-перелогин упал (сеть) — конец сессии идёт через `session_expired`:
/// встреча закрывается первой, и за «Входом» не остаются живые микрофон и запись.
#[test]
fn relogin_failure_in_room_closes_the_meeting_first() {
    let mut app = app_in_room();
    let (commands, mut rx) = mpsc::unbounded_channel();
    app.commands = Some(commands);
    start_recording(&mut app);
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Ok(()),
        },
    );
    feed_outcome(&mut app, relogin_err(ApiError::Unavailable));
    assert!(app.forced_sign_out, "принудительный выход, как при 401 встречи");
    assert_eq!(
        drain(&mut rx),
        vec![SessionCommand::Leave],
        "встреча закрывается первой"
    );
    assert_eq!(app.question, None, "без вопроса о записи — сессий больше нет");
    assert!(app.profile.is_none(), "диалог закрыт — резервного текста в нём нет");
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "до конца встречи комната открыта"
    );

    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    assert!(matches!(app.screen, Screen::Login(_)), "после `Left` — «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert!(!app.forced_sign_out, "флаг принудительного выхода снят");
    assert_eq!(
        app.password_window,
        PasswordWindow::None,
        "перелогин не висит: сессия кончилась"
    );
    assert!(app.account.is_none(), "учётной записи больше нет");
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "«Вход» открывается без сообщений"
    );
}

/// Гонка смены пароля с опросом лобби (Р15, ревью У6 I4): сервис отозвал все сессии
/// учётки, пока идёт запрос профиля или авто-перелогин, — 401 опроса пришёл от
/// старого токена и игнорируется: сессию он не заканчивает, перелогин не ломает;
/// после перелогина опрос идёт с новым токеном. Вне этого окна 401 — конец сессии.
#[test]
fn password_change_poll_401_during_relogin_is_ignored() {
    let poll_401 = || ApiOutcome::RoomPoll {
        server: SERVER_ID.into(),
        result: Err(ApiError::Unauthorized),
    };
    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    // Окно busy: запрос смены ещё в полёте, а опрос уже получил 401.
    feed_outcome(&mut app, poll_401());
    assert!(
        matches!(app.screen, Screen::Server(_)),
        "401 в окне busy не уводит на «Вход»"
    );
    assert_eq!(app.settings.session_token, TOKEN, "токен на месте");
    assert!(app.profile.is_some(), "диалог живёт: ответ ещё не пришёл");

    // Смена прошла: перелогин идёт; 401 опроса от старого токена — игнор.
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Ok(()),
        },
    );
    assert_eq!(app.password_window, PasswordWindow::Relogining, "авто-перелогин пошёл");
    feed_outcome(&mut app, poll_401());
    assert!(
        matches!(app.screen, Screen::Server(_)),
        "401 в окне перелогина не уводит на «Вход»"
    );
    assert_eq!(app.password_window, PasswordWindow::Relogining, "перелогин не сломан");
    assert_eq!(app.settings.session_token, TOKEN, "старый токен до ответа перелогина");
    assert!(app.toasts.texts(Instant::now()).is_empty(), "тихо: без тостов");

    // Перелогин удался: новый токен — источник следующего опроса, тост, диалог закрыт,
    // пользователь там же, где был.
    feed_outcome(&mut app, relogin_ok("новый-токен"));
    assert_eq!(
        app.settings.session_token, "новый-токен",
        "следующий опрос уйдёт с новым токеном"
    );
    assert!(app.profile.is_none(), "диалог закрылся");
    assert!(
        app.toasts.texts(Instant::now()).contains(&profile::PASSWORD_CHANGED),
        "тост «Пароль изменён»"
    );
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Lobby(_),
                ..
            })
        ),
        "пользователь остаётся в лобби"
    );
    // Вне окна смены пароля 401 снова заканчивает сессию.
    feed_outcome(&mut app, poll_401());
    assert!(
        matches!(app.screen, Screen::Login(_)),
        "вне окна смены пароля 401 — конец сессии"
    );

    // «Ваши серверы» в окне перелогина: поздний 401 опроса закрытого лобби тоже
    // игнорируется, новый токен приходит прямо на списке.
    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Ok(()),
        },
    );
    app.to_servers();
    feed_outcome(&mut app, poll_401());
    assert!(
        matches!(app.screen, Screen::Servers(_)),
        "поздний 401 опроса в окне перелогина не уводит на «Вход»"
    );
    feed_outcome(&mut app, relogin_ok("новый-токен"));
    assert_eq!(
        app.settings.session_token, "новый-токен",
        "новый токен сохранён — с «Ваших серверов»"
    );
    assert!(matches!(app.screen, Screen::Servers(_)), "перелогин экраны не меняет");
    assert!(
        app.toasts.texts(Instant::now()).contains(&profile::PASSWORD_CHANGED),
        "тост «Пароль изменён»"
    );
}

/// 401 открытия сервера в окне смены пароля (OW-24): клик по серверу ушёл со
/// старым токеном, сервис отозвал все сессии — это не конец сессии: «Сервер
/// недоступен» с «Повторить» (повтор уйдёт уже с новым токеном перелогина),
/// а не «Вход», на котором пользователь застревал бы с живым токеном.
#[test]
fn server_open_401_during_password_change_shows_unavailable_not_login() {
    let mut app = signed_in(&[shtab()]);
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Ok(()),
        },
    );
    assert_eq!(app.password_window, PasswordWindow::Relogining, "авто-перелогин пошёл");

    // Клик по серверу со старым токеном: в ответе — 401 отзыва.
    app.handle_servers_action(ServersAction::Enter(shtab()));
    feed_outcome(
        &mut app,
        ApiOutcome::View {
            server: SERVER_ID.into(),
            result: Err(ApiError::Unauthorized),
        },
    );
    assert!(matches!(app.screen, Screen::Servers(_)), "сессия жива: не «Вход»");
    assert!(
        matches!(&app.screen, Screen::Servers(servers) if servers.status == ServersStatus::Unavailable),
        "«Сервер недоступен» с «Повторить»"
    );
    assert_eq!(app.settings.session_token, TOKEN, "токен не тронут");
    assert!(app.account.is_some(), "учётная запись на месте");
}

/// Диалог профиля закрыт, пока запрос смены пароля в полёте (OW-24): busy-флаг
/// смены живёт в `App`, а не в открытом диалоге — 401 опроса от старого токена
/// игнорируется, сессия не заканчивается, перелогин не заводится.
#[test]
fn room_poll_401_with_closed_dialog_during_password_change_is_ignored() {
    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    // Пользователь закрыл диалог, не дожидаясь ответа (Esc и «Закрыть» работают
    // и в busy): раньше busy читался из диалога и окно смены «терялось».
    app.handle_profile_action(ProfileAction::Close);
    assert!(app.profile.is_none(), "диалог закрыт");
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Err(ApiError::Unauthorized),
        },
    );
    assert!(
        matches!(app.screen, Screen::Server(_)),
        "401 в окне смены не уводит на «Вход»"
    );
    assert_eq!(app.settings.session_token, TOKEN, "токен на месте");
    assert_eq!(
        app.password_window,
        PasswordWindow::Changing,
        "ответ смены ещё не пришёл — перелогина нет"
    );
}

/// Выход во время авто-перелогина (Р15/Р16, ревью У6 M4): пользователь вышел, пока
/// шёл перелогин, — поздний успех не возвращает токен на «Вход».
#[test]
fn late_relogin_success_after_sign_out_does_not_restore_the_token() {
    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Ok(()),
        },
    );
    assert_eq!(app.password_window, PasswordWindow::Relogining, "авто-перелогин пошёл");
    app.handle_user_line_action(UserLineAction::SignOut);
    assert!(matches!(app.screen, Screen::Login(_)), "выход — экран «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт локально сразу");
    assert_eq!(app.password_window, PasswordWindow::None, "выход снимает и перелогин");

    // Поздний успех перелогина: окно уже вышло — ответ чужой.
    feed_outcome(&mut app, relogin_ok("новый-токен"));
    assert!(matches!(app.screen, Screen::Login(_)), "«Вход» остаётся «Входом»");
    assert!(app.settings.session_token.is_empty(), "токен не восстановился");
    assert!(app.account.is_none(), "учётной записи нет");
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "тоста «Пароль изменён» нет — пользователь уже вышел"
    );
}

/// Поздний успех смены пароля после выхода из учётной записи (ревью ветки
/// уборки остатков): пользователь вышел, пока смена была в полёте
/// (`Changing`, диалог закрыт) — ответ мёртвого окна не заводит
/// авто-перелогин и не трогает уже заполненный «Вход».
#[test]
fn late_password_change_success_after_sign_out_does_not_start_relogin() {
    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    assert_eq!(app.password_window, PasswordWindow::Changing, "смена в полёте");

    // Диалог закрыли во время запроса (безопасно после фикса окна в App),
    // затем пользователь вышел из учётной записи.
    app.handle_profile_action(ProfileAction::Close);
    app.handle_user_line_action(UserLineAction::SignOut);
    assert!(matches!(app.screen, Screen::Login(_)), "выход — экран «Вход»");
    assert_eq!(app.password_window, PasswordWindow::None, "выход снял окно смены");

    // Пользователь принялся вводить логин заново.
    app.screen = Screen::Login(login_filled());

    // Поздний успех смены: окно уже мёртво — ответ не применяется.
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Ok(()),
        },
    );
    assert_eq!(app.password_window, PasswordWindow::None, "перелогин не заводится");

    // Чужой ответ перелогина (не должен был отправляться) не выкидывает
    // пользователя с заполняемого «Входа».
    feed_outcome(&mut app, relogin_err(ApiError::BadCredentials));
    assert!(
        matches!(&app.screen, Screen::Login(state) if state.username == "dima"),
        "экран «Вход» не пересоздаётся — введённое на месте"
    );
    assert!(app.settings.session_token.is_empty(), "токен не появляется");
}

/// Поздний ответ авто-перелогина при ручном входе (OW-24): пользователь вышел из
/// окна перелогина и стал входить вручную — попытка (`LoginAttempt`) различает
/// ответы, чужой ответ перелогина не завершает «Подключаемся…» ручного входа.
#[test]
fn late_relogin_answer_is_not_applied_as_the_manual_login_answer() {
    let mut app = app_in_lobby();
    open_profile(&mut app);
    password_draft(&mut app, "старый-пароль", "новый-пароль");
    app.handle_profile_action(ProfileAction::ChangePassword);
    feed_outcome(
        &mut app,
        ApiOutcome::Password {
            new: "новый-пароль".into(),
            result: Ok(()),
        },
    );
    assert_eq!(app.password_window, PasswordWindow::Relogining, "авто-перелогин пошёл");
    app.handle_user_line_action(UserLineAction::SignOut);
    assert_eq!(app.password_window, PasswordWindow::None, "выход снимает перелогин");

    // Пользователь стал входить вручную: «Подключаемся…» ждёт ответ ручного входа.
    app.screen = Screen::Login(login_filled());
    app.handle_login_action(LoginAction::SignIn);
    assert!(
        matches!(&app.screen, Screen::Login(state) if state.status == LoginStatus::Checking),
        "ручной вход в полёте"
    );

    // Догнал ответ авто-перелогина: попытка не та — ответ не применяется.
    feed_outcome(&mut app, relogin_ok("чужой-токен"));
    assert!(
        matches!(&app.screen, Screen::Login(state) if state.status == LoginStatus::Checking),
        "чужой ответ перелогина «Подключаемся…» не завершает"
    );
    assert!(app.settings.session_token.is_empty(), "чужой токен не сохранён");
    assert!(app.account.is_none(), "чужой учётной записи нет");

    // Настоящий ответ ручного входа применяется как обычно.
    feed_outcome(&mut app, login_ok());
    assert!(matches!(app.screen, Screen::Servers(_)), "ручной вход завершён");
    assert_eq!(app.settings.session_token, TOKEN, "токен ручного входа сохранён");
}

/// «Выйти» из строки пользователя в лобби — полный выход (Р16): токен стёрт
/// локально сразу, «Вход» с предзаполненным адресом, logout уходит фоном.
#[test]
fn sign_out_from_the_user_line_clears_the_token_and_opens_login() {
    let mut app = app_in_lobby();
    app.handle_user_line_action(UserLineAction::SignOut);
    assert!(matches!(app.screen, Screen::Login(_)), "выход — экран «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт локально");
    assert!(app.account.is_none());
    assert!(
        matches!(&app.screen, Screen::Login(state) if !state.service_url.is_empty()),
        "адрес остаётся предзаполненным"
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
        with_recording(RecordingState::Active {
            folder: PathBuf::from("C:/Записи"),
            started_at: Instant::now()
        })
        .recording_active()
    );
    assert!(!with_recording(RecordingState::Finished(PathBuf::from("C:/Записи"))).recording_active());
    assert!(!with_recording(RecordingState::Idle).recording_active());
    assert!(!app_in_lobby().recording_active(), "в лобби записи нет");
    assert!(!app_at_launch().recording_active(), "на входе записи нет");
}

#[test]
fn screen_events_update_the_room_view() {
    let mut app = app_in_room();
    let target = CaptureTarget {
        kind: CaptureKind::Screen,
        id: 1,
        label: "Монитор 1".to_string(),
    };
    {
        let view = app.room_view().expect("встреча открыта");
        view.picker.open();
    }
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Active("Монитор 1".to_string()),
        generation: 1,
    });
    let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
    let _ = app.tx.send(UiEvent::CaptureSources(Ok(vec![target.clone()])));
    app.pump_events();
    let view = app.room_view().expect("встреча открыта");
    assert_eq!(view.sharing, Sharing::Active("Монитор 1".to_string()));
    assert_eq!(view.watching.as_deref(), Some("a"));
    assert_eq!(
        view.picker.state,
        Picker::Listed {
            sources: vec![target],
            chosen: None,
            error: None,
        }
    );
}

#[test]
fn source_list_opens_only_a_picker_that_is_waiting() {
    let mut app = app_in_room();
    let target = CaptureTarget {
        kind: CaptureKind::Window,
        id: 7,
        label: "Документ".to_string(),
    };
    // Пользователь уже передумал: список не открывает окно заново.
    let _ = app.tx.send(UiEvent::CaptureSources(Ok(vec![target])));
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Starting,
        generation: 1,
    });
    let _ = app.tx.send(UiEvent::Sharing {
        session: app.session_seq,
        state: Sharing::Idle,
        generation: 1,
    });
    app.pump_events();
    let view = app.room_view().expect("встреча открыта");
    assert!(
        view.picker.is_closed(),
        "поздний список после закрытого диалога диалог не открывает"
    );
    assert_eq!(view.sharing, Sharing::Idle);
}

#[test]
fn new_frame_reaches_the_texture_until_the_choice_changes() {
    let mut app = app_in_room();
    {
        let view = app.room_view().expect("встреча открыта");
        view.watching = Some("a".to_string());
    }
    app.media.frames.replace(
        app.media.frames.generation(),
        (8, 8),
        egui::ColorImage::filled([8, 8], egui::Color32::WHITE),
    );
    let ctx = app.ctx.clone();
    app.room_view().expect("встреча открыта").refresh_textures(&ctx);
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
fn window_kind_follows_the_screen() {
    let entry = DesiredWindow {
        title: "kiotalk".into(),
        size: (760.0, 600.0),
        min: (760.0, 600.0),
    };
    let server = DesiredWindow {
        title: "Штаб — kiotalk".into(),
        size: (1280.0, 800.0),
        min: (960.0, 600.0),
    };
    assert_eq!(
        app_at_launch().desired_window(),
        entry,
        "«Вход» — узкое окно без уменьшения"
    );
    assert_eq!(
        signed_in(&[]).desired_window(),
        entry,
        "«Ваши серверы» — то же окно входа"
    );
    assert_eq!(
        app_in_lobby().desired_window(),
        server,
        "сервер — широкое окно с минимумом"
    );
}

/// Серверный экран без учётной записи — ошибка машины, а не «нечего рисовать»
/// (Р8, ревью У6 M6): без входа сервер не открыть, и `server_account` (его кадр
/// зовёт только для `Screen::Server`) на `None` в отладке паникует; в release —
/// запись в журнал и экран не рисуется. Паника живёт только в debug — тест тоже
/// (OW-24): в release-прогоне ему нечего ловить.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "учётная запись не установлена для серверного экрана")]
fn server_screen_without_account_is_a_machine_error() {
    let _ = App::server_account(None);
}

/// Момент заведомо старше `ATTEMPT_DEAD_AFTER`: попытка, ушедшая в полёт тогда, считается зависшей.
fn stale_instant() -> Instant {
    #[expect(
        clippy::expect_used,
        reason = "смещение в 11 с заведомо меньше любого осмысленного системного времени"
    )]
    Instant::now()
        .checked_sub(ATTEMPT_DEAD_AFTER + Duration::from_secs(1))
        .expect("смещение помещается в представление Instant")
}

#[test]
fn audio_retry_is_due_immediately_then_postponed_for_five_seconds() {
    // Первая попытка разрешена сразу; отказ сдвигает следующую на AUDIO_RETRY_AFTER.
    let now = Instant::now();
    let mut retry = AudioRetry { next_at: now };
    assert!(retry.due(now));
    retry.postpone(now);
    assert!(!retry.due(now + Duration::from_secs(4)), "кулдаун ещё не вышел");
    assert!(retry.due(now + AUDIO_RETRY_AFTER), "через 5 с попытка снова разрешена");
}

#[test]
fn audio_action_spawns_when_due_and_idle() {
    // Лобби без подсистемы, попытки в полёте нет, кулдаун вышел: кадр заводит попытку.
    let app = app_in_lobby();
    assert!(matches!(app.audio_action(Instant::now()), AudioAction::SpawnAttempt));
}

#[test]
fn entering_a_room_before_audio_starts_does_not_cancel_device_discovery() {
    let mut app = app_in_room();
    let now = Instant::now();
    assert!(matches!(app.audio_action(now), AudioAction::SpawnAttempt));
    let (tx, rx) = std::sync::mpsc::channel();
    app.audio_attempt = Some(rx);
    assert!(matches!(app.audio_action(now), AudioAction::WaitForAttempt));
    tx.send(Err("временный отказ".into())).unwrap();
    app.poll_audio();
    assert!(matches!(app.audio_action(now), AudioAction::RetryLater));
    assert!(matches!(
        app.audio_action(Instant::now() + AUDIO_RETRY_AFTER),
        AudioAction::SpawnAttempt
    ));
}

#[test]
#[cfg(windows)]
#[ignore = "нужны аудиоустройства Windows и неизменный набор устройств в течение проверки"]
fn late_audio_reaches_the_room_and_survives_repeated_connection_teardown() {
    use livekit::{prelude::PlatformAudio, rtc_engine::lk_runtime::LkRuntime};

    let mut app = app_in_room();
    let mut room_audio = app.audio_for_room();
    let (tx, rx) = std::sync::mpsc::channel();
    app.audio_attempt = Some(rx);
    tx.send(Ok(Arc::new(PlatformAudio::new().expect("аудиоустройства Windows"))))
        .unwrap();
    app.poll_audio();
    let audio = room_audio.try_recv().expect("подсистема пришла в уже открытый звонок");
    let devices = || {
        // Проверяем границу до collect. Раньше код ошибки -1 превращался в usize::MAX.
        let inputs = audio.recording_devices();
        let outputs = audio.playout_devices();
        for count in [inputs.size_hint().1, outputs.size_hint().1] {
            assert!(
                count.is_some_and(|n| i16::try_from(n).is_ok()),
                "ошибка вместо числа устройств"
            );
        }
        let ids = (
            inputs.map(|d| d.id).collect::<Vec<_>>(),
            outputs.map(|d| d.id).collect::<Vec<_>>(),
        );
        assert!(
            !ids.0.is_empty() && !ids.1.is_empty(),
            "нужны микрофон и устройство вывода"
        );
        ids
    };
    let before = devices();
    for _ in 0..3 {
        let peer = LkRuntime::instance()
            .pc_factory()
            .create_peer_connection(livekit::webrtc::prelude::RtcConfiguration::default())
            .expect("создание локального соединения");
        peer.close();
        drop(peer);
        assert_eq!(devices(), before);
        let next = app
            .audio_for_room()
            .try_recv()
            .expect("следующий звонок получает аудио сразу");
        assert!(Arc::ptr_eq(&audio, &next));
    }
}

#[test]
fn only_the_latest_room_waits_for_devices_until_the_final_failure() {
    use tokio::sync::oneshot::error::TryRecvError;

    let mut app = app_in_lobby();
    let mut old = app.audio_for_room();
    let mut current = app.audio_for_room();
    assert!(matches!(old.try_recv(), Err(TryRecvError::Closed)));
    for _ in 0..MAX_DEAD_ATTEMPTS {
        assert!(matches!(current.try_recv(), Err(TryRecvError::Empty)));
        app.fail_attempt("отказ");
        app.poll_audio();
    }
    assert!(matches!(current.try_recv(), Err(TryRecvError::Closed)));
}

#[test]
fn audio_action_waits_while_attempt_in_flight_even_when_due() {
    // Попытка в полёте (имитация — канал с брошенным отправителем, FFI не трогаем):
    // вторую кадр не заводит, что бы ни показывал кулдаун.
    let mut app = app_in_lobby();
    let (tx, rx) = std::sync::mpsc::channel::<Result<Arc<livekit::prelude::PlatformAudio>, String>>();
    drop(tx);
    app.audio_attempt = Some(rx);
    assert!(matches!(app.audio_action(Instant::now()), AudioAction::WaitForAttempt));
}

#[test]
fn audio_action_retries_later_after_failure() {
    // Отказ сдвинул кулдаун: кадр ждёт, а не штормит попытками.
    let mut app = app_in_lobby();
    let now = Instant::now();
    app.audio_retry.postpone(now);
    assert!(matches!(app.audio_action(now), AudioAction::RetryLater));
}

#[test]
fn poll_audio_after_dead_attempt_fails_and_postpones() {
    // Поток попытки умер без ответа (канал разорван): «в полёте» не зависает вечно —
    // попытка снята, кулдаун сдвинут.
    let mut app = app_in_lobby();
    let (tx, rx) = std::sync::mpsc::channel::<Result<Arc<livekit::prelude::PlatformAudio>, String>>();
    drop(tx);
    app.audio_attempt = Some(rx);
    let now = Instant::now();
    app.poll_audio();
    assert!(app.audio_attempt.is_none(), "разорванная попытка снята");
    assert!(!app.audio_retry.due(now), "после отказа — кулдаун");
}

#[test]
fn poll_audio_abandons_attempt_that_outlives_the_deadline() {
    // Попытка молчит дольше ATTEMPT_DEAD_AFTER (живой канал, время вышло): снимается
    // как зависшая, кулдаун сдвинут — «в полёте» не виснет вечно.
    let mut app = app_in_lobby();
    let (_tx, rx) = std::sync::mpsc::channel::<Result<Arc<livekit::prelude::PlatformAudio>, String>>();
    app.audio_attempt = Some(rx);
    app.audio_attempted_at = Some(stale_instant());
    app.poll_audio();
    assert!(app.audio_attempt.is_none(), "зависшая попытка снята");
    assert!(!app.audio_retry.due(Instant::now()), "после зависания — кулдаун");
}

#[test]
fn poll_audio_keeps_fresh_attempt_waiting() {
    // Живая попытка, срок не вышел: приёмник остаётся на месте, попытка в полёте.
    let mut app = app_in_lobby();
    let (_tx, rx) = std::sync::mpsc::channel::<Result<Arc<livekit::prelude::PlatformAudio>, String>>();
    app.audio_attempt = Some(rx);
    app.audio_attempted_at = Some(Instant::now());
    app.poll_audio();
    assert!(app.audio_attempt.is_some(), "свежая попытка остаётся в полёте");
}

#[test]
fn audio_action_stops_spawning_after_three_dead_attempts() {
    // Три зависшие попытки подряд: кадр больше не штормит — ждать пересборки лобби.
    let mut app = app_in_lobby();
    for _ in 0..3 {
        let (tx, rx) = std::sync::mpsc::channel::<Result<Arc<livekit::prelude::PlatformAudio>, String>>();
        drop(tx);
        app.audio_attempt = Some(rx);
        app.audio_attempted_at = Some(stale_instant());
        app.poll_audio();
    }
    assert!(
        matches!(app.audio_action(Instant::now()), AudioAction::RetryLater),
        "после трёх зависших попыток новых не заводится"
    );
}

/// Поздний успех открытия после тихого 401-выхода отбрасывается: запрос ушёл до ответа
/// 401 списка, лобби с уже стёртым токеном сессии не открывается (находка ревью T3).
#[test]
fn late_view_success_after_silent_sign_out_is_dropped() {
    let mut app = signed_in(&[shtab()]);
    // Клик по строке ушёл, ответ ещё в полёте: пришёл поздний 401 проверки сессии.
    app.handle_servers_action(ServersAction::Enter(shtab()));
    feed_outcome(&mut app, ApiOutcome::Me(Err(ApiError::Unauthorized)));
    assert!(matches!(app.screen, Screen::Login(_)), "401 уводит на «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");

    // Поздний успех открытия: лобби без сессии не открывается, ответ отброшен.
    feed_outcome(
        &mut app,
        ApiOutcome::View {
            server: SERVER_ID.into(),
            result: Ok(server_info()),
        },
    );
    assert!(matches!(app.screen, Screen::Login(_)), "поздний успех отброшен");
    assert!(app.toasts.texts(Instant::now()).is_empty(), "без тостов");
    assert!(app.commands.is_none(), "сессии нет");
}

/// Двойной клик по двум строкам: первый ответ открывает свой сервер, поздний ответ
/// второго клика (даже отказ) открытый сервер не трогает.
#[test]
fn late_view_answer_after_opening_another_server_is_dropped() {
    let list = vec![shtab(), brief("b", "Кладовка")];
    let mut app = signed_in(&list);
    // Двойной клик по двум строкам: первый ответ открывает свой сервер, второй — поздний.
    app.handle_servers_action(ServersAction::Enter(list[0].clone()));
    app.handle_servers_action(ServersAction::Enter(list[1].clone()));
    feed_outcome(
        &mut app,
        ApiOutcome::View {
            server: SERVER_ID.into(),
            result: Ok(server_info()),
        },
    );
    assert!(matches!(app.screen, Screen::Server(_)), "первый ответ открыл сервер");
    feed_outcome(
        &mut app,
        ApiOutcome::View {
            server: "b".into(),
            result: Err(ApiError::Unavailable),
        },
    );
    assert!(
        matches!(app.screen, Screen::Server(_)),
        "поздний ответ второго клика не уводит с открытого сервера"
    );
}

/// 401 на открытие сервера — конец сессии (Р8, ревью У6 I3): «Вход» без сообщений и
/// токен стёрт, а не «Сервер недоступен» с «Повторить» на отозванной сессии.
#[test]
fn view_401_routes_to_sign_in() {
    let mut app = signed_in(&[shtab()]);
    app.handle_servers_action(ServersAction::Enter(shtab()));
    feed_outcome(
        &mut app,
        ApiOutcome::View {
            server: SERVER_ID.into(),
            result: Err(ApiError::Unauthorized),
        },
    );
    assert!(matches!(app.screen, Screen::Login(_)), "401 — «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert!(app.account.is_none(), "учётной записи больше нет");
    assert!(
        app.toasts.texts(Instant::now()).is_empty(),
        "тихо: ни тостов, ни строки состояния"
    );
    assert_eq!(
        Settings::load(&app.settings_path).unwrap().session_token,
        "",
        "токен стёрт и в config.toml"
    );
}

// Покидание сервера и три выхода (Р16, задача 8 плана У6).

/// «Покинуть сервер» в лобби (Р16): сначала подтверждение «Покинуть сервер?» с именем
/// сервера, удаление — только после него; «Отмена» снимает намерение, ничего не уходит.
#[test]
fn leave_server_from_lobby_asks_before_deleting() {
    let mut app = app_in_lobby();
    app.handle_lobby_action(LobbyAction::LeaveServer);
    assert_eq!(
        app.leave_ask,
        Some(LeaveAsk {
            server: "Штаб".into()
        }),
        "сначала подтверждение с именем сервера (У5 5.6)"
    );
    assert_eq!(app.pending, Some(PendingLeave::LeaveServer));
    assert!(
        matches!(app.screen, Screen::Server(_)),
        "до ответа пользователь остаётся на сервере"
    );
    assert!(
        app.api_rx.try_recv().is_err(),
        "пока вопрос не отвечён — никаких запросов"
    );

    // «Отмена»: диалог закрыт, намерение снято, пользователь на месте.
    app.answer_pending(false);
    assert_eq!(app.leave_ask, None, "«Отмена» закрывает диалог");
    assert_eq!(app.pending, None, "«Отмена» снимает намерение");
    assert!(matches!(app.screen, Screen::Server(_)));
}

/// Успешное покидание (Р16): подтверждение отправляет настоящий `DELETE
/// /api/my/servers/<id>` с Bearer сессии; успех — сервер забыт в порядке привычки,
/// «Ваши серверы» перечитывают список, покинутый сервер из него вычищается.
#[test]
fn leave_server_success_cleans_order_and_reloads() {
    let (base, request) = serve_once("200 OK", "");
    let mut app = lobby_without_pending_requests();
    app.settings.service_url = base;

    app.handle_lobby_action(LobbyAction::LeaveServer);
    app.answer_pending(true);
    assert_eq!(app.leave_ask, None, "диалог закрыт — запрос ушёл");
    // Задача запроса прогоняется на runtime окна до исхода; до неё в очереди задач нет
    // (`lobby_without_pending_requests`) — сервер-петля примет именно удаление.
    {
        let rt = app.rt.as_ref().unwrap();
        let rx = &mut app.api_rx;
        let outcome = rt.block_on(async {
            loop {
                match rx.recv().await {
                    Some(leave @ ApiOutcome::Leave { .. }) => break leave,
                    Some(_) => {}
                    None => panic!("канал исходов закрылся без ответа на удаление"),
                }
            }
        });
        let ApiOutcome::Leave {
            ref server,
            result: Ok(()),
        } = outcome
        else {
            panic!("успешное покидание — исход Ok: {outcome:?}")
        };
        assert_eq!(server, SERVER_ID);
        let sent = request.recv().unwrap();
        let (head, body) = sent.split_once("\r\n\r\n").unwrap();
        let head = head.to_lowercase();
        assert!(
            head.starts_with(&format!("delete /api/my/servers/{}", SERVER_ID.to_lowercase())),
            "{head}"
        );
        assert!(head.contains(&format!("authorization: bearer {TOKEN}")), "{head}");
        assert!(body.is_empty(), "тела у удаления нет");
        // Исход возвращается в канал, машину прогоняет `pump_events`, как вживую.
        let _ = app.api_tx.send(outcome);
    }
    app.pump_events();

    // Сервер забыт: порядок привычки чист, «Ваши серверы» ждут список.
    assert!(
        !app.settings.servers.contains(&SERVER_ID.to_string()),
        "покинутый сервер вычищен из порядка: {:?}",
        app.settings.servers
    );
    assert!(app.known_servers.iter().all(|known| known.id != SERVER_ID));
    let Screen::Servers(servers) = &app.screen else {
        panic!("после покидания — «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Loading, "список перечитывается");

    // Список пришёл: покинутого сервера в нём нет, порядок записан (sync после перечитывания).
    feed_outcome(&mut app, ApiOutcome::Servers(Ok(vec![brief("other", "Кладовка")])));
    let Screen::Servers(servers) = &app.screen else {
        panic!("«Ваши серверы» на месте")
    };
    assert_eq!(servers.status, ServersStatus::Ready);
    assert_eq!(servers.list, [brief("other", "Кладовка")]);
    assert_eq!(app.settings.servers, ["other"]);
}

/// Отказ покидания (Р16): причина — тостом, пользователь остаётся на сервере.
#[test]
fn leave_server_failure_toasts_and_stays() {
    let mut app = app_in_lobby();
    app.handle_lobby_action(LobbyAction::LeaveServer);
    app.answer_pending(true);
    feed_outcome(
        &mut app,
        ApiOutcome::Leave {
            server: SERVER_ID.into(),
            result: Err(ApiError::Unavailable),
        },
    );
    assert!(matches!(app.screen, Screen::Server(_)), "отказ — остаёмся на сервере");
    assert_eq!(app.leave_ask, None, "диалог закрыт");
    assert_eq!(app.pending, None, "намерение исполнено");
    assert!(
        app.toasts.texts(Instant::now()).contains(&"Сервер недоступен"),
        "причина отказа — тост `text()`"
    );
}

/// Потеря доступа закрывает подтверждение покидания (Р10, ревью У6 M5): диалог не
/// переживает 403/404 — сервера больше нет, покидать нечего.
#[test]
fn access_lost_closes_leave_ask() {
    let mut app = app_in_lobby();
    app.handle_lobby_action(LobbyAction::LeaveServer);
    assert!(app.leave_ask.is_some(), "подтверждение открыто");
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Err(ApiError::Forbidden),
        },
    );
    assert!(
        matches!(app.screen, Screen::Servers(_)),
        "потеря доступа — «Ваши серверы»"
    );
    assert_eq!(app.leave_ask, None, "диалог закрыт");
    assert_eq!(app.pending, None, "намерение покидания снято");
}

/// Позднее покидание (Р16, ревью У6 M1): пока шло удаление, пользователь вернулся к
/// «Вашим серверам» — успех всё равно вычищает сервер из привычки, из последнего и из
/// показанного списка; экран не меняется, перечитывания нет.
#[test]
fn late_leave_cleans_the_server_from_the_open_list() {
    let list = vec![shtab(), brief("b", "Кладовка")];
    let mut app = signed_in(&list);
    open_server(&mut app, &list[0]);
    app.handle_lobby_action(LobbyAction::LeaveServer);
    app.answer_pending(true);
    assert_eq!(app.leave_ask, None, "диалог закрыт — запрос ушёл");
    // Не дожидаясь ответа — «К серверам»: список показан сразу, сервер ещё в нём.
    app.to_servers();
    let Screen::Servers(servers) = &app.screen else {
        panic!("«Ваши серверы»")
    };
    assert_eq!(servers.list, list, "покидаемый сервер ещё в списке — ответ не пришёл");

    feed_outcome(
        &mut app,
        ApiOutcome::Leave {
            server: SERVER_ID.into(),
            result: Ok(()),
        },
    );
    let Screen::Servers(servers) = &app.screen else {
        panic!("экран не меняется: сервер уже закрыт")
    };
    assert_eq!(
        servers.status,
        ServersStatus::Ready,
        "без перечитывания: экран уже «Ваши серверы»"
    );
    assert_eq!(
        servers.list,
        [list[1].clone()],
        "покинутый сервер вычищен из показанного списка"
    );
    assert_eq!(app.known_servers, [list[1].clone()], "и из последнего списка");
    assert_eq!(app.settings.servers, ["b"], "и из привычки");
    assert_eq!(
        Settings::load(&app.settings_path).unwrap().servers,
        ["b"],
        "и в config.toml"
    );
}

/// «Покинуть сервер» из комнаты (Р16, поправка ревью): пункт меню сразу открывает
/// подтверждение, не трогая встречу; подтверждение закрывает встречу прежде удаления —
/// команда выхода уходит, комната открыта до `Left`; после конца встречи намерение
/// исполняется — лобби того же сервера и удаление из состава.
#[test]
fn leaving_from_room_closes_meeting_before_delete() {
    let (base, request) = serve_once("200 OK", "");
    let mut app = lobby_without_pending_requests();
    app.settings.service_url = base;
    // Встреча собрана настоящей машиной до `Connected`, но задача сессии не спавнится:
    // тест прогоняет runtime ради запроса покидания, и живая сессия подменила бы его
    // своим `room_token` на единственном accept сервера-петли.
    let (commands, mut rx) = mpsc::unbounded_channel();
    app.commands = Some(commands);
    app.session_seq = 1;
    let _ = app.tx.send(UiEvent::Connected {
        room: "Default".to_string(),
    });
    app.pump_events();
    assert!(app.in_room(), "встреча открыта");

    // Пункт меню сразу открывает подтверждение (У5 5.6) — встреча ещё жива.
    app.handle_room_action(RoomAction::LeaveServer);
    assert_eq!(
        app.leave_ask,
        Some(LeaveAsk {
            server: "Штаб".into()
        }),
        "подтверждение — на обеих поверхностях, модально до закрытия встречи"
    );
    assert_eq!(app.pending, Some(PendingLeave::LeaveServer));
    assert_eq!(
        drain(&mut rx),
        vec![] as Vec<SessionCommand>,
        "диалог сам встречу не закрывает"
    );

    // Подтверждение: встреча закрывается прежде удаления (Р16).
    app.answer_pending(true);
    assert_eq!(app.leave_ask, None, "диалог закрыт");
    assert_eq!(app.pending, Some(PendingLeave::LeaveServer));
    assert_eq!(
        drain(&mut rx),
        vec![SessionCommand::Leave],
        "встреча закрывается прежде удаления (Р16)"
    );
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "до конца встречи комната открыта"
    );
    assert!(
        app.api_rx.try_recv().is_err(),
        "пока встреча не закрылась — удаление не уходит"
    );

    // Встреча закрылась: намерение исполняется — лобби и удаление из состава.
    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Lobby(_),
                ..
            })
        ),
        "после конца встречи открыто лобби того же сервера"
    );
    assert_eq!(app.pending, None, "намерение исполнено");
    {
        let rt = app.rt.as_ref().unwrap();
        let rx = &mut app.api_rx;
        let outcome = rt.block_on(async {
            loop {
                match rx.recv().await {
                    Some(leave @ ApiOutcome::Leave { .. }) => break leave,
                    Some(_) => {}
                    None => panic!("канал исходов закрылся без ответа на удаление"),
                }
            }
        });
        let ApiOutcome::Leave {
            ref server,
            result: Ok(()),
        } = outcome
        else {
            panic!("удаление после конца встречи — исход Ok: {outcome:?}")
        };
        assert_eq!(server, SERVER_ID);
        let sent = request.recv().unwrap();
        let head = sent.split_once("\r\n\r\n").unwrap().0.to_lowercase();
        assert!(
            head.starts_with(&format!("delete /api/my/servers/{}", SERVER_ID.to_lowercase())),
            "{head}"
        );
        let _ = app.api_tx.send(outcome);
    }
    app.pump_events();
    assert!(
        matches!(app.screen, Screen::Servers(_)),
        "успешное покидание — «Ваши серверы»"
    );
}

/// «Отмена» в подтверждении из комнаты (Р16, поправка ревью): встреча, запись и
/// состав не меняются, ничего не уходит.
#[test]
fn leaving_from_room_cancel_keeps_the_meeting() {
    let mut app = app_in_room();
    let (commands, mut rx) = mpsc::unbounded_channel();
    app.commands = Some(commands);
    start_recording(&mut app);

    app.handle_room_action(RoomAction::LeaveServer);
    assert_eq!(
        app.leave_ask,
        Some(LeaveAsk {
            server: "Штаб".into()
        }),
        "пункт меню сразу открывает подтверждение"
    );
    assert_eq!(
        app.question, None,
        "вопрос записи не открывается до подтверждения покидания"
    );

    app.answer_pending(false);
    assert_eq!(app.leave_ask, None, "«Отмена» закрывает диалог");
    assert_eq!(app.pending, None, "«Отмена» снимает намерение");
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "встреча продолжается"
    );
    assert!(matches!(
        app.room_view().unwrap().recording,
        RecordingState::Active { .. }
    ));
    assert_eq!(
        drain(&mut rx),
        vec![] as Vec<SessionCommand>,
        "встреча не тронута — команд нет"
    );
}

/// «К серверам» из комнаты (Р16): встреча закрывается прежде перехода — лобби «Ваших
/// серверов» открывается не по клику, а на конец встречи.
#[test]
fn to_servers_from_room_closes_meeting_first() {
    let mut app = app_in_room();
    let (commands, mut rx) = mpsc::unbounded_channel();
    app.commands = Some(commands);

    app.handle_room_action(RoomAction::ToServers);
    assert_eq!(app.pending, Some(PendingLeave::ToServers));
    assert_eq!(drain(&mut rx), vec![SessionCommand::Leave]);
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "встреча закрывается прежде перехода — комната ещё открыта"
    );

    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    let Screen::Servers(servers) = &app.screen else {
        panic!("после конца встречи — «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready, "список показан сразу, без сети");
    assert_eq!(servers.list, [shtab()], "состав сохраняется");
    assert!(app.commands.is_none(), "канал встречи брошен");
    assert_eq!(app.pending, None);
}

/// «Выйти из учётной записи» из комнаты при записи (Р16): сначала существующий вопрос
/// о записи, после подтверждения встреча закрывается, и на `Left` — полный выход.
#[test]
fn sign_out_from_room_asks_about_recording_then_logs_out() {
    let mut app = app_in_room();
    let (commands, mut rx) = mpsc::unbounded_channel();
    app.commands = Some(commands);
    start_recording(&mut app);

    app.handle_user_line_action(UserLineAction::SignOut);
    assert_eq!(
        app.question,
        Some(ExitQuestion::SignOut),
        "запись нельзя оборвать молча"
    );
    assert_eq!(drain(&mut rx), vec![] as Vec<SessionCommand>);
    assert_eq!(app.pending, None, "намерение ставится после подтверждения");

    // «Отмена»: всё живо.
    app.answer_exit(false);
    assert_eq!(app.question, None);
    assert!(matches!(
        app.screen,
        Screen::Server(ServerState {
            view: ServerView::Room(_),
            ..
        })
    ));
    assert!(matches!(
        app.room_view().unwrap().recording,
        RecordingState::Active { .. }
    ));

    // Подтверждение: встреча закрывается, намерение ждёт `Left`.
    app.handle_user_line_action(UserLineAction::SignOut);
    app.answer_exit(true);
    assert_eq!(app.pending, Some(PendingLeave::SignOut));
    assert_eq!(drain(&mut rx), vec![SessionCommand::Leave]);
    assert!(matches!(
        app.screen,
        Screen::Server(ServerState {
            view: ServerView::Room(_),
            ..
        })
    ));

    // Конец встречи исполняет намерение: токен стёрт, «Вход» с предзаполненным адресом.
    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    assert!(matches!(app.screen, Screen::Login(_)), "после выхода — «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт локально");
    assert!(app.account.is_none());
    assert!(
        matches!(&app.screen, Screen::Login(state) if !state.service_url.is_empty()),
        "адрес остаётся предзаполненным, поля пусты"
    );
}

/// Полный выход в лобби (Р16): токен стёрт локально сразу, «Вход» с предзаполненным
/// адресом и пустыми полями, `POST /api/logout` уходит фоном без ожидания ответа.
#[test]
fn sign_out_wipes_token_immediately_and_logs_out_in_background() {
    let (base, request) = serve_once("200 OK", "");
    let mut app = lobby_without_pending_requests();
    app.settings.service_url = base;

    app.handle_user_line_action(UserLineAction::SignOut);
    assert!(matches!(app.screen, Screen::Login(_)), "выход — экран «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт локально сразу");
    assert!(app.account.is_none());
    assert!(
        matches!(&app.screen, Screen::Login(state) if !state.service_url.is_empty()),
        "адрес предзаполнен"
    );
    // Logout уходит фоном: запрос доезжает до сервиса, ответ окно не ждёт.
    {
        let rt = app.rt.as_ref().unwrap();
        let sent = rt.block_on(async {
            tokio::task::spawn_blocking(move || request.recv().unwrap())
                .await
                .unwrap()
        });
        let head = sent.split_once("\r\n\r\n").unwrap().0.to_lowercase();
        assert!(head.starts_with("post /api/logout"), "{head}");
        assert!(head.contains(&format!("authorization: bearer {TOKEN}")), "{head}");
    }
    assert!(matches!(app.screen, Screen::Login(_)), "ответ logout экран не меняет");
}

/// 401 у опроса во время встречи (Р16): принудительный выход — встрече уходит выход
/// без вопроса о записи (решение сессии сервиса), на `Left` — токен стёрт, «Вход»
/// без сообщений.
#[test]
fn unauthorized_poll_during_meeting_closes_to_login_without_question() {
    let mut app = app_in_room();
    let (commands, mut rx) = mpsc::unbounded_channel();
    app.commands = Some(commands);
    start_recording(&mut app);

    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Err(ApiError::Unauthorized),
        },
    );
    assert!(app.forced_sign_out, "поставлен принудительный выход");
    assert_eq!(
        drain(&mut rx),
        vec![SessionCommand::Leave],
        "встреча закрывается без вопроса о записи"
    );
    assert_eq!(app.question, None, "никаких вопросов — сессии больше нет");
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Room(_),
                ..
            })
        ),
        "до конца встречи комната открыта"
    );

    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    assert!(matches!(app.screen, Screen::Login(_)), "после `Left` — «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert!(!app.forced_sign_out, "флаг принудительного выхода снят");
    assert!(
        !app.toasts
            .texts(Instant::now())
            .contains(&"Сессия закончилась. Войдите ещё раз."),
        "«Вход» открывается без сообщений"
    );
}

/// Запись при принудительном выходе (Р16): вопрос не задаётся; сессия закрывает
/// запись завершённой — тост о папке приходит существующим путём и остаётся на «Входе».
#[test]
fn recording_during_forced_sign_out_closes_finished_with_folder_toast() {
    let mut app = app_in_room();
    start_recording(&mut app);
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Err(ApiError::Unauthorized),
        },
    );
    assert_eq!(app.question, None, "принудительный выход без вопроса о записи");

    // Сессия закрыла запись и отчиталась папкой — тост уходит раньше `Left` (существующий путь).
    let _ = app.tx.send(UiEvent::NoticeFolder {
        text: "Запись остановлена. Файлы: C:/Записи/встреча".to_string(),
        folder: PathBuf::from("C:/Записи/встреча"),
    });
    app.pump_events();

    let _ = app.tx.send(UiEvent::Left {
        notice: String::new(),
        session: 1,
    });
    app.pump_events();
    assert!(matches!(app.screen, Screen::Login(_)));
    assert!(
        app.toasts
            .texts(Instant::now())
            .contains(&"Запись остановлена. Файлы: C:/Записи/встреча"),
        "тост о папке записи переживает принудительный выход"
    );
    assert!(
        !app.toasts
            .texts(Instant::now())
            .contains(&"Сессия закончилась. Войдите ещё раз."),
        "без сообщений о сессии"
    );
}

/// 401 у опроса в лобби (Р16): встречи нет — тихий выход сразу, без ожидания `Left`.
#[test]
fn unauthorized_poll_in_lobby_signs_out_silently() {
    let mut app = app_in_lobby();
    feed_outcome(
        &mut app,
        ApiOutcome::RoomPoll {
            server: SERVER_ID.into(),
            result: Err(ApiError::Unauthorized),
        },
    );
    assert!(matches!(app.screen, Screen::Login(_)), "сессия кончилась — «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert!(app.toasts.texts(Instant::now()).is_empty(), "тихий выход — без тостов");
}

/// 401 у токена связи при входе (Р16): сессия учётной записи кончилась — принудительный
/// выход, а не отказ входа «не удалось войти» под кнопкой.
#[test]
fn unauthorized_join_token_signs_out_instead_of_join_error() {
    let mut app = app_in_lobby();
    app.join_room();
    let _ = app.tx.send(UiEvent::JoinFailed {
        error: JoinError::Unauthorized,
        session: 1,
    });
    app.pump_events();
    assert!(matches!(app.screen, Screen::Login(_)), "сессия кончилась — «Вход»");
    assert!(app.settings.session_token.is_empty(), "токен стёрт");
    assert!(
        !app.toasts
            .texts(Instant::now())
            .iter()
            .any(|text| text.contains("Не удалось войти")),
        "это не отказ входа — принудительный выход"
    );
}

/// Найденный релиз (§6): диалог открывается из Idle; повторный Found при идущей
/// установке диалог не подменяет.
#[test]
fn update_found_opens_dialog() {
    let mut app = app();
    assert!(matches!(app.update, UpdateUi::Idle), "старт — без диалога");
    let _ = app.tx.send(UiEvent::UpdateFound {
        version: "0.2.0".to_string(),
        notes: Some("Что нового: патчи и подписи.".to_string()),
    });
    app.pump_events();
    let UpdateUi::Offer(offer) = &app.update else {
        panic!("найденный релиз открывает диалог с предложением");
    };
    assert_eq!(offer.version, "0.2.0");
    assert_eq!(offer.notes.as_deref(), Some("Что нового: патчи и подписи."));

    // Повторный Found при идущей установке игнорируется: диалог не подменяется.
    app.update = UpdateUi::Installing(UpdateOffer {
        version: "0.2.0".to_string(),
        notes: None,
    });
    let _ = app.tx.send(UiEvent::UpdateFound {
        version: "0.3.0".to_string(),
        notes: None,
    });
    app.pump_events();
    assert!(
        matches!(&app.update, UpdateUi::Installing(offer) if offer.version == "0.2.0"),
        "Found при Installing игнорируется"
    );
}

/// Исход установки (§6): Installed применяется только из Installing; отказ —
/// тост с причиной и возврат в Idle.
#[test]
fn update_installed_and_failed() {
    let mut app = app();
    // Installed без установки — позднее событие: диалог не открывается.
    let _ = app.tx.send(UiEvent::UpdateInstalled);
    app.pump_events();
    assert!(
        matches!(app.update, UpdateUi::Idle),
        "Installed вне Installing игнорируется"
    );

    // Отказ установки: причина тостом, диалог закрыт.
    let _ = app.tx.send(UiEvent::UpdateFailed("сеть оборвалась".to_string()));
    app.pump_events();
    assert!(matches!(app.update, UpdateUi::Idle), "после отказа — без диалога");
    assert!(
        app.toasts.texts(Instant::now()).contains(&"сеть оборвалась"),
        "причина отказа — тостом"
    );

    // Успех из «Идёт обновление…»: диалог переходит к предложению перезапуска.
    app.update = UpdateUi::Installing(UpdateOffer {
        version: "0.2.0".to_string(),
        notes: None,
    });
    let _ = app.tx.send(UiEvent::UpdateInstalled);
    app.pump_events();
    assert!(
        matches!(app.update, UpdateUi::Installed),
        "успех применяется из Installing"
    );
}
