//! Тонкий запуск сервиса: конфигурация из окружения, поднятие через `serve`,
//! остановка по Ctrl+C / SIGTERM (docker stop).

use kiotalk_link_service::{config::Config, serve};

#[tokio::main]
// Ошибки конфигурации и старта: stderr до журнала и выход с кодом 2 — поведение сервиса.
#[expect(
    clippy::print_stderr,
    reason = "старт сервиса: без конфигурации и слушателя продолжать бессмысленно; stderr печатается до инициализации журнала"
)]
async fn main() {
    env_logger::init();
    let cfg = Config::from_env().unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(2);
    });
    let mut running = serve::start(cfg).await.unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(2);
    });
    log::info!("сервис ссылок слушает http://{}", running.addr);
    // Ctrl+C и SIGTERM из docker stop: докончить начатые запросы, не рубя sqlite на полуслове.
    let _ = tokio::signal::ctrl_c().await;
    running.stop();
    running.stopped().await;
}
