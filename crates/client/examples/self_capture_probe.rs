//! Зонд самозахвата: проверяет `capture::Capture` на живом устройстве —
//! приходят ли кадры своего микрофона в 48 кГц моно. Временный инструмент разбора,
//! после разбора удалить.
//!
//! Запуск: `cargo run -p kiotalk-client --example self_capture_probe -- <секунды> [<guid устройства>]`

// Отладочный инструмент: печатает в терминал.
#![expect(
    clippy::print_stdout,
    reason = "зонд живого захвата: вывод в терминал — его назначение"
)]

use std::time::{Duration, Instant};

// Модуль подключается из исходника бинаря: у крейта нет библиотечной цели.
#[path = "../src/audio/capture.rs"]
mod capture;

use capture::Capture;

fn main() {
    env_logger::init();
    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(5);
    let device = args.next();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    // Канал смерти захвату нужен, зонду не полезен: приёмник бросается сразу.
    let (ended, _ended_rx) = tokio::sync::mpsc::unbounded_channel();
    let capture = match Capture::start(device.clone(), tx, ended) {
        Ok(capture) => capture,
        Err(error) => {
            println!("захват не начался: {error}");
            return;
        }
    };
    let _guard = capture; // живёт до конца прогона
    println!(
        "захват начался, устройство: {} — говорите у микрофона",
        device.as_deref().unwrap_or("по умолчанию")
    );

    let started = Instant::now();
    let mut frames = 0u64;
    let mut samples = 0u64;
    let mut peak: i16 = 0;
    let mut next_report = Duration::from_secs(1);
    while started.elapsed() < Duration::from_secs(seconds) {
        // tokio-канал не даёт таймаута чтения; опрашиваем без блокировки и подстраховываемся паузой.
        match rx.try_recv() {
            Ok(chunk) => {
                frames += 1;
                samples += chunk.len() as u64;
                for &sample in &chunk {
                    if sample.abs() > peak {
                        peak = sample.abs();
                    }
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
        if started.elapsed() >= next_report {
            next_report += Duration::from_secs(1);
            println!(
                "t={:>2}s кадров={} отсчётов={} пик={}",
                started.elapsed().as_secs(),
                frames,
                samples,
                peak
            );
        }
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "метрики зонда — диагностика на глаз: точность u64 сверх f64 не нужна"
    )]
    let seconds = seconds.max(1) as f64;
    #[expect(
        clippy::cast_precision_loss,
        reason = "метрики зонда — диагностика на глаз: точность u64 сверх f64 не нужна"
    )]
    let rate = frames as f64 / seconds;
    println!(
        "итог: {} кадров/с, пик {} — {}",
        rate,
        peak,
        if peak > 0 {
            "звук идёт"
        } else {
            "полная тишина: захват не работает"
        }
    );
}
