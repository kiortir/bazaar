//! Сценарий показа экрана (спека 2026-11-27-e2e, §7): реальный монитор публикуется,
//! у зрителя экран появляется и снимается; автопереключение «Смотрю» включается само.
//! Требует живого рабочего стола: захват — Windows Graphics Capture (спека §9).

// Сценарий приёмки: разворачивать ошибки — норма (conventions.md, раздел 11).
#![expect(
    clippy::expect_used,
    reason = "сценарий приёмки намеренно разворачивает ошибки на ожидаемом ходе стека"
)]

use std::time::Duration;

use kiotalk_client::session::{SessionCommand, UiEvent};
use kiotalk_client::share::capture::CaptureKind;
use kiotalk_e2e::{room::Member, stack::Stack};

/// Столько ждём флаг экрана у зрителя: публикация видео идёт дольше аудио.
const SCREEN_TIMEOUT: Duration = Duration::from_secs(20);

#[test]
#[ignore = "нужен Docker с livekit-server и живой рабочий стол: прогон — cargo nt-e2e"]
fn screen_share_visible_to_remote() {
    env_logger::try_init().ok();
    let runtime = tokio::runtime::Runtime::new().expect("runtime сценария");
    let stack = runtime.block_on(Stack::start()).expect("стек поднялся");

    // Вход по учёткам (У7): зритель — `anna`, демонстрирующий — `boris`.
    let mut viewer = Member::join(stack.login("anna"), false);
    viewer.connected();
    viewer.participants();

    let mut sharer = Member::join(stack.login("boris"), false);
    sharer.connected();
    sharer.participants();

    // Источник — первый монитор: их перечисление стабильно на рабочем столе.
    sharer.cmd(SessionCommand::ListCaptureSources);
    let sources = sharer.expect("CaptureSources", Duration::from_secs(20), |event| match event {
        UiEvent::CaptureSources(Ok(sources)) => Some(sources.clone()),
        _ => None,
    });
    let monitor = sources
        .iter()
        .find(|target| target.kind == CaptureKind::Screen)
        .expect("в списке источников есть монитор");
    sharer.cmd(SessionCommand::StartScreenShare {
        target: monitor.clone(),
    });
    let label = sharer.sharing_active();
    assert!(!label.is_empty(), "у показа есть подпись источника");

    // Автопереключение зрителя: новая демонстрация включается сама. Событие Watching
    // несёт identity участника — сверяем со строкой списка, а не с именем.
    let watched = viewer.watching();
    let rows = viewer.participants();
    let sharer_row = rows
        .iter()
        .find(|row| row.name == "Борис")
        .expect("в списке зрителя есть строка демонстрирующего");
    assert_eq!(
        watched.as_deref(),
        Some(sharer_row.identity.as_str()),
        "зритель смотрит показ автоматически"
    );
    // У зрителя экран виден: флаг и кодек в строке участника.
    assert!(sharer_row.screen_on, "флаг экрана у демонстрирующего: {sharer_row:?}");
    assert!(
        !sharer_row.screen_codec.is_empty(),
        "кодек экрана назван: {sharer_row:?}"
    );

    // Показ снимается: у показывающего Idle, у зрителя флаг снялся.
    sharer.cmd(SessionCommand::StopScreenShare);
    sharer.sharing_idle();
    viewer.participants_where("экран снялся у зрителя", SCREEN_TIMEOUT, |rows| {
        rows.iter().all(|row| !row.screen_on)
    });
}
