//! Сценарии сквозной приёмки автомата окна (OW-5): цепочки «вход → отказ → показ →
//! запись → выход» на синтетических `UiEvent`, без сервера и Docker (спека
//! 2026-11-28). Юнит-тесты `tests.rs` проверяют отдельные переходы; здесь — склейка
//! и команды, ушедшие в сессию. Вход и открытие сервера — через инъекцию исходов
//! (`ApiOutcome`): настоящая машина, сеть не трогается. Задачи сессии на
//! `current_thread`-runtime не прокручиваются (conventions §5).
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::testkit::{SERVER_ID, app_in_lobby, open_server, participants, shtab, signed_in};
use super::*;
use crate::session::JoinError;
use crate::session::Sharing;
use crate::share::capture::{CaptureKind, CaptureTarget};
use crate::ui::screens::leave_ask::LeaveAsk;
use crate::ui::screens::lobby::LobbyAction;
use crate::ui::screens::room::RoomAction;
use crate::ui::screens::room::dialogs::ExitQuestion;
use crate::ui::screens::room::pickers::Picker;
use crate::ui::screens::servers::ServersStatus;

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

/// Выбор микрофона в лобби — тем же действием, что и селект экрана.
fn select_microphone(app: &mut App) {
    app.handle_lobby_action(LobbyAction::SelectMicrophone(Some(SYNTHETIC_MIC.into())));
}

/// Запись включена: команда, которую окно шлёт после выбора папки в системном
/// диалоге (`rfd` в сценарии не герметичен — спека, раздел 6), и событие записи
/// от сессии.
fn start_recording(app: &mut App, folder: &Path) {
    app.send_command(SessionCommand::StartRecording {
        parent: folder.to_path_buf(),
    });
    feed(
        app,
        UiEvent::Recording(RecordingState::Active {
            folder: folder.to_path_buf(),
            started_at: Instant::now(),
        }),
    );
}

#[test]
fn enter_server_join_room_leave_and_rejoin() {
    // Вход в систему и список — инъекцией исходов (`signed_in`); открытие сервера —
    // настоящим путём машины: клик по строке, ответ сервиса — лобби.
    let mut app = signed_in(&[shtab()]);
    open_server(&mut app, &shtab());
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Lobby(_),
                ..
            })
        ),
        "сервер признан сервисом — лобби открыто"
    );
    assert_eq!(app.settings.servers, [SERVER_ID], "открытый сервер поднят в порядке");
    let Screen::Server(state) = &app.screen else {
        panic!("сервер открыт")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("лобби открыто")
    };
    assert_eq!(lobby.room.id, "default", "комната — из ответа сервиса");
    assert_eq!(lobby.members.len(), 2, "состав — из ответа сервиса");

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
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Lobby(_),
                ..
            })
        ),
        "лобби открывается сразу, не дожидаясь сети (8.8)"
    );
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

#[test]
fn join_failure_recovers_with_retry() {
    let mut app = app_in_lobby();
    app.join_room();
    capture_commands(&mut app);
    assert_eq!(app.session_seq, 1, "первая попытка — первый номер");

    // Сессия не подключилась (сеть): лобби показывает отказ и готово к повтору.
    feed(
        &mut app,
        UiEvent::JoinFailed {
            error: JoinError::Unavailable,
            session: 1,
        },
    );
    let Screen::Server(state) = &mut app.screen else {
        panic!("сервер открыт")
    };
    let ServerView::Lobby(lobby) = &mut state.view else {
        panic!("лобби открыто")
    };
    assert!(!lobby.joining, "вход сброшен");
    assert_eq!(lobby.join_error, Some(JoinError::Unavailable));
    assert!(
        lobby.audio.is_some(),
        "тракт лобби пересобран поверх того же платформенного аудио"
    );
    assert!(lobby.poll.due(Instant::now()), "опрос перезапущен с начала расписания");

    // Повторный вход: новая встреча со своим номером и свежим каналом.
    let mut rx = join(&mut app);
    assert_eq!(app.session_seq, 2, "новая попытка — новый номер встречи");
    assert!(app.room_view().is_some(), "после повтора — комната");
    assert_eq!(
        drain(&mut rx),
        vec![] as Vec<SessionCommand>,
        "выбор устройств пуст — применять к сессии нечего"
    );
}

fn confirm_share(app: &mut App, monitor: &CaptureTarget) {
    let view = app.room_view().unwrap();
    view.picker.choose(monitor);
    let target = view.picker.confirm().expect("источник выбран");
    app.start_share(target);
}

#[test]
fn screen_share_starts_stops_and_survives_failure() {
    let mut app = app_in_lobby();
    let mut rx = join(&mut app);
    let session = app.session_seq;
    let monitor = CaptureTarget {
        kind: CaptureKind::Screen,
        id: 1,
        label: "Монитор 1".to_string(),
    };

    // «Показать экран»: список собирается, команда уходит сессии.
    app.handle_room_action(RoomAction::PickScreenSource);
    assert_eq!(drain(&mut rx), vec![SessionCommand::ListCaptureSources]);
    assert_eq!(app.room_view().unwrap().picker.state, Picker::Loading);

    // Список пришёл: мониторы и окна в диалоге.
    feed(&mut app, UiEvent::CaptureSources(Ok(vec![monitor.clone()])));
    assert_eq!(
        app.room_view().unwrap().picker.state,
        Picker::Listed {
            sources: vec![monitor.clone()],
            chosen: None,
            error: None,
        }
    );

    // «Показывать»: выбор и подтверждение — как это делает `ui()` через `show_what_to_show`.
    confirm_share(&mut app, &monitor);
    assert_eq!(app.room_view().unwrap().sharing, Sharing::Starting);
    assert_eq!(
        drain(&mut rx),
        vec![SessionCommand::StartScreenShare {
            target: monitor.clone()
        }]
    );

    // Сессия опубликовала захват: окно показывает «идёт показ» с названием источника.
    feed(
        &mut app,
        UiEvent::Sharing {
            session,
            state: Sharing::Active("Монитор 1".to_string()),
            generation: 1,
        },
    );
    assert_eq!(
        app.room_view().unwrap().sharing,
        Sharing::Active("Монитор 1".to_string())
    );

    // «Остановить»: команда уходит, сессия снимает состояние.
    app.handle_room_action(RoomAction::StopScreenShare);
    assert_eq!(drain(&mut rx), vec![SessionCommand::StopScreenShare]);
    feed(
        &mut app,
        UiEvent::Sharing {
            session,
            state: Sharing::Idle,
            generation: 1,
        },
    );
    assert_eq!(app.room_view().unwrap().sharing, Sharing::Idle);

    // Повторная попытка: список снова собирается, показ снова запускается.
    app.handle_room_action(RoomAction::PickScreenSource);
    assert_eq!(drain(&mut rx), vec![SessionCommand::ListCaptureSources]);
    feed(&mut app, UiEvent::CaptureSources(Ok(vec![monitor.clone()])));
    confirm_share(&mut app, &monitor);
    assert_eq!(
        drain(&mut rx),
        vec![SessionCommand::StartScreenShare {
            target: monitor.clone()
        }]
    );

    // Захват не начался: сессия сначала снимает «запускается», потом называет
    // причину — диалог открывается снова с прежним выбором и причиной.
    feed(
        &mut app,
        UiEvent::Sharing {
            session,
            state: Sharing::Idle,
            generation: 2,
        },
    );
    feed(
        &mut app,
        UiEvent::ShareFailed {
            session,
            generation: 2,
            reason: "захватчик не смог начать захват".to_string(),
        },
    );
    let view = app.room_view().unwrap();
    assert_eq!(view.sharing, Sharing::Idle);
    assert!(
        matches!(
            &view.picker.state,
            Picker::Listed {
                error: Some(reason),
                chosen: Some(chosen),
                ..
            } if reason == "захватчик не смог начать захват" && *chosen == monitor
        ),
        "диалог открыт снова с причиной и прежним выбором"
    );
    assert_eq!(
        drain(&mut rx),
        vec![] as Vec<SessionCommand>,
        "на отказ сессия команда не шлёт"
    );
}

#[test]
fn recording_exit_asks_and_closes_after_left() {
    let mut app = app_in_lobby();
    let mut rx = join(&mut app);
    let folder = PathBuf::from("C:/Записи/встреча");

    // Запись включена: команда (как после выбора папки) и событие от сессии.
    start_recording(&mut app, &folder);
    assert_eq!(
        drain(&mut rx),
        vec![SessionCommand::StartRecording { parent: folder.clone() }]
    );
    assert!(matches!(
        app.room_view().unwrap().recording,
        RecordingState::Active { .. }
    ));

    // «Выйти» при записи: сначала вопрос, команды нет.
    app.handle_room_action(RoomAction::Leave);
    assert_eq!(app.question, Some(ExitQuestion::LeaveRoom));
    assert_eq!(
        drain(&mut rx),
        vec![] as Vec<SessionCommand>,
        "запись нельзя оборвать молча (6.5)"
    );

    // «Отмена»: вопрос закрыт, запись и встреча живы.
    app.answer_exit(false);
    assert_eq!(app.question, None);
    assert!(app.room_view().is_some());
    assert!(matches!(
        app.room_view().unwrap().recording,
        RecordingState::Active { .. }
    ));
    assert_eq!(drain(&mut rx), vec![] as Vec<SessionCommand>);

    // Подтверждение: «Выйти» уходит, лобби открывается сразу.
    app.handle_room_action(RoomAction::Leave);
    app.answer_exit(true);
    assert_eq!(drain(&mut rx), vec![SessionCommand::Leave]);
    assert!(matches!(
        app.screen,
        Screen::Server(ServerState {
            view: ServerView::Lobby(_),
            ..
        })
    ));

    // Сессия закрыла запись и отчиталась папкой — тост приходит уже в лобби (решение 23).
    feed(
        &mut app,
        UiEvent::NoticeFolder {
            text: "Запись остановлена. Файлы: C:/Записи/встреча".to_string(),
            folder: folder.clone(),
        },
    );
    assert!(
        app.toasts
            .texts(Instant::now())
            .contains(&"Запись остановлена. Файлы: C:/Записи/встреча")
    );

    // Конец встречи закрывает канал; свой выход — новых тостов не добавляет.
    let toasts_before = app.toasts.texts(Instant::now()).len();
    feed(
        &mut app,
        UiEvent::Left {
            notice: String::new(),
            session: 1,
        },
    );
    assert!(app.commands.is_none(), "канал встречи закрыт");
    assert_eq!(
        app.toasts.texts(Instant::now()).len(),
        toasts_before,
        "свой выход — без новых тостов"
    );
    let Screen::Server(state) = &app.screen else {
        panic!("сервер открыт")
    };
    let ServerView::Lobby(lobby) = &state.view else {
        panic!("лобби открыто")
    };
    assert!(lobby.exit_notice.is_none());
}

/// «К серверам» из комнаты при записи — тот же вопрос о выходе (решение 11); после
/// подтверждения встреча закрывается (Р16), и на конец встречи открывается «Ваши
/// серверы» с последним списком.
#[test]
fn to_servers_from_room_asks_while_recording() {
    let mut app = app_in_lobby();
    let mut rx = join(&mut app);
    start_recording(&mut app, &PathBuf::from("C:/Записи/встреча"));
    drain(&mut rx); // команда записи учтена; дальше интересен только выход

    // «К серверам» при записи: сначала вопрос.
    app.handle_room_action(RoomAction::ToServers);
    assert_eq!(app.question, Some(ExitQuestion::ToServers));
    assert!(app.room_view().is_some(), "вопрос открыт — комната ещё жива");

    // «Отмена»: всё живо.
    app.answer_exit(false);
    assert_eq!(app.question, None);
    assert!(app.room_view().is_some());

    // Подтверждение: встреча закрывается, намерение ждёт конца встречи (Р16).
    app.handle_room_action(RoomAction::ToServers);
    app.answer_exit(true);
    assert_eq!(app.pending, Some(PendingLeave::ToServers));
    assert!(app.room_view().is_some(), "встреча закрывается прежде перехода");
    assert_eq!(drain(&mut rx), vec![SessionCommand::Leave]);

    // Конец встречи исполняет намерение: «Ваши серверы» с последним списком.
    feed(
        &mut app,
        UiEvent::Left {
            notice: String::new(),
            session: 1,
        },
    );
    let Screen::Servers(servers) = &app.screen else {
        panic!("сервер закрыт — экран «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Ready, "список показан сразу, без сети");
    assert_eq!(servers.list, [shtab()], "состав сохраняется");
    assert!(app.commands.is_none(), "канал встречи брошен");
}

/// «Покинуть сервер» из комнаты при записи (Р16, поправка ревью): пункт меню сразу
/// открывает подтверждение (У5 5.6), после него — существующий вопрос о записи, и на
/// конец встречи лобби открывается вместе с запросом покидания.
#[test]
fn leave_server_from_room_asks_while_recording() {
    let mut app = app_in_lobby();
    let mut rx = join(&mut app);
    start_recording(&mut app, &PathBuf::from("C:/Записи/встреча"));
    drain(&mut rx); // команда записи учтена; дальше интересен только выход

    // Пункт меню открывает подтверждение покидания, а не вопрос записи.
    app.handle_room_action(RoomAction::LeaveServer);
    assert_eq!(
        app.leave_ask,
        Some(LeaveAsk {
            server: "Штаб".into()
        })
    );
    assert_eq!(app.question, None);
    assert_eq!(drain(&mut rx), vec![] as Vec<SessionCommand>);

    // «Отмена»: всё живо, ничего не уходит.
    app.answer_pending(false);
    assert_eq!(app.leave_ask, None);
    assert_eq!(app.pending, None);
    assert_eq!(drain(&mut rx), vec![] as Vec<SessionCommand>);

    // Подтверждение покидания: при записи — сначала существующий вопрос о записи.
    app.handle_room_action(RoomAction::LeaveServer);
    app.answer_pending(true);
    assert_eq!(app.leave_ask, None, "диалог закрыт");
    assert_eq!(app.question, Some(ExitQuestion::LeaveServer));
    assert!(app.room_view().is_some(), "вопрос записи открыт — комната ещё жива");

    // «Отмена» вопроса записи: покидание снято целиком.
    app.answer_exit(false);
    assert_eq!(app.question, None);
    assert_eq!(app.pending, None);
    assert_eq!(drain(&mut rx), vec![] as Vec<SessionCommand>);

    // Подтверждение вопроса записи: встреча закрывается, намерение ждёт конца встречи.
    app.handle_room_action(RoomAction::LeaveServer);
    app.answer_pending(true);
    app.answer_exit(true);
    assert_eq!(app.pending, Some(PendingLeave::LeaveServer));
    assert!(app.room_view().is_some(), "встреча закрывается прежде удаления");
    assert_eq!(drain(&mut rx), vec![SessionCommand::Leave]);

    // Конец встречи исполняет намерение: лобби того же сервера, удаление в полёте.
    feed(
        &mut app,
        UiEvent::Left {
            notice: String::new(),
            session: 1,
        },
    );
    assert!(
        matches!(
            app.screen,
            Screen::Server(ServerState {
                view: ServerView::Lobby(_),
                ..
            })
        ),
        "после конца встречи открыто лобби, пока удаление идёт фоном"
    );
    assert_eq!(app.pending, None);
    assert!(app.commands.is_none(), "канал встречи брошен");
    // Ответ покидания (успех) — «Ваши серверы» с перечитыванием списка.
    let _ = app.api_tx.send(ApiOutcome::Leave {
        server: SERVER_ID.to_string(),
        result: Ok(()),
    });
    app.pump_events();
    let Screen::Servers(servers) = &app.screen else {
        panic!("после покидания — экран «Ваши серверы»")
    };
    assert_eq!(servers.status, ServersStatus::Loading, "список перечитывается");
    assert!(
        !app.settings.servers.contains(&SERVER_ID.to_string()),
        "порядок почищен"
    );
}
