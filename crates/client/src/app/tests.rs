//! Тесты машины состояний окна: события сессии, действия экранов, закрытие.
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use super::testkit::{
    SERVICE, URL, app, app_at_launch, app_in_lobby, lookup, me, participants, room, server, settings_path,
};
use super::*;
use crate::api::{ApiParticipant, ServerBrief};
use crate::session::{self, JoinError, Sharing};
use crate::share::capture::{CaptureKind, CaptureTarget};
use crate::ui::screens::connect::check::LinkCheck;
use crate::ui::screens::connect::{Connect, ConnectAction, CreateServer};
use crate::ui::screens::lobby::LobbyAction;
use crate::ui::screens::room::RoomAction;
use crate::ui::screens::room::dialogs::ExitQuestion;
use crate::ui::screens::room::pickers::Picker;
use crate::ui::screens::servers::{ServersAction, Status};
use kiotalk_core::settings::RememberedServer;
use std::sync::Arc;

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

#[test]
fn launch_with_servers_checks_the_first_one_and_opens_the_lobby() {
    let mut app = app_at_launch();
    assert!(
        matches!(app.screen, Screen::Servers(_)),
        "запуск с серверами — «Ваши серверы» с проверкой"
    );
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert_eq!(servers.status, Status::Checking, "первый сервер проверяется сразу");
    let _ = app.lookup_tx.send(lookup(&app, Ok(server())));
    app.pump_events();
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    assert_eq!(
        state.info.server.name, "Штаб",
        "имя в списке обновилось по ответу сервиса"
    );
    assert!(matches!(state.view, ServerView::Lobby(_)));
    assert!(
        app.settings.servers.first().map(|s| s.id.as_str()) == Some("Ab3xYzQwEr12"),
        "сервер запомнен"
    );
}

#[test]
fn launch_with_a_dead_link_shows_the_status_line() {
    let mut app = app_at_launch();
    let _ = app.lookup_tx.send(lookup(&app, Err(ApiError::InvalidLink)));
    app.pump_events();
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert!(matches!(
        servers.status,
        Status::Failed {
            error: ApiError::InvalidLink,
            ..
        }
    ));
}

#[test]
fn remembered_server_with_an_unreadable_url_shows_the_status_line() {
    // Ссылку в списке пишет сам клиент — она всегда читается; испорченный вручную
    // файл настроек показывает тот же отказ, что и сервис: проверять нечего.
    let mut app = app();
    app.settings.servers = vec![RememberedServer {
        id: "x".into(),
        name: "Штаб".into(),
        url: "не ссылка".into(),
    }];
    app.launch();
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert!(matches!(
        servers.status,
        Status::Failed {
            error: ApiError::InvalidLink,
            ..
        }
    ));
    assert!(app.pending_link.is_none(), "нечитаемую ссылку в проверку не берут");
}

#[test]
fn checked_link_remembers_the_server_and_hands_the_room_to_the_session() {
    let path = settings_path();
    assert!(
        path.starts_with(std::env::temp_dir()),
        "настройки теста — только во временном каталоге"
    );
    let mut app = app_at_launch();
    app.settings_path = path.clone();
    let _ = app.lookup_tx.send(lookup(&app, Ok(server())));
    app.pump_events();
    let remembered = RememberedServer {
        id: "Ab3xYzQwEr12".into(),
        name: "Штаб".into(),
        url: URL.into(),
    };
    assert_eq!(
        app.settings.servers,
        vec![remembered.clone()],
        "сервер остаётся первым в списке"
    );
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
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert!(lobby.joining, "лобби показывает, что вход идёт");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn failed_link_check_returns_to_the_servers_screen_with_the_spec_text() {
    let mut app = app_at_launch();
    let _ = app.lookup_tx.send(lookup(&app, Err(ApiError::InvalidLink)));
    app.pump_events();
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    let Status::Failed { link, error } = &servers.status else {
        panic!("ожидается строка состояния")
    };
    assert_eq!(*error, ApiError::InvalidLink);
    assert_eq!(error.text(), "Ссылка неверна. Попросите её у участников сервера.");
    assert_eq!(link.url(), URL, "«Повторить» знает, какую ссылку проверять");

    // Недоступный сервер отвечает с «Повторить»: она запускает проверку заново.
    let mut app = app_at_launch();
    let _ = app.lookup_tx.send(lookup(&app, Err(ApiError::ServerUnavailable)));
    app.pump_events();
    app.handle_servers_action(ServersAction::Retry);
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert_eq!(
        servers.status,
        Status::Checking,
        "«Повторить» запускает проверку заново"
    );
    assert_eq!(app.pending_link().unwrap().url(), URL);
}

#[test]
fn server_without_rooms_is_an_unreadable_answer() {
    let mut app = app_at_launch();
    let mut empty = server();
    empty.rooms.clear();
    let _ = app.lookup_tx.send(lookup(&app, Ok(empty)));
    app.pump_events();
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    let Status::Failed { error, .. } = &servers.status else {
        panic!("ожидается строка состояния")
    };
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
    let Screen::Server(state) = &mut app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &mut state.view else {
        panic!("ожидается лобби")
    };
    assert!(lobby.poll.due(now), "первый опрос сразу");
    // (запрос уходит из `logic`; здесь — сам факт остановки при выходе)
    app.exit_server();
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert_eq!(servers.status, Status::None);
    // Сессия не запущена: опрос был единственной активностью.
    assert!(app.commands.is_none());
}

#[test]
fn lobby_poll_answer_updates_the_participants_or_leaves_the_server() {
    let mut app = app_in_lobby();
    let rows = vec![ApiParticipant {
        identity: "a".into(),
        name: "Анна".into(),
        microphone_on: true,
        screen_on: false,
    }];
    let _ = app.participants_tx.send(ParticipantsOutcome {
        room_id: "default".into(),
        result: Ok(rows),
    });
    app.pump_events();
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert_eq!(lobby.participants.len(), 1, "список комнаты обновлён");
    // Ответ про другую комнату (лобби уже другое) не применяется.
    let _ = app.participants_tx.send(ParticipantsOutcome {
        room_id: "другая".into(),
        result: Ok(Vec::new()),
    });
    app.pump_events();
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert_eq!(lobby.participants.len(), 1);
    // Ссылку сервис больше не знает: лобби уводит на «Ваши серверы» со строкой.
    let _ = app.participants_tx.send(ParticipantsOutcome {
        room_id: "default".into(),
        result: Err(ApiError::InvalidLink),
    });
    app.pump_events();
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert!(matches!(
        servers.status,
        Status::Failed {
            error: ApiError::InvalidLink,
            ..
        }
    ));
}

#[test]
fn join_failure_routes_by_kind() {
    let mut app = app_in_lobby();
    app.join_room(); // starting session: commands is Some
    let _ = app.tx.send(UiEvent::JoinFailed {
        error: JoinError::Unavailable,
        session: 1,
    });
    app.pump_events();
    let Screen::Server(state) = &app.screen else {
        panic!("остаёмся на сервере")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert_eq!(lobby.join_error, Some(JoinError::Unavailable));
    assert!(!lobby.joining);

    let mut app = app_in_lobby();
    app.join_room();
    let _ = app.tx.send(UiEvent::JoinFailed {
        error: JoinError::InvalidLink,
        session: 1,
    });
    app.pump_events();
    let Screen::Servers(servers) = &app.screen else {
        panic!("403 ведёт на «Ваши серверы»")
    };
    assert!(matches!(
        servers.status,
        Status::Failed {
            error: ApiError::InvalidLink,
            ..
        }
    ));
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
        panic!("лобби открыто");
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("лобби, не экран входа");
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
fn leaving_the_server_with_a_recording_asks_the_same_question() {
    let mut app = app_in_room();
    app.settings.servers = vec![RememberedServer {
        id: "Ab3xYzQwEr12".into(),
        name: "Штаб".into(),
        url: URL.into(),
    }];
    start_recording(&mut app);
    app.handle_room_action(RoomAction::ExitServer);
    assert_eq!(app.question, Some(ExitQuestion::LeaveServer));
    assert!(matches!(app.screen, Screen::Server(_)), "до ответа всё на месте");
    app.answer_exit(true);
    assert!(
        matches!(app.screen, Screen::Servers(_)),
        "«Выйти» завершает исходное действие — «Ваши серверы» (решение 11)"
    );
    assert_eq!(
        app.settings.servers.first().map(|s| s.name.as_str()),
        Some("Штаб"),
        "сервер остаётся в списке"
    );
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
    let _ = app.tx.send(UiEvent::Sharing(Sharing::Idle));
    let _ = app.tx.send(UiEvent::ShareFailed {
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

#[test]
fn copy_link_shows_the_toast() {
    let mut app = app_in_lobby();
    {
        let Screen::Server(state) = &mut app.screen else {
            panic!("ожидается сервер")
        };
        let ServerView::Lobby(lobby) = &mut state.view else {
            panic!("ожидается лобби")
        };
        lobby.chrome.menu_open = true;
    }
    app.handle_lobby_action(LobbyAction::CopyLink);
    assert!(app.toasts.texts(Instant::now()).contains(&"Ссылка скопирована"));
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert!(!lobby.chrome.menu_open, "меню сервера закрылось по клику пункта");
    // Буфер обмена проверяется живой приёмкой: без окна вставки нет.
}

#[test]
fn saved_name_lands_in_the_settings_and_shows_the_toast() {
    let mut app = app_in_lobby();
    app.handle_lobby_action(LobbyAction::SaveName("Дима".into()));
    assert_eq!(app.settings.name, "Дима");
    let Screen::Server(state) = &app.screen else {
        panic!("ожидается сервер")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("ожидается лобби")
    };
    assert_eq!(lobby.chrome.name_draft, None, "поповер имени закрылся");
    assert_eq!(
        lobby.user_name, "Дима",
        "строка пользователя показывает сохранённое имя"
    );
    assert!(
        app.toasts
            .texts(Instant::now())
            .contains(&"Имя изменено. Новое имя появится при следующем входе в комнату")
    );
}

#[test]
fn create_success_saves_the_secret_and_opens_the_lobby() {
    let mut app = app_in_connect();
    let secret = "organizer";
    let created = Created {
        server: ServerBrief {
            id: "Ab3xYzQwEr12".into(),
            name: "Штаб".into(),
        },
        rooms: vec![room()],
        url: URL.into(),
    };
    let _ = app.created_tx.send(Ok(created));
    app.pump_events();
    assert_eq!(app.settings.organizer_secret, secret);
    assert_eq!(
        app.settings.name, "Дима",
        "«Создать» сохраняет имя с экрана (решение 12)"
    );
    assert_eq!(
        app.settings.server_url, SERVICE,
        "адрес сервиса — из первого созданного"
    );
    assert!(matches!(
        app.screen,
        Screen::Server(ServerState {
            view: ServerView::Lobby(_),
            ..
        })
    ));
    assert_eq!(app.settings.servers.first().map(|s| s.name.as_str()), Some("Штаб"));
}

#[test]
fn create_does_not_save_an_empty_name() {
    let mut app = app_in_connect();
    let Screen::Connect(connect) = &mut app.screen else {
        panic!("ожидается «Добавить сервер»")
    };
    connect.name = "   ".into();
    app.settings.name = "Анна".into();
    let created = Created {
        server: ServerBrief {
            id: "Ab3xYzQwEr12".into(),
            name: "Штаб".into(),
        },
        rooms: vec![room()],
        url: URL.into(),
    };
    let _ = app.created_tx.send(Ok(created));
    app.pump_events();
    assert_eq!(app.settings.name, "Анна", "пустое имя после trim не сохраняется");
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Lobby(_),
                ..
            })
        ),
        "сервер открывается"
    );
}

#[test]
fn create_failure_lands_in_the_dialog() {
    let mut app = app_in_connect();
    let _ = app.created_tx.send(Err(ApiError::BadOrganizerSecret));
    app.pump_events();
    let Screen::Connect(connect) = &app.screen else {
        panic!("ожидается «Добавить сервер»")
    };
    let create = connect.create.as_ref().expect("диалог открыт");
    assert_eq!(
        create.failed,
        Some(ApiError::BadOrganizerSecret),
        "401 экран рисует под полем секрета"
    );

    let mut app = app_in_connect();
    let _ = app.created_tx.send(Err(ApiError::ServerUnavailable));
    app.pump_events();
    let Screen::Connect(connect) = &app.screen else {
        panic!("ожидается «Добавить сервер»")
    };
    let create = connect.create.as_ref().expect("диалог открыт");
    assert_eq!(
        create.failed,
        Some(ApiError::ServerUnavailable),
        "недоступен — над кнопками с «Повторить»"
    );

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
    let shapes = std::mem::take(&mut output.shapes);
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
        with_recording(RecordingState::Active {
            folder: PathBuf::from("C:/Записи"),
            started_at: Instant::now()
        })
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
    let target = CaptureTarget {
        kind: CaptureKind::Screen,
        id: 1,
        label: "Монитор 1".to_string(),
    };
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
    let _ = app.tx.send(UiEvent::Sharing(Sharing::Starting));
    let _ = app.tx.send(UiEvent::Sharing(Sharing::Idle));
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
fn forgetting_the_server_being_checked_ignores_the_late_answer() {
    let mut app = app_at_launch();
    let remembered = app.settings.servers[0].clone();
    let pending = app.pending_link().unwrap();
    // Проверка запуска ещё идёт, а пользователь уже забыл сервер.
    app.handle_servers_action(ServersAction::Forget(remembered.id.clone()));
    assert!(app.settings.servers.is_empty(), "сервер забыт");
    assert_eq!(app.pending_link(), None, "проверка снята");
    let Screen::Servers(servers) = &app.screen else {
        panic!("ожидается «Ваши серверы»")
    };
    assert_eq!(servers.status, Status::None, "строка состояния снята");
    // Поздний ответ не открывает лобби и не возвращает сервер в список.
    let _ = app.lookup_tx.send(LookupOutcome {
        link: pending,
        result: Ok(server()),
    });
    app.pump_events();
    assert!(matches!(app.screen, Screen::Servers(_)), "лобби не открылось");
    assert!(app.settings.servers.is_empty(), "сервер не вернулся в список");
}

#[test]
fn back_and_back_into_connect_keeps_the_typed_link() {
    let mut app = app();
    app.handle_servers_action(ServersAction::OpenConnect);
    let Screen::Connect(connect) = &mut app.screen else {
        panic!("ожидается «Добавить сервер»")
    };
    connect.link_text = URL.into();
    connect.name = "Дима".into();
    connect.check.on_edit(URL, Instant::now());
    app.handle_connect_action(ConnectAction::Back);
    app.handle_servers_action(ServersAction::OpenConnect);
    let Screen::Connect(connect) = &mut app.screen else {
        panic!("ожидается «Добавить сервер»")
    };
    assert_eq!(connect.link_text, URL, "введённая ссылка на месте");
    assert_eq!(connect.name, "Дима", "имя тоже сохранилось");
    // Проверка продолжается с того же места: созревшая ссылка уйдёт в запрос.
    let link = connect.check.due(Instant::now() + Duration::from_millis(400));
    assert_eq!(
        link.map(|l| l.url()),
        Some(URL.to_string()),
        "состояние проверки сохранено"
    );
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
    assert_eq!(app().desired_window(), entry, "вход — узкое окно без уменьшения");
    assert_eq!(
        app_in_connect().desired_window(),
        entry,
        "«Добавить сервер» — тоже вход"
    );
    assert_eq!(
        app_in_lobby().desired_window(),
        server,
        "сервер — широкое окно с минимумом"
    );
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
