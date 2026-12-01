//! Транспорт команд API-режима (спека У3, раздел 5): боевой `UreqTransport`
//! и — только в тестах — `RouterTransport` против настоящего роутера сервиса,
//! без сети (conventions.md, раздел 5).

use crate::error::AdminError;

/// Запрос к сервису: путь уже с `--url`-базой не связан, транспорт знает базу.
pub struct Request {
    pub method: &'static str,
    pub path: String,
    /// Сессия администратора после входа.
    pub bearer: Option<String>,
    /// JSON-тело, если у запроса оно есть.
    pub body: Option<String>,
}

/// Ответ сервиса: статус и тело; не-2xx проходит насквозь — разбор на слое API.
pub struct Response {
    pub status: u16,
    pub body: String,
}

pub trait Transport {
    /// Отправляет запрос. Сетевой сбой — `ServiceUnreachable`; ответ сервиса —
    /// всегда `Ok`, каким бы статус ни был.
    ///
    /// # Errors
    ///
    /// Возвращает `AdminError::ServiceUnreachable`, если запрос не дошёл или
    /// ответ не дочитался.
    fn send(&self, request: Request) -> Result<Response, AdminError>;
}

/// Боевой транспорт: HTTP к работающему сервису.
pub struct UreqTransport {
    base: String,
    agent: ureq::Agent,
}

impl UreqTransport {
    /// База — адрес сервиса без хвостового слэша; тайм-аут — 5 секунд.
    #[must_use]
    pub fn new(base: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(std::time::Duration::from_secs(5))
            .build();
        Self {
            base: base.trim_end_matches('/').to_string(),
            agent,
        }
    }
}

impl Transport for UreqTransport {
    fn send(&self, request: Request) -> Result<Response, AdminError> {
        let url = format!("{}{}", self.base, request.path);
        let mut call = self.agent.request(request.method, &url);
        if let Some(token) = &request.bearer {
            call = call.set("Authorization", &format!("Bearer {token}"));
        }
        let answer = match &request.body {
            Some(body) => call.set("Content-Type", "application/json").send_string(body),
            None => call.call(),
        };
        match answer {
            // Успешный и не-2xx ответы — оба «дошёл и ответил»: разбор на слое API.
            Ok(answer) | Err(ureq::Error::Status(_, answer)) => {
                let status = answer.status();
                let body = answer
                    .into_string()
                    .map_err(|error| AdminError::ServiceUnreachable(error.to_string()))?;
                Ok(Response { status, body })
            }
            Err(ureq::Error::Transport(transport)) => Err(AdminError::ServiceUnreachable(transport.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// Тестовый транспорт: настоящий axum-роутер через tower `oneshot`, без сети.
    /// Асинхронный роутер блокируется своим рантаймом: сам CLI без tokio.
    pub(crate) struct RouterTransport {
        router: Router,
        runtime: tokio::runtime::Runtime,
    }

    impl RouterTransport {
        pub(crate) fn new(router: Router) -> Self {
            Self {
                router,
                runtime: tokio::runtime::Runtime::new().unwrap(),
            }
        }
    }

    impl Transport for RouterTransport {
        fn send(&self, request: Request) -> Result<Response, AdminError> {
            let builder = http::Request::builder()
                .method(request.method)
                .uri(&request.path)
                .header("content-type", "application/json");
            let builder = match &request.bearer {
                Some(token) => builder.header("authorization", format!("Bearer {token}")),
                None => builder,
            };
            let outgoing = builder
                .body(axum::body::Body::from(request.body.unwrap_or_default()))
                .map_err(|error| AdminError::ServiceUnreachable(error.to_string()))?;
            // Ошибка `oneshot` у axum-роутера — Infallible: падение невозможно,
            // unwrap — тестовый, разрешён заголовком крейта.
            let incoming = self.runtime.block_on(self.router.clone().oneshot(outgoing)).unwrap();
            let status = incoming.status().as_u16();
            let body = self.runtime.block_on(async {
                let bytes = incoming
                    .into_body()
                    .collect()
                    .await
                    .map_err(|error| AdminError::ServiceUnreachable(error.to_string()))?
                    .to_bytes();
                Ok::<_, AdminError>(String::from_utf8_lossy(&bytes).into_owned())
            })?;
            Ok(Response { status, body })
        }
    }

    fn mini_router() -> Router {
        Router::new()
            .route("/ping", post(|| async { Json(serde_json::json!({ "pong": true })) }))
            .route(
                "/api/missing",
                post(|| async { (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "no" }))) }),
            )
    }

    #[test]
    fn router_transport_carries_method_path_body_and_status() {
        let transport = RouterTransport::new(mini_router());
        let answer = transport
            .send(Request {
                method: "POST",
                path: "/ping".to_string(),
                bearer: Some("токен".to_string()),
                body: Some("{\"x\":1}".to_string()),
            })
            .unwrap();
        assert_eq!(answer.status, 200);
        assert!(answer.body.contains("pong"), "{}", answer.body);
        let answer = transport
            .send(Request {
                method: "POST",
                path: "/api/missing".to_string(),
                bearer: None,
                body: None,
            })
            .unwrap();
        assert_eq!(answer.status, 404, "не-2xx проходит насквозь");
        assert!(answer.body.contains("\"error\""), "{}", answer.body);
    }
}
