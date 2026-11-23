use std::{future::Future, pin::Pin, sync::Arc};
use std::time::{Duration, SystemTime};

use axum::{
    Json, Router,
    extract::{FromRequest, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use humantime::format_rfc3339_seconds;
use serde::{Deserialize, Serialize};

use kiotalk_core::invite::Invite;
use kiotalk_core::APP_NAME;
use livekit_api::services::{LiveKitApi, ServerError, ServerErrorCode, ServiceError};
use livekit_api::services::room::CreateRoomOptions;

use crate::{
    config::Config,
    links::{new_invite, now_unix},
    tokens::{TokenConfig, TokenError, TokenResponse, issue_token},
};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug)]
pub struct RoomError(pub String);

/// Создаёт комнату на сервере LiveKit или убеждается, что она уже есть.
pub trait RoomGate: Send + Sync {
    fn ensure(&self, room: String) -> BoxFut<'static, Result<(), RoomError>>;
}

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub gate: Arc<dyn RoomGate>,
}

#[derive(Deserialize)]
pub struct TokenRequestDto {
    pub room: String,
    pub exp: u64,
    pub sig: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct RoomResponse {
    pub url: String,
    pub expires_at: String,
}

pub enum ApiError {
    Unauthorized,
    BadRequest,
    InvalidInvite,
    RoomUnavailable(String),
}

/// Создаёт комнату через Server API LiveKit.
pub struct LiveKitGate {
    pub api: Arc<LiveKitApi>,
}

impl RoomGate for LiveKitGate {
    fn ensure(&self, room: String) -> BoxFut<'static, Result<(), RoomError>> {
        let api = Arc::clone(&self.api);
        Box::pin(async move {
            let options = CreateRoomOptions { empty_timeout: 300, max_participants: 10, ..Default::default() };
            match api.room().create_room(&room, options).await {
                Ok(_) => Ok(()),
                // Комната уже создана: это норма, когда по одной ссылке входят несколько человек.
                Err(ServiceError::Twirp(ServerError::Twirp(code)))
                    if code.code == ServerErrorCode::ALREADY_EXISTS =>
                {
                    Ok(())
                }
                Err(error) => Err(RoomError(error.to_string())),
            }
        })
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, detail) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized", String::new()),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "bad_request", String::new()),
            Self::InvalidInvite => (StatusCode::FORBIDDEN, "invalid_invite", String::new()),
            Self::RoomUnavailable(detail) => (StatusCode::SERVICE_UNAVAILABLE, "room_unavailable", detail),
        };
        let body = if detail.is_empty() {
            serde_json::json!({ "error": code })
        } else {
            serde_json::json!({ "error": code, "detail": detail })
        };
        (status, Json(body)).into_response()
    }
}

/// Тело запроса токена. Любое отклонение от JSON-контракта — 400 bad_request,
/// а не стандартные ответы axum (400 текстом, 422, 415).
struct TokenRequest(TokenRequestDto);

impl<S> FromRequest<S> for TokenRequest
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<TokenRequestDto>::from_request(req, state).await {
            Ok(Json(request)) => Ok(Self(request)),
            Err(_) => Err(ApiError::BadRequest),
        }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/j", get(page))
        .route("/api/rooms", post(create_room))
        .route("/api/token", post(token))
        .with_state(state)
}

/// Заглушка для людей, открывших ссылку в браузере.
async fn page() -> impl IntoResponse {
    let html = format!(
        "<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\"><title>{APP_NAME}</title></head>\
         <body style=\"font-family:sans-serif;padding:2rem\"><h1>{APP_NAME}</h1>\
         <p>Откройте эту ссылку в приложении {APP_NAME}.</p></body></html>"
    );
    ([(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")], html)
}

fn authorize(cfg: &Config, headers: &HeaderMap) -> Result<(), ApiError> {
    let value = headers.get("authorization").and_then(|value| value.to_str().ok());
    let secret = value.and_then(|value| value.strip_prefix("Bearer "));
    match secret {
        Some(secret) if secret_matches(&cfg.organizer_secret, secret) => Ok(()),
        _ => Err(ApiError::Unauthorized),
    }
}

/// Сравнивает секреты за постоянное время: по длительности ответа нельзя подобрать секрет.
fn secret_matches(expected: &str, actual: &str) -> bool {
    let (expected, actual) = (expected.as_bytes(), actual.as_bytes());
    expected.len() == actual.len()
        && expected.iter().zip(actual).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

async fn create_room(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<RoomResponse>, ApiError> {
    authorize(&state.cfg, &headers)?;
    let invite = new_invite(&state.cfg, now_unix());
    let url = invite.to_url(&state.cfg.public_url).map_err(|_| ApiError::BadRequest)?;
    let expires = SystemTime::UNIX_EPOCH + Duration::from_secs(invite.expires_at);
    Ok(Json(RoomResponse { url, expires_at: format_rfc3339_seconds(expires).to_string() }))
}

async fn token(
    State(state): State<AppState>,
    TokenRequest(request): TokenRequest,
) -> Result<Json<TokenResponse>, ApiError> {
    let invite =
        Invite::from_parts(&request.room, request.exp, &request.sig).map_err(|_| ApiError::BadRequest)?;
    let tokens = TokenConfig {
        livekit_url: state.cfg.livekit_url.clone(),
        livekit_key: state.cfg.livekit_key.clone(),
        livekit_secret: state.cfg.livekit_secret.clone(),
        token_ttl_secs: state.cfg.token_ttl_secs,
    };
    let response = issue_token(&tokens, &invite, &state.cfg.link_secret, &request.name, now_unix())
        .map_err(|error| match error {
            TokenError::InvalidInvite => ApiError::InvalidInvite,
            TokenError::BadName => ApiError::BadRequest,
            TokenError::TokenSigning => ApiError::RoomUnavailable("не удалось подписать токен".to_string()),
        })?;
    state.gate.ensure(invite.room.clone()).await.map_err(|error| ApiError::RoomUnavailable(error.0))?;
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use base64::Engine;
    use http_body_util::BodyExt;
    use kiotalk_core::invite::parse;
    use tower::ServiceExt;
    use crate::links::now_unix;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const LINK_SECRET: &[u8] = b"link-secret-for-tests";

    struct RecordingGate {
        calls: Arc<AtomicUsize>,
    }

    impl RoomGate for RecordingGate {
        fn ensure(&self, room: String) -> BoxFut<'static, Result<(), RoomError>> {
            assert_eq!(room, "room1");
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    fn test_state(calls: Arc<AtomicUsize>) -> AppState {
        AppState {
            cfg: Arc::new(Config {
                listen: "127.0.0.1:8080".to_string(),
                public_url: "https://voice.example.com".to_string(),
                livekit_url: "wss://voice.example.com".to_string(),
                livekit_api: "http://127.0.0.1:7880".to_string(),
                livekit_key: "key".to_string(),
                livekit_secret: "secret".to_string(),
                link_secret: LINK_SECRET.to_vec(),
                organizer_secret: "org-secret".to_string(),
                link_ttl_secs: 3_600,
                token_ttl_secs: 600,
            }),
            gate: Arc::new(RecordingGate { calls }),
        }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<Value>,
        auth: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(secret) = auth {
            request = request.header("authorization", format!("Bearer {secret}"));
        }
        let body = match body {
            Some(value) => Body::from(value.to_string()),
            None => Body::empty(),
        };
        let response = app.clone().oneshot(request.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    fn jwt_payload(token: &str) -> Value {
        let payload = token.split('.').nth(1).unwrap();
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn token_body(invite: &Invite) -> Value {
        json!({ "room": invite.room, "exp": invite.expires_at, "sig": invite.sig_b64(), "name": "Анна" })
    }

    #[tokio::test]
    async fn rooms_without_secret_is_401() {
        let app = router(test_state(Arc::new(AtomicUsize::new(0))));
        let (status, json) = call(&app, "POST", "/api/rooms", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"], "unauthorized");
    }

    #[tokio::test]
    async fn rooms_with_wrong_secret_is_401() {
        let app = router(test_state(Arc::new(AtomicUsize::new(0))));
        let (status, _) = call(&app, "POST", "/api/rooms", None, Some("nope")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn rooms_with_secret_returns_verifiable_link() {
        let before = now_unix();
        let app = router(test_state(Arc::new(AtomicUsize::new(0))));
        let (status, json) = call(&app, "POST", "/api/rooms", None, Some("org-secret")).await;
        assert_eq!(status, StatusCode::OK);
        let url = json["url"].as_str().unwrap();
        let invite = parse(url).unwrap();
        assert_eq!(invite.verify(LINK_SECRET, before), Ok(()));
        assert!(invite.expires_at >= before + 3_600);
        assert_eq!(invite.key().unwrap().len(), 32);
        assert!(url.starts_with("https://voice.example.com/j#"));
        assert!(json["expires_at"].as_str().unwrap().ends_with('Z'));
    }

    #[tokio::test]
    async fn token_with_broken_sig_is_400() {
        let app = router(test_state(Arc::new(AtomicUsize::new(0))));
        let body = json!({ "room": "room1", "exp": 1, "sig": "***", "name": "Анна" });
        let (status, json) = call(&app, "POST", "/api/token", Some(body), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json["error"], "bad_request");
    }

    #[tokio::test]
    async fn token_with_tampered_room_is_403() {
        let app = router(test_state(Arc::new(AtomicUsize::new(0))));
        let mut body = token_body(&Invite::create("room1", now_unix() + 600, [9; 32], LINK_SECRET));
        body["room"] = json!("room2");
        let (status, json) = call(&app, "POST", "/api/token", Some(body), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(json["error"], "invalid_invite");
    }

    #[tokio::test]
    async fn token_for_expired_link_is_403() {
        let app = router(test_state(Arc::new(AtomicUsize::new(0))));
        let body = token_body(&Invite::create("room1", now_unix(), [9; 32], LINK_SECRET));
        let (status, _) = call(&app, "POST", "/api/token", Some(body), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn token_with_blank_name_is_400() {
        let app = router(test_state(Arc::new(AtomicUsize::new(0))));
        let mut body = token_body(&Invite::create("room1", now_unix() + 600, [9; 32], LINK_SECRET));
        body["name"] = json!("  ");
        let (status, _) = call(&app, "POST", "/api/token", Some(body), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn token_with_valid_link_returns_token_and_creates_room() {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = router(test_state(Arc::clone(&calls)));
        let invite = Invite::create("room1", now_unix() + 600, [9; 32], LINK_SECRET);
        let (status, json) = call(&app, "POST", "/api/token", Some(token_body(&invite)), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["url"], "wss://voice.example.com");
        let payload = jwt_payload(json["token"].as_str().unwrap());
        assert_eq!(payload["video"]["room"], "room1");
        assert_eq!(payload["video"]["roomJoin"], true);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn token_with_invalid_json_is_400() {
        let app = router(test_state(Arc::new(AtomicUsize::new(0))));
        let request = Request::builder()
            .method("POST")
            .uri("/api/token")
            .header("content-type", "application/json")
            .body(Body::from("{это не json"))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn token_with_missing_field_is_400() {
        let app = router(test_state(Arc::new(AtomicUsize::new(0))));
        let body = json!({ "room": "room1", "exp": 1, "sig": "x" });
        let (status, json) = call(&app, "POST", "/api/token", Some(body), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json["error"], "bad_request");
    }

    #[test]
    fn secret_matches_only_identical_secrets() {
        assert!(secret_matches("organizer", "organizer"));
        assert!(!secret_matches("organizer", "organize"));
        assert!(!secret_matches("organizer", "organizers"));
        assert!(!secret_matches("organizer", "organizeS"));
    }
}
