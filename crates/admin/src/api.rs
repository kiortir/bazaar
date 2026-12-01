//! Клиент API-режима поверх `Transport` (спека У3, раздел 5): вход, операция,
//! best-effort выход; тела ответов разбираются здесь, отказы сервиса — в
//! `AdminError` с готовыми русскими сообщениями.

use crate::error::AdminError;
use crate::transport::{Request, Response, Transport};
use serde_json::Value;

/// Клиент под учёткой администратора: stateless, на команду — один цикл
/// «вход → операция → выход» (спека У3, раздел 3).
pub struct AdminApi {
    transport: Box<dyn Transport>,
    bearer: Option<String>,
}

impl AdminApi {
    /// Клиент поверх выбранного транспорта; сессии ещё нет.
    #[must_use]
    pub fn new(transport: impl Transport + 'static) -> Self {
        Self {
            transport: Box::new(transport),
            bearer: None,
        }
    }

    /// Вход под учёткой администратора; токен сессии запоминается.
    ///
    /// # Errors
    ///
    /// Возвращает `AdminError`: отказ входа или недоступность сервиса.
    pub fn login(&mut self, username: &str, password: &str) -> Result<(), AdminError> {
        let body = serde_json::json!({ "username": username, "password": password }).to_string();
        let value = self.round_trip("POST", "/api/login", None, Some(body))?;
        let Some(token) = value["token"].as_str() else {
            return Err(AdminError::Rejected);
        };
        self.bearer = Some(token.to_string());
        Ok(())
    }

    /// Выход; ошибка выхода не проваливает команду (спека У3, раздел 5).
    pub fn logout(&mut self) {
        if let Some(bearer) = self.bearer.take() {
            let _ = self.transport.send(Request {
                method: "POST",
                path: "/api/logout".to_string(),
                bearer: Some(bearer),
                body: None,
            });
        }
    }

    /// Операция под сессией администратора; успех — тело ответа (пустое тело —
    /// `Null`: у части операций ответа нет).
    ///
    /// # Errors
    ///
    /// Возвращает `AdminError` с маппингом кодов сервиса (спека У3, раздел 5).
    pub fn call(&mut self, method: &'static str, path: &str, body: Option<String>) -> Result<Value, AdminError> {
        self.round_trip(method, path, self.bearer.clone(), body)
    }

    /// Запрос и разбор ответа: успех — `Value`, отказ — `AdminError`.
    fn round_trip(
        &mut self,
        method: &'static str,
        path: &str,
        bearer: Option<String>,
        body: Option<String>,
    ) -> Result<Value, AdminError> {
        let had_session = bearer.is_some();
        let answer = self.transport.send(Request {
            method,
            path: path.to_string(),
            bearer,
            body,
        })?;
        if answer.status < 400 {
            if answer.body.is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&answer.body).map_err(|_| AdminError::Rejected);
        }
        Err(Self::refusal(&answer, had_session))
    }

    /// Отказ сервиса → `AdminError`: специфицированные коды — по смыслу,
    /// 5xx — «сервис недоступен» (спека У3, раздел 5), прочие — «отклонено».
    fn refusal(answer: &Response, had_session: bool) -> AdminError {
        let value: Value = serde_json::from_str(&answer.body).unwrap_or(Value::Null);
        let detail = value["detail"].as_str().unwrap_or_default().to_string();
        match value["error"].as_str().unwrap_or_default() {
            "unauthorized" if had_session => AdminError::SessionInvalid,
            "unauthorized" => AdminError::BadCredentials,
            "forbidden" => AdminError::Forbidden,
            "unknown_account" => AdminError::UnknownAccount,
            "unknown_server" => AdminError::UnknownServer,
            "unknown_membership" => AdminError::UnknownMembership,
            _ if answer.status >= 500 => AdminError::ServiceUnreachable(format!("код {}: {detail}", answer.status)),
            _ => AdminError::Rejected,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::RouterTransport;
    use kiotalk_link_service::auth::{LoginLimiter, PasswordIdentity, hash_password};
    use kiotalk_link_service::config::Config;
    use kiotalk_link_service::http::gate::{BoxFut, RoomError, RoomGate};
    use kiotalk_link_service::http::{AppState, router};
    use kiotalk_link_service::sqlite::SqliteStore;
    use kiotalk_link_service::store::{Store, StoredAccount};
    use std::{sync::Arc, time::Duration};

    const PASSWORD: &str = "parol-12345";
    const ADMIN_ID: &str = "019543c0-0000-7000-8000-000000000001";
    const MEMBER_ID: &str = "019543c0-0000-7000-8000-000000000002";

    /// Заглушка `RoomGate`: команды admin до комнат не доходят — методы не зовутся.
    struct NoGate;

    impl RoomGate for NoGate {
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

    fn account(id: &str, username: &str, is_admin: bool) -> StoredAccount {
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
    fn test_service() -> (axum::Router, Arc<SqliteStore>, &'static str) {
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        store.create_account(&account(ADMIN_ID, "root", true), 0).unwrap();
        let cfg = Arc::new(Config {
            listen: String::new(),
            livekit_url: String::new(),
            livekit_api: String::new(),
            livekit_key: String::new(),
            livekit_secret: String::new(),
            token_ttl_secs: 600,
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

    fn admin_api(app: &axum::Router) -> AdminApi {
        AdminApi::new(RouterTransport::new(app.clone()))
    }

    #[test]
    fn api_refuses_wrong_admin_password() {
        let (app, _, _) = test_service();
        let mut api = admin_api(&app);
        let error = api.login("root", "не-пароль").unwrap_err();
        assert!(matches!(error, AdminError::BadCredentials), "{error}");
        assert_eq!(error.to_string(), "Неверный логин или пароль");
    }

    #[test]
    fn api_logout_keeps_the_next_login_working() {
        let (app, _, _) = test_service();
        let mut api = admin_api(&app);
        api.login("root", PASSWORD).unwrap();
        api.logout();
        api.login("root", PASSWORD).unwrap();
        let me = api.call("GET", "/api/me", None).unwrap();
        assert_eq!(me["username"].as_str(), Some("root"));
    }

    #[test]
    fn api_maps_service_error_codes_to_admin_error_variants() {
        let (app, store, _) = test_service();
        let mut admin = admin_api(&app);
        admin.login("root", PASSWORD).unwrap();

        // Сессия отозвана под клиентом: 401 с токеном — «сессия недействительна».
        store.revoke_account_sessions(ADMIN_ID).unwrap();
        let error = admin.call("GET", "/api/me", None).unwrap_err();
        assert!(matches!(error, AdminError::SessionInvalid), "{error}");

        // Заново вошедший администратор: 404 unknown_account.
        let mut admin = admin_api(&app);
        admin.login("root", PASSWORD).unwrap();
        let error = admin
            .call(
                "POST",
                "/api/accounts/ghost/password",
                Some(r#"{"password":"parol-12345"}"#.to_string()),
            )
            .unwrap_err();
        assert!(matches!(error, AdminError::UnknownAccount), "{error}");

        // 403 forbidden: сессия не-администратора у админского маршрута.
        store.create_account(&account(MEMBER_ID, "anna", false), 0).unwrap();
        let mut anna = admin_api(&app);
        anna.login("anna", PASSWORD).unwrap();
        let error = anna.call("GET", "/api/accounts", None).unwrap_err();
        assert!(matches!(error, AdminError::Forbidden), "{error}");
        assert_eq!(error.to_string(), "Доступно только администратору");

        // 400 bad_request: кривое тело — «сервис отклонил операцию».
        let mut admin = admin_api(&app);
        admin.login("root", PASSWORD).unwrap();
        let error = admin
            .call("POST", "/api/accounts", Some("не json".to_string()))
            .unwrap_err();
        assert!(matches!(error, AdminError::Rejected), "{error}");
    }
}
