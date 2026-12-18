//! Проверка памяти лобби при остановке отрисовки. Настоящий тракт на синтетическом
//! тоне, без микрофона и звонка. Запуск и замеры описаны в отчёте OW-36.

#![expect(
    clippy::print_stdout,
    reason = "при ручном замере нужны номер процесса и границы этапов"
)]

use std::{
    thread,
    time::{Duration, Instant},
};

use kiotalk_client::audio::devices::LobbyAudio;

fn main() -> std::io::Result<()> {
    let started = Instant::now();
    let phase = |name: &str| println!("{} с  {name}", started.elapsed().as_secs());
    println!("PID {}", std::process::id());
    let runtime = tokio::runtime::Runtime::new()?;
    let _guard = runtime.enter();
    let mut lobby = LobbyAudio::start(false, false, None);
    lobby.start_tract_for_device(Some("synthetic:sine-440".into()), false);

    phase("Опрос индикатора");
    for _ in 0..250 {
        let _ = lobby.poll_level();
        thread::sleep(Duration::from_millis(100));
    }
    assert!(lobby.poll_level() > 0.0, "тестовый сигнал не поступает");

    phase("Опрос остановлен, микрофон работает");
    thread::sleep(Duration::from_secs(100));

    phase("Первый опрос после паузы");
    assert!(
        lobby.microphone_on() && lobby.poll_level() > 0.0,
        "тестовый сигнал пропал"
    );
    thread::sleep(Duration::from_secs(4));

    drop(lobby);
    phase("Лобби закрыто");
    thread::sleep(Duration::from_secs(4));
    Ok(())
}
