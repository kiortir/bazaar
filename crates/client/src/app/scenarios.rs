//! Сценарии сквозной приёмки автомата окна (OW-5): цепочки «вход → отказ → показ →
//! запись → выход» на синтетических `UiEvent`, без сервера и Docker (спека
//! 2026-11-28). Юнит-тесты `tests.rs` проверяют отдельные переходы; здесь — склейка
//! и команды, ушедшие в сессию. Сеть не трогается: задачи сессии на
//! `current_thread`-runtime не прокручиваются (conventions §5).
use std::time::Instant;

use super::testkit::{app_at_launch, lookup, participants, server};
use super::*;
use crate::session::Sharing;
use crate::ui::screens::lobby::LobbyAction;
use crate::ui::screens::room::RoomAction;

/// Микрофон, который сценарии выбирают в лобби: настоящий путь «действие лобби →
/// `choice` → сессия». Тракт в лобби не стартует, генератор кадров не нужен.
const SYNTHETIC_MIC: &str = "synthetic:sine-440";

/// Событие сессии в окно и кадр помпы — как окно делает каждый кадр.
fn feed(app: &mut App, event: UiEvent) {
    let _ = app.tx.send(event);
    app.pump_events();
}

/// Подмена канала команд: всё, что окно шлёт сессии дальше, осушает `drain`.
/// Звать сразу после `join_room` и до первого события: `room_connected` шлёт
/// выбор устройств в ответ на `Connected` (спека, раздел 5).
fn capture_commands(app: &mut App) -> mpsc::UnboundedReceiver<SessionCommand> {
    let (tx, rx) = mpsc::unbounded_channel();
    app.commands = Some(tx);
    rx
}

/// Настоящий вход: `join_room`, подмена канала, `Connected`. Приёмник команд
/// возвращается для `drain`.
fn join(app: &mut App) -> mpsc::UnboundedReceiver<SessionCommand> {
    app.join_room();
    let rx = capture_commands(app);
    feed(
        app,
        UiEvent::Connected {
            room: "Default".to_string(),
        },
    );
    rx
}

/// Команды, ушедшие в сессию с последнего осушения.
fn drain(rx: &mut mpsc::UnboundedReceiver<SessionCommand>) -> Vec<SessionCommand> {
    let mut sent = Vec::new();
    while let Ok(command) = rx.try_recv() {
        sent.push(command);
    }
    sent
}

/// Ответ проверки ссылки при запуске: лобби открывается.
fn lookup_ok(app: &mut App, info: ServerInfo) {
    let outcome = lookup(app, Ok(info));
    let _ = app.lookup_tx.send(outcome);
    app.pump_events();
}

/// Выбор микрофона в лобби — тем же действием, что и селект экрана.
fn select_microphone(app: &mut App) {
    app.handle_lobby_action(LobbyAction::SelectMicrophone(Some(SYNTHETIC_MIC.into())));
}

#[test]
fn enter_server_join_room_leave_and_rejoin() {
    let mut app = app_at_launch();
    lookup_ok(&mut app, server());
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Lobby(_),
                ..
            })
        ),
        "сервер признан — лобби открыто"
    );

    // Выбор микрофона в лобби: доходит до сессии через `choice` при входе.
    select_microphone(&mut app);

    // Вход: настоящая цепочка join_room → Connected; канал команд перехвачен.
    let mut rx = join(&mut app);
    assert_eq!(app.session_seq, 1, "первая встреча — первый номер");
    assert!(app.commands.is_some(), "сессия первой встречи запущена");
    assert_eq!(app.room_view().expect("комната открыта").sharing, Sharing::Idle);
    assert_eq!(
        drain(&mut rx),
        vec![SessionCommand::SelectMicrophone(SYNTHETIC_MIC.into())],
        "выбор лобби применён к сессии сразу после `Connected`"
    );

    // Список участников: своя строка первая.
    feed(&mut app, UiEvent::Participants(participants(false)));
    let rows = app.room_view().unwrap().participants.clone();
    assert!(rows.first().is_some_and(|row| row.is_self), "своя строка первая");

    // «Выйти»: лобби открывается сразу, не дожидаясь сети (8.8).
    app.handle_room_action(RoomAction::Leave);
    assert!(matches!(
        app.screen,
        Screen::Server(ServerState {
            view: ServerView::Lobby(_),
            ..
        })
    ));
    assert_eq!(drain(&mut rx), vec![SessionCommand::Leave]);

    // Свой выход: конец встречи закрывает канал; заметок и тостов нет.
    feed(
        &mut app,
        UiEvent::Left {
            notice: String::new(),
            session: 1,
        },
    );
    assert!(app.commands.is_none(), "канал первой встречи закрыт");
    assert!(app.toasts.texts(Instant::now()).is_empty(), "свой выход — без тоста");
    let Screen::Server(state) = &app.screen else {
        panic!("сервер открыт")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("лобби открыто")
    };
    assert!(lobby.exit_notice.is_none(), "свой выход — без заметки");

    // Повторный вход: новая встреча со своим номером и свежим каналом.
    let mut rx = join(&mut app);
    assert_eq!(app.session_seq, 2, "вторая встреча — второй номер");
    assert_eq!(
        drain(&mut rx),
        vec![SessionCommand::SelectMicrophone(SYNTHETIC_MIC.into())],
        "выбор устройств живёт между встречами (решение 10)"
    );

    // Поздний конец первой встречи вторую не трогает: номер чужой.
    feed(
        &mut app,
        UiEvent::Left {
            notice: "Запись остановлена с ошибкой: тик".to_string(),
            session: 1,
        },
    );
    assert!(app.commands.is_some(), "канал второй встречи жив");
    assert!(app.room_view().is_some(), "комната открыта");
    assert!(app.toasts.texts(Instant::now()).is_empty(), "чужой конец — без тоста");
}
