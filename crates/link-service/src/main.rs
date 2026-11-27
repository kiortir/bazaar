use std::{path::Path, sync::Arc};

use kiotalk_link_service::{
    config::Config,
    http::gate::{LiveKitGate, RoomGate},
    http::{AppState, router},
    sqlite::SqliteStore,
    store::Store,
};
use livekit_api::services::LiveKitApi;

#[tokio::main]
// Ошибки конфигурации и старта: stderr до журнала и выход с кодом 2 — поведение сервиса.
#[expect(
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    reason = "старт сервиса: без конфигурации, базы и слушателя продолжать бессмысленно; stderr печатается до инициализации журнала"
)]
async fn main() {
    env_logger::init();
    let cfg = Config::from_env().unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(2);
    });

    let store: Arc<dyn Store> = match SqliteStore::open(Path::new(&cfg.db)) {
        Ok(store) => Arc::new(store),
        Err(error) => {
            eprintln!("не удалось открыть базу {}: {error}", cfg.db);
            std::process::exit(2);
        }
    };
    let gate: Arc<dyn RoomGate> = Arc::new(LiveKitGate {
        api: Arc::new(LiveKitApi::with_api_key(
            &cfg.livekit_api,
            &cfg.livekit_key,
            &cfg.livekit_secret,
        )),
    });
    let listen = cfg.listen.clone();
    let app = router(AppState {
        cfg: Arc::new(cfg),
        gate,
        store,
    });

    let listener = tokio::net::TcpListener::bind(&listen)
        .await
        .unwrap_or_else(|error| panic!("не удалось занять {listen}: {error}"));
    log::info!("сервис ссылок слушает http://{listen}");
    // Ctrl+C и SIGTERM из docker stop: докончить начатые запросы, не рубя sqlite на полуслове.
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .expect("сервер остановился с ошибкой");
}
