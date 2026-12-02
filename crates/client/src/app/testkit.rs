//! Общие фикстуры тестов окна (`tests.rs`, `scenarios.rs`): конструкторы
//! состояний и константы. Один источник — дрейф между модулями исключён
//! (спека 2026-11-28, раздел 5).
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use super::*;
use crate::api::accounts;
use crate::api::{Account, Member, RoomInfo, RoomMember, ServerBrief};
use crate::session::ParticipantRow;
use crate::ui::screens::login::Login;
use crate::ui::screens::servers::ServersAction;

pub(super) static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(super) const SERVICE: &str = "https://<service-domain>";
/// Токен сессии-образца: как будто вошли и токен сохранили в конфиг.
pub(super) const TOKEN: &str = "s3ss10n-t0ken-0k";
pub(super) const SERVER_ID: &str = "Ab3xYzQwEr12";

/// Свой файл настроек на тест: окно сохраняет в него токен и порядок серверов.
pub(super) fn settings_path() -> PathBuf {
    let unique = format!(
        "kiotalk-app-{}-{}.toml",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    std::env::temp_dir().join(unique)
}

pub(super) fn room() -> RoomInfo {
    RoomInfo {
        id: "default".into(),
        name: "Default".into(),
    }
}

pub(super) fn brief(id: &str, name: &str) -> ServerBrief {
    ServerBrief {
        id: id.into(),
        name: name.into(),
    }
}

/// Сервер «Штаб» — для клика по строке и ответа `View`.
pub(super) fn shtab() -> ServerBrief {
    brief(SERVER_ID, "Штаб")
}

/// Ответ `/api/me` и полю `account` ответа входа: учётная запись Димы.
pub(super) fn account() -> Account {
    Account {
        id: "me-id".into(),
        username: "dima".into(),
        display_name: "Дима".into(),
        is_admin: false,
    }
}

pub(super) fn member(id: &str, name: &str) -> Member {
    Member {
        id: id.into(),
        username: id.into(),
        display_name: name.into(),
        is_admin: false,
    }
}

/// Ответ `GET /api/servers/<id>`: «Штаб» с комнатой и составом.
pub(super) fn server_info() -> accounts::ServerInfo {
    accounts::ServerInfo {
        server: shtab(),
        rooms: vec![room()],
        members: vec![member("me-id", "Дима"), member("a-id", "Анна")],
    }
}

/// Строка ответа опроса комнаты: кто сейчас в комнате и что у него включено.
pub(super) fn room_member(identity: &str, name: &str, screen_on: bool) -> RoomMember {
    RoomMember {
        identity: identity.into(),
        name: name.into(),
        microphone_on: true,
        screen_on,
    }
}

/// Приложение без чтения настроек пользователя. Runtime `current_thread`: задачи
/// запросов (проверка запуска, «Повторить», опрос) стоят в очереди, пока тест не
/// прогонит runtime, — сеть в тестах не трогается. `LobbyAudio::start` требует
/// tokio-контекст: лобби строится под `rt.enter()`. Микрофон выключен: открытие
/// сервера через машину строит тракт лобби, и тесты не занимают настоящий микрофон.
pub(super) fn app() -> App {
    let (tx, rx) = mpsc::unbounded_channel();
    let (api_tx, api_rx) = mpsc::unbounded_channel();
    App {
        rt: Some(tokio::runtime::Builder::new_current_thread().build().unwrap()),
        ctx: egui::Context::default(),
        media: RoomMedia::default(),
        question: None,
        tx,
        rx,
        api_tx,
        api_rx,
        commands: None,
        settings: Settings {
            microphone_on: false,
            ..Settings::default()
        },
        settings_path: settings_path(),
        account: None,
        known_servers: Vec::new(),
        screen: Screen::Login(Login::default()),
        choice: DeviceChoice::default(),
        shared_audio: None,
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
    }
}

/// Приложение на запуске без токена: «Вход» с пустыми полями (адрес — из настроек).
pub(super) fn app_at_launch() -> App {
    let mut app = app();
    app.launch();
    app
}

/// Приложение вошедшего: токен в конфиге, проверка `/api/me` прошла (учётная запись
/// известна), список серверов получен и показан в порядке сервиса — то состояние, из
/// которого кликают по строке. Вход и открытие — через инъекцию исходов, как в сценариях.
pub(super) fn signed_in(servers: &[ServerBrief]) -> App {
    let mut app = app();
    app.settings.service_url = SERVICE.into();
    app.settings.session_token = TOKEN.into();
    app.launch();
    let _ = app.api_tx.send(ApiOutcome::Me(Ok(account())));
    let _ = app.api_tx.send(ApiOutcome::Servers(Ok(servers.to_vec())));
    app.pump_events();
    app
}

/// Открывает сервер настоящим путём машины: клик по строке, ответ сервиса — лобби.
/// Сведения в ответе — по клику: имя и идентификатор от clicked сервера, комнаты и
/// состав — как в `server_info`.
pub(super) fn open_server(app: &mut App, server: &ServerBrief) {
    app.handle_servers_action(ServersAction::Enter(server.clone()));
    let info = accounts::ServerInfo {
        server: server.clone(),
        ..server_info()
    };
    let _ = app.api_tx.send(ApiOutcome::View {
        server: server.id.clone(),
        result: Ok(info),
    });
    app.pump_events();
}

/// Приложение в лобби «Штаба»: сервер открыт через машину, а не собран вручную.
pub(super) fn app_in_lobby() -> App {
    let mut app = signed_in(&[shtab()]);
    open_server(&mut app, &shtab());
    app
}

pub(super) fn me() -> ParticipantRow {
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

pub(super) fn other(identity: &str, name: &str, screen_on: bool) -> ParticipantRow {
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
pub(super) fn participants(anna_shares: bool) -> Vec<ParticipantRow> {
    vec![me(), other("a", "Анна", anna_shares), other("b", "Борис", false)]
}
