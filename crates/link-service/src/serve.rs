//! Запуск сервиса библиотекой: общий путь для `main` и приёмки `E2E` (спека
//! 2026-11-27-e2e). Настоящие `router`, база и шлюз `LiveKit`; различаются только конфиги.

use std::{path::Path, sync::Arc, time::Duration};

use livekit_api::services::LiveKitApi;
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

use crate::{
    auth::{Identity, LoginLimiter, PasswordIdentity},
    config::Config,
    http::gate::{LiveKitGate, RoomGate},
    http::{AppState, router},
    sqlite::SqliteStore,
    store::Store,
};

/// Запущенный сервис: адрес слушателя, задача приёма запросов, ручка остановки.
/// Мягкая остановка — при `Drop`: начатые запросы доканчиваются, `sqlite` не рубится.
pub struct Running {
    /// Адрес, по которому сервис принимает HTTP; порт `0` в конфиге даёт случайный.
    pub addr: std::net::SocketAddr,
    task: Option<JoinHandle<()>>,
    shutdown: Option<oneshot::Sender<()>>,
}

/// Поднимает сервис: база из `cfg.db`, шлюз `LiveKit` из ключей конфига, слушатель
/// на `cfg.listen`. Слушатель занят до возврата: после `Ok` сервис принимает запросы.
///
/// # Errors
///
/// Возвращает текст ошибки, если база не открылась или слушатель не занялся.
pub async fn start(cfg: Config) -> Result<Running, String> {
    let store: Arc<dyn Store> = Arc::new(
        SqliteStore::open(Path::new(&cfg.db))
            .map_err(|error| format!("не удалось открыть базу {}: {error}", cfg.db))?,
    );
    let gate: Arc<dyn RoomGate> = Arc::new(LiveKitGate {
        api: Arc::new(LiveKitApi::with_api_key(
            &cfg.livekit_api,
            &cfg.livekit_key,
            &cfg.livekit_secret,
        )),
    });
    let listener = TcpListener::bind(&cfg.listen)
        .await
        .map_err(|error| format!("не удалось занять {}: {error}", cfg.listen))?;
    let addr = listener
        .local_addr()
        .map_err(|error| format!("адрес слушателя: {error}"))?;
    let (shutdown, shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let identity: Arc<dyn Identity> = Arc::new(PasswordIdentity::new(Arc::clone(&store)));
        let state = AppState {
            cfg: Arc::new(cfg),
            gate,
            store,
            identity,
            limiter: Arc::new(LoginLimiter::new(
                3,
                Duration::from_millis(500),
                Duration::from_secs(5),
                10_000,
            )),
        };
        // Ошибка приёма после начала работы — не место для паники: запросы уже шли.
        let _ = axum::serve(listener, router(state))
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });
    Ok(Running {
        addr,
        task: Some(task),
        shutdown: Some(shutdown),
    })
}

impl Running {
    /// Просит сервис закончить приём запросов; начатые доканчиваются. Повторный вызов
    /// ничего не меняет.
    pub fn stop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }

    /// Дожидается конца приёма запросов. Смысл имеет после `stop` или `Drop`;
    /// без остановки вернётся, только когда процесс роняет runtime.
    pub async fn stopped(&mut self) {
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}
