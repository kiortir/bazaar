//! Общие фикстуры тестов окна (`tests.rs`, `scenarios.rs`): конструкторы
//! состояний и константы. Один источник — дрейф между модулями исключён
//! (спека 2026-11-28, раздел 5).
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use super::*;
use crate::api::{Account, Member, RoomInfo, RoomMember, ServerBrief, ServerInfo};
use crate::session::ParticipantRow;
use crate::ui::screens::login::Login;
use crate::ui::screens::servers::{Servers, ServersAction};

pub(super) static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(super) const SERVICE: &str = "https://service.example";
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
pub(super) fn server_info() -> ServerInfo {
    ServerInfo {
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
        profile: None,
        password_window: PasswordWindow::None,
        pending: None,
        leave_ask: None,
        forced_sign_out: false,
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
        sharing_generation: 0,
        update: UpdateUi::Idle,
    }
}

/// Приложение на запуске без токена: «Вход» с пустыми полями (адрес — из настроек).
pub(super) fn app_at_launch() -> App {
    let mut app = app();
    app.launch();
    app
}

/// Приложение вошедшего: токен в конфиге, проверка `/api/me` прошла (учётная запись
/// известна), список серверов получен и показан в порядке привычки — при пустой
/// привычке фикстуры это порядок сервиса (Р10), то состояние, из которого кликают по
/// строке. Вход и открытие — через инъекцию исходов, как в сценариях.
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
    let info = ServerInfo {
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

/// Приложение в лобби «Штаба» без задач в очереди runtime: вход и список инъекцией,
/// как в `signed_in`, но `launch` не звался — фоновой проверки `/api/me` нет. Нужен
/// тестам, которые прогоняют runtime (`block_on`) ради ответа покидания или фонового
/// logout: иначе устаревшая проверка запуска ушла бы настоящим запросом на сервис.
pub(super) fn lobby_without_pending_requests() -> App {
    let mut app = app();
    app.settings.service_url = SERVICE.into();
    app.settings.session_token = TOKEN.into();
    app.screen = Screen::Servers(Servers::default());
    let _ = app.api_tx.send(ApiOutcome::Me(Ok(account())));
    let _ = app.api_tx.send(ApiOutcome::Servers(Ok(vec![shtab()])));
    app.pump_events();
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

/// Сервер на один запрос: отвечает `status` с телом `body` и отдаёт текст запроса.
/// Петля обратного адреса — как в тестах `api`: настоящего сервиса нет, наружу тест не ходит.
pub(super) fn serve_once(status: &str, body: &str) -> (String, std::sync::mpsc::Receiver<String>) {
    use std::{io::Write, net::TcpListener};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    let (status, body) = (status.to_string(), body.to_string());
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let head = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        tx.send(request).unwrap();
    });
    (base, rx)
}

/// Читает запрос до конца тела (заголовок и тело могут прийти разными пакетами).
fn read_request(stream: &mut std::net::TcpStream) -> String {
    use std::io::Read;

    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).unwrap();
        assert!(read > 0, "клиент закрыл соединение до конца запроса");
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(head_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&bytes[..head_end]).to_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |value| value.trim().parse::<usize>().unwrap());
            if bytes.len() >= head_end + 4 + length {
                return String::from_utf8_lossy(&bytes).into_owned();
            }
        }
    }
}
