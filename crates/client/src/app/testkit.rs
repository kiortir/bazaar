//! Общие фикстуры тестов окна (`tests.rs`, `scenarios.rs`): конструкторы
//! состояний и константы. Один источник — дрейф между модулями исключён
//! (спека 2026-11-28, раздел 5).
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use kiotalk_core::settings::RememberedServer;

use super::*;
use crate::api::{RoomInfo, ServerBrief};
use crate::session::ParticipantRow;

pub(super) static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(super) const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";
pub(super) const SERVICE: &str = "https://<service-domain>";
/// Секрет ссылки-образца: совпадает с хвостом `URL` (снято в У6 — разбор выключен).
pub(super) const SECRET: &str = "Ab3xYzQwEr12Cd5LmNo9Pq";

/// Свой файл настроек на тест: окно сохраняет в него список серверов.
pub(super) fn settings_path() -> PathBuf {
    let unique = format!(
        "kiotalk-app-{}-{}.toml",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    std::env::temp_dir().join(unique)
}

/// Ссылка-заглушка (спека У2, раздел 7): строится напрямую — разбор выключен,
/// адрес сервиса и секрет берутся из образцов `SERVICE`/`SECRET`.
pub(super) fn link() -> Link {
    Link {
        base: SERVICE.into(),
        secret: SECRET.into(),
    }
}

/// Запомненный сервер из тестовой ссылки: для действий «Enter» и «Forget».
pub(super) fn remembered() -> RememberedServer {
    RememberedServer {
        id: "Ab3xYzQwEr12".into(),
        name: "Штаб".into(),
        url: URL.into(),
    }
}

pub(super) fn room() -> RoomInfo {
    RoomInfo {
        id: "default".into(),
        name: "Default".into(),
    }
}

pub(super) fn server() -> ServerInfo {
    ServerInfo {
        server: ServerBrief {
            id: "Ab3xYzQwEr12".into(),
            name: "Штаб".into(),
        },
        rooms: vec![room()],
    }
}

/// Приложение без чтения настроек пользователя. Runtime `current_thread`: задачи
/// проверок (запуск, «Повторить», опрос) стоят в очереди, пока тест не прогонит
/// runtime, — сеть в тестах не трогается. `LobbyAudio::start` требует tokio-контекст:
/// лобби строится под `rt.enter()`.
pub(super) fn app() -> App {
    let (tx, rx) = mpsc::unbounded_channel();
    let (participants_tx, participants_rx) = mpsc::unbounded_channel();
    let (created_tx, created_rx) = mpsc::unbounded_channel();
    App {
        rt: Some(tokio::runtime::Builder::new_current_thread().build().unwrap()),
        ctx: egui::Context::default(),
        media: RoomMedia::default(),
        question: None,
        tx,
        rx,
        participants_tx,
        participants_rx,
        created_tx,
        created_rx,
        commands: None,
        settings: Settings::default(),
        settings_path: settings_path(),
        screen: Screen::Servers(Servers::default()),
        connect: None,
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

/// Приложение на запуске с одним запомненным сервером: экран показывает честный
/// статус «вход по ссылке выключен» (спека У2, раздел 7), сеть не трогается.
/// Имя в списке — прежнее: обновится по ответу сервиса с У6.
pub(super) fn app_at_launch() -> App {
    let mut app = app();
    app.settings.servers = vec![RememberedServer {
        id: "Ab3xYzQwEr12".into(),
        name: "Старое имя".into(),
        url: URL.into(),
    }];
    app.launch();
    app
}

/// Приложение в лобби «Штаба». Тракт микрофона не стартуется (`microphone_on: false`):
/// тесты не занимают настоящий микрофон, платформенного аудио достаточно.
pub(super) fn app_in_lobby() -> App {
    let mut app = app();
    let audio = {
        let _guard = app.rt().enter();
        LobbyAudio::start(false, false, None)
    };
    app.screen = Screen::Server(ServerState {
        link: link(),
        info: server(),
        view: ServerView::Lobby(Lobby::new("Штаб".into(), room(), audio, "Дима".into())),
    });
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
