//! Клиент API-режима поверх `Transport` (спека У3, раздел 5): вход, операция,
//! best-effort выход; тела ответов разбираются здесь, отказы сервиса — в
//! `AdminError` с готовыми русскими сообщениями.

use crate::error::AdminError;
use crate::transport::{Request, Response, Transport};
use serde_json::Value;

mod workers;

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

    /// Токен сессии после входа; `None` — сессии нет (до входа или после logout).
    /// Публичный: фикстуре приёмки E2E нужен настоящий токен входа участника
    /// (спека У7, Р7) — свой POST /api/login она не дублирует.
    #[must_use]
    pub fn session_token(&self) -> Option<&str> {
        self.bearer.as_deref()
    }

    /// Создать учётку участника. Тело: `{"username","display_name","password"}`.
    ///
    /// # Errors
    ///
    /// См. [`Self::call`].
    pub fn create_account(&mut self, username: &str, name: &str, password: &str) -> Result<Value, AdminError> {
        let body = serde_json::json!({ "username": username, "display_name": name, "password": password }).to_string();
        self.call("POST", "/api/accounts", Some(body))
    }

    /// Задать пароль учётке. Тело: `{"password"}`.
    ///
    /// # Errors
    ///
    /// См. [`Self::call`].
    pub fn set_password(&mut self, username: &str, password: &str) -> Result<Value, AdminError> {
        let body = serde_json::json!({ "password": password }).to_string();
        self.call("POST", &format!("/api/accounts/{username}/password"), Some(body))
    }

    /// Создать сервер. Тело: `{"name"}`.
    ///
    /// # Errors
    ///
    /// См. [`Self::call`].
    pub fn create_server(&mut self, name: &str) -> Result<Value, AdminError> {
        let body = serde_json::json!({ "name": name }).to_string();
        self.call("POST", "/api/servers", Some(body))
    }

    /// Добавить участника в состав сервера. Тело: `{"username"}`.
    ///
    /// # Errors
    ///
    /// См. [`Self::call`].
    pub fn add_member(&mut self, server_id: &str, username: &str) -> Result<Value, AdminError> {
        let body = serde_json::json!({ "username": username }).to_string();
        self.call("POST", &format!("/api/servers/{server_id}/members"), Some(body))
    }

    /// Убрать участника из состава сервера.
    ///
    /// # Errors
    ///
    /// См. [`Self::call`].
    pub fn remove_member(&mut self, server_id: &str, username: &str) -> Result<Value, AdminError> {
        self.call("DELETE", &format!("/api/servers/{server_id}/members/{username}"), None)
    }

    /// Список всех учёток.
    ///
    /// # Errors
    ///
    /// См. [`Self::call`].
    pub fn list_accounts(&mut self) -> Result<Value, AdminError> {
        self.call("GET", "/api/accounts", None)
    }

    /// Список всех серверов.
    ///
    /// # Errors
    ///
    /// См. [`Self::call`].
    pub fn list_servers(&mut self) -> Result<Value, AdminError> {
        self.call("GET", "/api/servers", None)
    }

    /// Состав сервера.
    ///
    /// # Errors
    ///
    /// См. [`Self::call`].
    pub fn list_members(&mut self, server_id: &str) -> Result<Value, AdminError> {
        self.call("GET", &format!("/api/servers/{server_id}"), None)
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
        match value["error"]
            .as_str()
            .or_else(|| value["code"].as_str())
            .unwrap_or_default()
        {
            "conflict" => AdminError::Invalid("Назначение изменилось. Обновите список компьютеров.".into()),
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
    use crate::testing::{ADMIN_ID, MEMBER_ID, PASSWORD, account, admin_api, test_service};
    use kiotalk_link_service::store::Store;

    #[test]
    fn api_refuses_wrong_admin_password() {
        let (app, _, _) = test_service();
        let mut api = admin_api(&app);
        let error = api.login("root", "не-пароль").unwrap_err();
        assert!(matches!(error, AdminError::BadCredentials), "{error}");
        assert_eq!(error.to_string(), "Неверный логин или пароль");
    }

    #[test]
    fn login_puts_a_session_token_the_fixture_can_take() {
        let (app, _, root) = test_service();
        let mut api = admin_api(&app);
        assert!(api.session_token().is_none(), "до входа сессии нет");
        api.login(root, PASSWORD).unwrap();
        let token = api.session_token().unwrap().to_string();
        // Токен настоящий: им сервис признаёт сессию на /api/me.
        let me = api.call("GET", "/api/me", None).unwrap();
        assert_eq!(me["username"].as_str(), Some(root));
        api.logout();
        assert!(api.session_token().is_none(), "после logout токен забран");
        assert_ne!(token, "");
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
        assert_eq!(error.to_string(), "Сессия недействительна");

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
        assert_eq!(error.to_string(), "Учётка не найдена");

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
        assert_eq!(error.to_string(), "Сервис отклонил операцию");

        // 404 unknown_server: сервера нет — «Сервер не найден» (OW-18).
        let error = admin.call("GET", "/api/servers/ghost", None).unwrap_err();
        assert!(matches!(error, AdminError::UnknownServer), "{error}");
        assert_eq!(error.to_string(), "Сервер не найден");

        // 404 unknown_membership: учётка есть, в составе не состоит (OW-18).
        let created = admin.create_server("Штаб").unwrap();
        assert!(created["id"].is_string(), "в ответе создания — id сервера");
        let server_id = created["id"].as_str().unwrap().to_string();
        let error = admin.remove_member(&server_id, "anna").unwrap_err();
        assert!(matches!(error, AdminError::UnknownMembership), "{error}");
        assert_eq!(error.to_string(), "Участия в составе нет");
    }

    /// Характеризация OW-18: у каждого варианта `AdminError` готовое русское
    /// сообщение (conventions.md, раздел 11); молчивое переименование текста
    /// ловится этим перечнем.
    #[test]
    fn every_admin_error_reports_its_russian_message() {
        let cases: [(AdminError, &str); 9] = [
            (AdminError::BadCredentials, "Неверный логин или пароль"),
            (AdminError::SessionInvalid, "Сессия недействительна"),
            (AdminError::Forbidden, "Доступно только администратору"),
            (AdminError::UnknownAccount, "Учётка не найдена"),
            (AdminError::UnknownServer, "Сервер не найден"),
            (AdminError::UnknownMembership, "Участия в составе нет"),
            (AdminError::Rejected, "Сервис отклонил операцию"),
            (
                AdminError::ServiceUnreachable("код 503: шлюз молчит".to_string()),
                "Сервис недоступен: код 503: шлюз молчит",
            ),
            // Реальный текст локальной валидации имени (local.rs), не выдуманный.
            (
                AdminError::Invalid("Имя должно быть от 1 до 64 символов".to_string()),
                "Имя должно быть от 1 до 64 символов",
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(error.to_string(), expected, "{error:?}");
        }
    }

    /// Характеризация OW-18: 5xx с телом сервиса — «Сервис недоступен: …»
    /// с причиной из `detail`; через настоящий сервис в живом прогоне такое
    /// не воспроизвести, поэтому отказ собирается руками.
    #[test]
    fn refusal_maps_service_unavailable_to_russian_message_with_cause() {
        let answer = Response {
            status: 503,
            body: r#"{"error":"room_unavailable","detail":"шлюз молчит"}"#.to_string(),
        };
        let error = AdminApi::refusal(&answer, false);
        assert!(matches!(error, AdminError::ServiceUnreachable(_)), "{error}");
        assert_eq!(error.to_string(), "Сервис недоступен: код 503: шлюз молчит");
    }
}
