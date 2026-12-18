//! Проверка повторного показа в одном звонке. Запускать через
//! scripts/test-screen-memory.ps1, который создаёт тестовое окно и снимает замеры.

#![expect(
    clippy::print_stdout,
    reason = "сообщаем скрипту момент замера после остановки показа"
)]

use std::{
    thread,
    time::{Duration, Instant},
};

use kiotalk_client::session::SessionCommand;
use kiotalk_client::share::capture::{CaptureKind, CaptureTarget};
use kiotalk_e2e::{room::Member, stack::Stack};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target = CaptureTarget {
        kind: CaptureKind::Window,
        id: std::env::args().nth(1).ok_or("нужен HWND тестового окна")?.parse()?,
        label: "Kiotalk OW-36".into(),
    };
    let runtime = tokio::runtime::Runtime::new()?;
    let stack = runtime.block_on(Stack::start())?;
    let mut sharer = Member::join(stack.login("boris"), false);
    sharer.connected();
    let mut viewer = Member::join(stack.login("anna"), false);
    viewer.connected();
    for cycle in 1..=10 {
        // После остановки окно сохраняет последний кадр. Ждём именно новый показ.
        let previous = viewer.frame.newer(None).map(|frame| frame.serial);
        sharer.cmd(SessionCommand::StartScreenShare { target: target.clone() });
        sharer.sharing_active();
        // Как в комнате, размер становится известен лишь после старта захвата.
        sharer.preview_target.set(Some((320, 180)));
        viewer.participants_where("показ включён", Duration::from_secs(15), |rows| {
            rows.iter().any(|row| row.name == "Борис" && row.screen_on)
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        let (first, preview) = loop {
            if let (Some(frame), Some(own)) = (viewer.frame.newer(previous), sharer.preview.newer(None)) {
                break (frame.serial, own.serial);
            }
            assert!(
                Instant::now() < deadline,
                "нет кадров показа {cycle} у зрителя или отправителя"
            );
            thread::sleep(Duration::from_millis(50));
        };
        thread::sleep(Duration::from_secs(4));
        assert!(viewer.frame.newer(Some(first)).is_some(), "показ {cycle} застыл");
        assert!(
            sharer.preview.newer(Some(preview)).is_some(),
            "предпросмотр {cycle} застыл"
        );
        sharer.cmd(SessionCommand::StopScreenShare);
        sharer.sharing_idle();
        sharer.preview_target.set(None);
        sharer.preview.clear();
        viewer.participants_where("показ снят", Duration::from_secs(15), |rows| {
            rows.iter().any(|row| row.name == "Борис" && !row.screen_on)
        });
        thread::sleep(Duration::from_secs(3));
        println!("stopped {cycle}");
        thread::sleep(Duration::from_millis(500));
    }
    sharer.cmd(SessionCommand::Leave);
    viewer.cmd(SessionCommand::Leave);
    sharer.left();
    viewer.left();
    Ok(())
}
