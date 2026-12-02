//! Сценарий входа и выхода (спека 2026-11-27-e2e, §7): токен через настоящий сервис,
//! комната открывается, выход чистый — без обрывов и зависаний разбора.

// Сценарий приёмки: разворачивать ошибки — норма (conventions.md, раздел 11).
#![expect(
    clippy::expect_used,
    reason = "сценарий приёмки намеренно разворачивает ошибки на ожидаемом ходе стека"
)]

use kiotalk_client::session::SessionCommand;
use kiotalk_e2e::room::Member;
use kiotalk_e2e::stack::Stack;

#[test]
#[ignore = "нужен Docker с livekit-server: прогон — cargo nt-e2e"]
fn join_server_join_room_leave_room() {
    env_logger::try_init().ok();
    let runtime = tokio::runtime::Runtime::new().expect("runtime сценария");
    let stack = runtime.block_on(Stack::start()).expect("стек поднялся");

    // Вход по учётке: личность и имя ставит сервис по сессии `anna` (У7).
    let mut member = Member::join(stack.login("anna"), false);
    let room = member.connected();
    assert_eq!(room, stack.room_name, "окно получает имя комнаты из сведений о сервере");

    let rows = member.participants();
    assert_eq!(rows.len(), 1, "в комнате один участник");
    assert!(rows[0].is_self, "первая строка — сам участник");
    assert_eq!(rows[0].name, "Анна", "имя участника — отображаемое имя учётки");
    assert!(!rows[0].microphone_on, "вошли с выключенным микрофоном");

    member.cmd(SessionCommand::Leave);
    let notice = member.left();
    assert_eq!(notice, "", "самостоятельный выход без заметок: {notice}");

    // Остаток очереди: чистый выход не оставляет ни обрывов, ни отказов.
    for event in member.drain() {
        let text = format!("{event:?}");
        assert!(
            !text.contains("Связь с комнатой потеряна"),
            "выход оставил обрыв: {text}"
        );
        assert!(!text.contains("JoinFailed"), "выход оставил отказ входа: {text}");
    }
}
