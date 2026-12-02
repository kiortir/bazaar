//! Сценарий выхода с активными записью и показом (спека 2026-11-27-e2e, §7):
//! teardown закрывает запись до выхода (`NoticeFolder` с файлами), снимает показ
//! и доходит до `Left` в пределах тайм-аута — регресс зависания при выходе
//! (инцидент 2026-11-27).

// Сценарий приёмки: разворачивать ошибки — норма (conventions.md, раздел 11).
#![expect(
    clippy::expect_used,
    reason = "сценарий приёмки намеренно разворачивает ошибки на ожидаемом ходе стека"
)]

use std::time::Duration;

use kiotalk_client::session::{SessionCommand, UiEvent};
use kiotalk_client::share::capture::CaptureKind;
use kiotalk_e2e::{room::Member, stack::Stack, wav};

/// Синтетический тон: запись приёмки пишется не тишиной.
const TONE: &str = "synthetic:sine-440";

#[test]
#[ignore = "нужен Docker с livekit-server: прогон — cargo nt-e2e"]
fn stack_drop_removes_the_temp_database() {
    env_logger::try_init().ok();
    let runtime = tokio::runtime::Runtime::new().expect("runtime сценария");
    let stack = runtime.block_on(Stack::start()).expect("стек поднялся");
    let db = stack.db_path().to_path_buf();
    assert!(db.exists(), "временная база стека создана: {db:?}");

    drop(stack);
    assert!(!db.exists(), "стек убрал временную базу за собой: {db:?}");
}

#[test]
#[ignore = "нужен Docker с livekit-server и живой рабочий стол: прогон — cargo nt-e2e"]
fn leave_stops_recording_and_share() {
    env_logger::try_init().ok();
    let runtime = tokio::runtime::Runtime::new().expect("runtime сценария");
    let stack = runtime.block_on(Stack::start()).expect("стек поднялся");

    // Вход по учёткам: наблюдатель `anna`, выходящий `boris` (У7).
    let mut observer = Member::join(stack.login("anna"), false);
    observer.connected();
    observer.participants();

    let mut leaver = Member::join(stack.login("boris"), false);
    leaver.connected();
    leaver.participants();

    // Активные запись и показ одновременно: teardown обязан разобрать оба.
    leaver.cmd(SessionCommand::SelectMicrophone(TONE.to_string()));
    leaver.cmd(SessionCommand::StartRecording {
        parent: std::env::temp_dir(),
    });
    leaver.recording();
    leaver.cmd(SessionCommand::SetMicrophone(true));
    leaver.cmd(SessionCommand::ListCaptureSources);
    let sources = leaver.expect("CaptureSources", Duration::from_secs(20), |event| match event {
        UiEvent::CaptureSources(Ok(sources)) => Some(sources.clone()),
        _ => None,
    });
    let monitor = sources
        .iter()
        .find(|target| target.kind == CaptureKind::Screen)
        .expect("в списке источников есть монитор");
    leaver.cmd(SessionCommand::StartScreenShare {
        target: monitor.clone(),
    });
    leaver.sharing_active();

    // Выход: запись закрывается до выхода — тост с папкой, затем чистый Left.
    leaver.cmd(SessionCommand::Leave);
    let folder = leaver.notice_folder();
    let tracks = wav::read_folder(&folder);
    assert!(!tracks.is_empty(), "в папке записи должны остаться файлы: {folder:?}");
    let notice = leaver.left();
    assert_eq!(notice, "", "выход без заметок о потерях: {notice}");

    // Наблюдатель: показ снялся, участник вышел, индикатор записи опустел.
    observer.participants_where(
        "показ и участник ушли",
        Duration::from_secs(20),
        |rows| rows.iter().all(|row| !row.screen_on) && rows.len() == 1,
    );
    let recorders = observer.recorders_where(
        "индикатор записи опустел",
        Duration::from_secs(15),
        <[String]>::is_empty,
    );
    assert_eq!(recorders, Vec::<String>::new(), "индикатор записи не опустел");
}
