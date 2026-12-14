//! Общая тестовая инфраструктура крейта: настоящий сервис в памяти (роутер
//! с хранилищем `SQLite` in-memory и заглушкой шлюза комнат).

use crate::api::AdminApi;
use crate::transport::RouterTransport;
use kiotalk_link_service::auth::{LoginLimiter, PasswordIdentity, hash_password};
use kiotalk_link_service::config::{Config, Rollout};
use kiotalk_link_service::http::gate::{BoxFut, Instance, RoomError, RoomGate};
use kiotalk_link_service::http::{AppState, router};
use kiotalk_link_service::sqlite::SqliteStore;
use kiotalk_link_service::store::{Store, StoredAccount};
use std::{sync::Arc, time::Duration};

pub(crate) const PASSWORD: &str = "parol-12345";
pub(crate) const ADMIN_ID: &str = "019543c0-0000-7000-8000-000000000001";
pub(crate) const MEMBER_ID: &str = "019543c0-0000-7000-8000-000000000002";

/// Заглушка `RoomGate`: команды admin до комнат не доходят — методы не зовутся.
struct NoGate;

impl RoomGate for NoGate {
    fn instances(&self, _: Vec<String>) -> BoxFut<'static, Result<Vec<Instance>, RoomError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn ensure(&self, _room: String) -> BoxFut<'static, Result<(), RoomError>> {
        Box::pin(async { Err(RoomError("комнаты не ожидаются".to_string())) })
    }

    fn participants(
        &self,
        _room: String,
    ) -> BoxFut<'static, Result<Vec<livekit_protocol::ParticipantInfo>, RoomError>> {
        Box::pin(async { Err(RoomError("комнаты не ожидаются".to_string())) })
    }
}

pub(crate) fn account(id: &str, username: &str, is_admin: bool) -> StoredAccount {
    StoredAccount {
        id: id.to_string(),
        username: username.to_string(),
        display_name: if is_admin { "Админ" } else { "Анна" }.to_string(),
        password_hash: hash_password(PASSWORD).unwrap(),
        is_admin,
    }
}

/// Настоящий сервис: роутер с базой в памяти; возвращает роутер (его можно
/// клонировать для второго клиента), хранилище и логин администратора.
pub(crate) fn test_service() -> (axum::Router, Arc<SqliteStore>, &'static str) {
    let store = Arc::new(SqliteStore::open_in_memory().unwrap());
    store.create_account(&account(ADMIN_ID, "root", true), 0).unwrap();
    let cfg = Arc::new(Config {
        listen: String::new(),
        livekit_url: String::new(),
        livekit_api: String::new(),
        livekit_key: String::new(),
        livekit_secret: String::new(),
        token_ttl_secs: 600,
        public_url: None,
        rollout: Rollout::default(),
        db: String::new(),
    });
    let app = router(AppState {
        cfg,
        gate: Arc::new(NoGate),
        store: store.clone(),
        identity: Arc::new(PasswordIdentity::new(store.clone())),
        limiter: Arc::new(LoginLimiter::new(
            3,
            Duration::from_millis(1),
            Duration::from_millis(5),
            10_000,
        )),
    });
    (app, store, "root")
}

/// `AdminApi` поверх роутера сервиса, без сети.
pub(crate) fn admin_api(app: &axum::Router) -> AdminApi {
    AdminApi::new(RouterTransport::new(app.clone()))
}
