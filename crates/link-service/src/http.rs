use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use livekit_api::services::room::CreateRoomOptions;
use livekit_api::services::{LiveKitApi, ServerError, ServerErrorCode, ServiceError};
use livekit_protocol as proto;
use serde::{Deserialize, Serialize};

use kiotalk_core::link::Link;
use kiotalk_core::APP_NAME;

use crate::{
    config::Config,
    ident::{random_id, random_key, random_link_secret},
    store::{self, DEFAULT_ROOM_ID, DEFAULT_ROOM_NAME, StoredRoom, StoredServer, Store},
    tokens::{TokenConfig, TokenError, TokenResponse, issue_token},
};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug)]
pub struct RoomError(pub String);

/// Комнаты на сервере LiveKit: создание и участники. В тестах подменяется.
pub trait RoomGate: Send + Sync {
    /// Создаёт комнату или убеждается, что она уже есть.
    fn ensure(&self, room: String) -> BoxFut<'static, Result<(), RoomError>>;
    /// Участники комнаты по Room API. Комнаты LiveKit ещё нет — пустой список.
    fn participants(&self, room: String) -> BoxFut<'static, Result<Vec<proto::ParticipantInfo>, RoomError>>;
}

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub gate: Arc<dyn RoomGate>,
    pub store: Arc<dyn Store>,
}

#[derive(Deserialize)]
pub struct CreateServerRequestDto {
    pub name: String,
}

#[derive(Deserialize)]
pub struct TokenRequestDto {
    pub name: String,
}

#[derive(Serialize)]
pub struct RoomDto {
    pub id: String,
    pub name: String,
}

impl From<StoredRoom> for RoomDto {
    fn from(room: StoredRoom) -> Self {
        Self { id: room.id, name: room.name }
    }
}

/// Ответ `POST /api/servers`. Ссылка показывается один раз: в базе остаётся только её хеш.
#[derive(Serialize)]
pub struct CreatedServerResponse {
    pub id: String,
    pub name: String,
    pub url: String,
    pub rooms: Vec<RoomDto>,
}

#[derive(Serialize)]
pub struct ServerDto {
    pub id: String,
    pub name: String,
}

/// Ответ `GET /api/server`.
#[derive(Serialize)]
pub struct ServerResponse {
    pub server: ServerDto,
    pub rooms: Vec<RoomDto>,
}

#[derive(Serialize)]
pub struct ParticipantDto {
    pub identity: String,
    pub name: String,
    pub microphone_on: bool,
    pub screen_on: bool,
}

/// Ответ `GET /api/rooms/<комната>/participants`.
#[derive(Serialize)]
pub struct ParticipantsResponse {
    pub participants: Vec<ParticipantDto>,
}

impl From<proto::ParticipantInfo> for ParticipantDto {
    fn from(info: proto::ParticipantInfo) -> Self {
        // Включён трек с таким источником и не выключен.
        let on = |source| info.tracks.iter().any(|track| track.source() == source && !track.muted);
        Self {
            identity: info.identity,
            name: info.name,
            microphone_on: on(proto::TrackSource::Microphone),
            screen_on: on(proto::TrackSource::ScreenShare),
        }
    }
}

pub enum ApiError {
    Unauthorized,
    BadRequest,
    InvalidLink,
    UnknownRoom,
    /// LiveKit или база не ответили; в значении — причина.
    RoomUnavailable(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, detail) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized", String::new()),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "bad_request", String::new()),
            Self::InvalidLink => (StatusCode::FORBIDDEN, "invalid_link", String::new()),
            Self::UnknownRoom => (StatusCode::NOT_FOUND, "unknown_room", String::new()),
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

/// Создаёт комнаты и читает участников через Server API LiveKit.
pub struct LiveKitGate {
    pub api: Arc<LiveKitApi>,
}

/// Настройки комнаты LiveKit: закрывается через 5 минут пустой, предела участников нет.
/// Следующая выдача токена создаёт закрывшуюся комнату заново.
fn room_options() -> CreateRoomOptions {
    CreateRoomOptions { empty_timeout: 300, ..Default::default() }
}

/// Комнаты LiveKit ещё нет — пустой список, а не ошибка: первое подключение создаст её.
fn listed(result: Result<Vec<proto::ParticipantInfo>, ServiceError>) -> Result<Vec<proto::ParticipantInfo>, RoomError> {
    match result {
        Ok(participants) => Ok(participants),
        Err(ServiceError::Twirp(ServerError::Twirp(code))) if code.code == ServerErrorCode::NOT_FOUND => Ok(Vec::new()),
        Err(error) => Err(RoomError(error.to_string())),
    }
}

impl RoomGate for LiveKitGate {
    fn ensure(&self, room: String) -> BoxFut<'static, Result<(), RoomError>> {
        let api = Arc::clone(&self.api);
        Box::pin(async move {
            match api.room().create_room(&room, room_options()).await {
                Ok(_) => Ok(()),
                // Комната уже создана: так бывает при каждой выдаче токена после первой.
                Err(ServiceError::Twirp(ServerError::Twirp(code))) if code.code == ServerErrorCode::ALREADY_EXISTS => {
                    Ok(())
                }
                Err(error) => Err(RoomError(error.to_string())),
            }
        })
    }

    fn participants(&self, room: String) -> BoxFut<'static, Result<Vec<proto::ParticipantInfo>, RoomError>> {
        let api = Arc::clone(&self.api);
        Box::pin(async move { listed(api.room().list_participants(&room).await) })
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/j", get(page))
        .route("/api/servers", post(create_server))
        .route("/api/server", get(server))
        .route("/api/rooms/{room}/participants", get(participants))
        .route("/api/rooms/{room}/token", post(token))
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

/// Секрет из заголовка `Authorization: Bearer …`.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get("authorization").and_then(|value| value.to_str().ok());
    value.and_then(|value| value.strip_prefix("Bearer "))
}

/// Организатор: тот, кто предъявил секрет организатора.
fn authorize(cfg: &Config, headers: &HeaderMap) -> Result<(), ApiError> {
    match bearer(headers) {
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

/// Участник: тот, кто предъявил секрет ссылки. Секрета нет в базе — 403 `invalid_link`,
/// других отказов по ссылке нет: у неё нет ни срока, ни отзыва.
fn server_for(state: &AppState, headers: &HeaderMap) -> Result<StoredServer, ApiError> {
    let secret = bearer(headers).ok_or(ApiError::InvalidLink)?;
    state.store.server_by_link(&store::link_hash(secret)).map_err(storage_error)?.ok_or(ApiError::InvalidLink)
}

fn storage_error(error: store::StoreError) -> ApiError {
    log::error!("база сервиса ссылок: {error}");
    ApiError::RoomUnavailable(format!("база данных: {error}"))
}

/// Комната сервера по идентификатору из пути.
fn room_of<'a>(server: &'a StoredServer, id: &str) -> Result<&'a StoredRoom, ApiError> {
    server.rooms.iter().find(|room| room.id == id).ok_or(ApiError::UnknownRoom)
}

/// Имя комнаты LiveKit: `<id сервера>-<id комнаты>`. Техническое: пользователь его не видит.
fn livekit_room_name(server_id: &str, room_id: &str) -> String {
    format!("{server_id}-{room_id}")
}

/// Имя участника или сервера: от 1 до 64 символов после отбрасывания пробелов.
fn name_is_valid(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name.chars().count() <= 64
}

async fn create_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<CreatedServerResponse>, ApiError> {
    authorize(&state.cfg, &headers)?;
    let request: CreateServerRequestDto = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
    if !name_is_valid(&request.name) {
        return Err(ApiError::BadRequest);
    }
    let secret = random_link_secret();
    let server = StoredServer {
        id: random_id(),
        name: request.name.trim().to_string(),
        key: random_key(),
        rooms: vec![StoredRoom { id: DEFAULT_ROOM_ID.to_string(), name: DEFAULT_ROOM_NAME.to_string() }],
    };
    state.store.create_server(&server, &store::link_hash(&secret), store::now_unix()).map_err(storage_error)?;
    let link = Link { base: state.cfg.public_url.clone(), secret };
    let StoredServer { id, name, rooms, .. } = server;
    Ok(Json(CreatedServerResponse { id, name, url: link.url(), rooms: rooms.into_iter().map(RoomDto::from).collect() }))
}

/// Проверка ссылки: читает только базу, ничего не создаёт.
async fn server(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<ServerResponse>, ApiError> {
    let stored = server_for(&state, &headers)?;
    let response = ServerResponse {
        server: ServerDto { id: stored.id.clone(), name: stored.name.clone() },
        rooms: stored.rooms.iter().cloned().map(RoomDto::from).collect(),
    };
    Ok(Json(response))
}

async fn participants(
    State(state): State<AppState>,
    Path(room): Path<String>,
    headers: HeaderMap,
) -> Result<Json<ParticipantsResponse>, ApiError> {
    let stored = server_for(&state, &headers)?;
    room_of(&stored, &room)?;
    let asked = livekit_room_name(&stored.id, &room);
    let listed = state.gate.participants(asked).await.map_err(|error| ApiError::RoomUnavailable(error.0))?;
    Ok(Json(ParticipantsResponse { participants: listed.into_iter().map(ParticipantDto::from).collect() }))
}

/// Порядок проверок: ссылка, комната, имя, затем комната LiveKit и токен.
async fn token(
    State(state): State<AppState>,
    Path(room): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<TokenResponse>, ApiError> {
    let stored = server_for(&state, &headers)?;
    room_of(&stored, &room)?;
    let request: TokenRequestDto = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
    if !name_is_valid(&request.name) {
        return Err(ApiError::BadRequest);
    }
    let livekit_room = livekit_room_name(&stored.id, &room);
    state.gate.ensure(livekit_room.clone()).await.map_err(|error| ApiError::RoomUnavailable(error.0))?;
    let tokens = TokenConfig {
        livekit_url: state.cfg.livekit_url.clone(),
        livekit_key: state.cfg.livekit_key.clone(),
        livekit_secret: state.cfg.livekit_secret.clone(),
        token_ttl_secs: state.cfg.token_ttl_secs,
    };
    let response = issue_token(&tokens, &livekit_room, &stored.key, request.name.trim()).map_err(|error| match error {
        TokenError::TokenSigning => ApiError::RoomUnavailable("не удалось подписать токен".to_string()),
    })?;
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    use http_body_util::BodyExt;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use tower::ServiceExt;

    use crate::sqlite::SqliteStore;
    use serde_json::{Value, json};

    const ORGANIZER: &str = "org-secret";

    /// Комнаты LiveKit подменой: помнит запросы, отдаёт заготовленных участников.
    #[derive(Default)]
    struct FakeGate {
        ensured: AtomicUsize,
        ensure_fails: AtomicBool,
        participants_fail: AtomicBool,
        /// Имена комнат LiveKit, о которых спрашивали, в порядке запросов.
        asked: Mutex<Vec<String>>,
        participants: Mutex<Vec<proto::ParticipantInfo>>,
    }

    impl RoomGate for FakeGate {
        fn ensure(&self, room: String) -> BoxFut<'static, Result<(), RoomError>> {
            self.ensured.fetch_add(1, Ordering::SeqCst);
            self.asked.lock().unwrap().push(room);
            let failed = self.ensure_fails.load(Ordering::SeqCst);
            Box::pin(async move {
                if failed {
                    Err(RoomError("livekit не ответил".to_string()))
                } else {
                    Ok(())
                }
            })
        }

        fn participants(&self, room: String) -> BoxFut<'static, Result<Vec<proto::ParticipantInfo>, RoomError>> {
            self.asked.lock().unwrap().push(room);
            let answer = match self.participants_fail.load(Ordering::SeqCst) {
                true => Err(RoomError("livekit не ответил".to_string())),
                false => Ok(self.participants.lock().unwrap().clone()),
            };
            Box::pin(async move { answer })
        }
    }

    /// Приложение с базой в памяти и подменой LiveKit.
    fn test_app() -> (Router, Arc<FakeGate>, Arc<SqliteStore>) {
        let gate = Arc::new(FakeGate::default());
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let cfg = Arc::new(Config {
            listen: "127.0.0.1:8080".to_string(),
            public_url: "https://voice.example.com".to_string(),
            livekit_url: "wss://voice.example.com".to_string(),
            livekit_api: "http://127.0.0.1:7880".to_string(),
            livekit_key: "key".to_string(),
            livekit_secret: "secret".to_string(),
            organizer_secret: ORGANIZER.to_string(),
            token_ttl_secs: 600,
            db: String::new(),
        });
        let app = router(AppState { cfg, gate: gate.clone(), store: store.clone() });
        (app, gate, store)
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

    /// Создаёт сервер «Штаб» организатором и возвращает ответ сервиса.
    async fn create(app: &Router, name: &str) -> Value {
        let (status, json) = call(app, "POST", "/api/servers", Some(json!({ "name": name })), Some(ORGANIZER)).await;
        assert_eq!(status, StatusCode::OK, "{json}");
        json
    }

    /// Создаёт сервер и возвращает ответ и секрет ссылки из него.
    async fn create_with_secret(app: &Router) -> (Value, String) {
        let created = create(app, "Штаб").await;
        let secret = Link::parse(created["url"].as_str().unwrap()).unwrap().secret;
        (created, secret)
    }

    fn participant(identity: &str, name: &str, source: proto::TrackSource, muted: bool) -> proto::ParticipantInfo {
        proto::ParticipantInfo {
            identity: identity.to_string(),
            name: name.to_string(),
            tracks: vec![proto::TrackInfo { source: source as i32, muted, ..Default::default() }],
            ..Default::default()
        }
    }

    fn jwt_payload(token: &str) -> Value {
        let payload = token.split('.').nth(1).unwrap();
        let bytes = B64.decode(payload).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn servers_without_secret_is_401() {
        let (app, _, _) = test_app();
        let (status, json) = call(&app, "POST", "/api/servers", Some(json!({ "name": "Штаб" })), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"], "unauthorized");
    }

    #[tokio::test]
    async fn servers_with_wrong_secret_is_401() {
        let (app, _, store) = test_app();
        let (status, json) = call(&app, "POST", "/api/servers", Some(json!({ "name": "Штаб" })), Some("nope")).await;
        assert_eq!((status, json["error"].clone()), (StatusCode::UNAUTHORIZED, json!("unauthorized")));
        assert_eq!(store.server_by_link(&store::link_hash("nope")).unwrap(), None);
    }

    #[tokio::test]
    async fn link_secret_does_not_create_servers() {
        let (app, _, _) = test_app();
        let (_, secret) = create_with_secret(&app).await;
        let (status, _) = call(&app, "POST", "/api/servers", Some(json!({ "name": "Ещё" })), Some(&secret)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "секрет ссылки открывает вход, но не создание");
    }

    #[tokio::test]
    async fn created_link_opens_its_server() {
        let (app, _, _) = test_app();
        let (created, secret) = create_with_secret(&app).await;
        // Ссылка, которую вернул сервис, читается клиентом.
        let link = Link::parse(created["url"].as_str().unwrap()).unwrap();
        assert_eq!(link, Link { base: "https://voice.example.com".to_string(), secret: secret.clone() });
        assert_eq!(created["name"], "Штаб");
        assert_eq!(created["rooms"], json!([{ "id": "default", "name": "Default" }]), "комната одна — Default");
        let (status, server) = call(&app, "GET", "/api/server", None, Some(&secret)).await;
        assert_eq!(status, StatusCode::OK, "{server}");
        assert_eq!(server["server"], json!({ "id": created["id"], "name": "Штаб" }));
        assert_eq!(server["rooms"], json!([{ "id": "default", "name": "Default" }]));
    }

    #[tokio::test]
    async fn creation_stores_the_hash_of_the_secret() {
        let (app, _, store) = test_app();
        let (created, secret) = create_with_secret(&app).await;
        // Сервер находится по SHA-256 секрета — значит, в базе лежит хеш, а не секрет.
        let stored = store.server_by_link(&store::link_hash(&secret)).unwrap().expect("сервер найден по хешу ссылки");
        assert_eq!(stored.id, created["id"].as_str().unwrap());
        assert_eq!(stored.key.len(), 32);
        assert_eq!(stored.rooms.len(), 1, "комната одна");
        assert_eq!((stored.rooms[0].id.as_str(), stored.rooms[0].name.as_str()), ("default", "Default"));
        assert_eq!(store.server_by_link(&store::link_hash("Kl9mNopQrSt8Uv7Wx6Yz5Q")).unwrap(), None);
    }

    #[tokio::test]
    async fn checking_a_link_reads_only_the_database() {
        let (app, gate, _) = test_app();
        let (_, secret) = create_with_secret(&app).await;
        for _ in 0..2 {
            let (status, _) = call(&app, "GET", "/api/server", None, Some(&secret)).await;
            assert_eq!(status, StatusCode::OK);
        }
        assert_eq!(gate.ensured.load(Ordering::SeqCst), 0, "проверка ссылки не создаёт комнату LiveKit");
        assert!(gate.asked.lock().unwrap().is_empty(), "в LiveKit не ходили");
    }

    #[tokio::test]
    async fn unknown_link_is_403() {
        let (app, gate, _) = test_app();
        for auth in [None, Some("nope"), Some("Kl9mNopQrSt8Uv7Wx6Yz5Q"), Some("")] {
            let (status, json) = call(&app, "GET", "/api/server", None, auth).await;
            assert_eq!((status, json["error"].clone()), (StatusCode::FORBIDDEN, json!("invalid_link")), "секрет {auth:?}");
        }
        assert!(gate.asked.lock().unwrap().is_empty(), "по неверной ссылке в LiveKit не ходили");
    }

    #[tokio::test]
    async fn participants_come_from_the_room_api() {
        let (app, gate, _) = test_app();
        let (created, secret) = create_with_secret(&app).await;
        *gate.participants.lock().unwrap() = vec![
            participant("p_a", "Анна", proto::TrackSource::Microphone, false),
            participant("p_b", "Борис", proto::TrackSource::ScreenShare, false),
            participant("p_v", "Вера", proto::TrackSource::Microphone, true),
        ];
        let (status, json) = call(&app, "GET", "/api/rooms/default/participants", None, Some(&secret)).await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(
            json["participants"],
            json!([
                { "identity": "p_a", "name": "Анна", "microphone_on": true, "screen_on": false },
                { "identity": "p_b", "name": "Борис", "microphone_on": false, "screen_on": true },
                { "identity": "p_v", "name": "Вера", "microphone_on": false, "screen_on": false },
            ])
        );
        // Спрошена комната LiveKit этого сервера: `<id сервера>-<id комнаты>`.
        let livekit_room = format!("{}-default", created["id"].as_str().unwrap());
        assert_eq!(*gate.asked.lock().unwrap(), [livekit_room]);
    }

    #[tokio::test]
    async fn participants_are_empty_while_the_livekit_room_does_not_exist() {
        let (app, _, _) = test_app();
        let (_, secret) = create_with_secret(&app).await;
        let (status, json) = call(&app, "GET", "/api/rooms/default/participants", None, Some(&secret)).await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["participants"], json!([]));
    }

    #[tokio::test]
    async fn participants_are_503_when_livekit_does_not_answer() {
        let (app, gate, _) = test_app();
        let (_, secret) = create_with_secret(&app).await;
        gate.participants_fail.store(true, Ordering::SeqCst);
        let (status, json) = call(&app, "GET", "/api/rooms/default/participants", None, Some(&secret)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json["error"], "room_unavailable");
        assert!(json["detail"].is_string(), "у 503 есть поле detail: {json}");
    }

    #[tokio::test]
    async fn token_carries_the_key_and_grants_and_ensures_the_room() {
        let (app, gate, store) = test_app();
        let (created, secret) = create_with_secret(&app).await;
        let (status, json) =
            call(&app, "POST", "/api/rooms/default/token", Some(json!({ "name": "Анна" })), Some(&secret)).await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["url"], "wss://voice.example.com");
        let livekit_room = format!("{}-default", created["id"].as_str().unwrap());
        let payload = jwt_payload(json["token"].as_str().unwrap());
        assert_eq!(payload["video"]["room"], livekit_room.as_str());
        assert_eq!(payload["video"]["roomJoin"], true);
        assert_eq!(payload["video"]["canPublish"], true);
        assert_eq!(payload["video"]["canSubscribe"], true);
        assert_eq!(payload["video"]["canPublishData"], true);
        assert_eq!(payload["name"], "Анна");
        assert!(payload["sub"].as_str().is_some_and(|identity| identity.starts_with("p_")), "случайный идентификатор");
        // Ключ шифрования едет с токеном: тот самый, что лежит в базе.
        assert_eq!(json["key"].as_str().unwrap().len(), 43, "32 байта в base64url без заполнения");
        let stored = store.server_by_link(&store::link_hash(&secret)).unwrap().unwrap();
        assert_eq!(json["key"], B64.encode(stored.key));
        assert_eq!(*gate.asked.lock().unwrap(), [livekit_room], "комната LiveKit создана при выдаче токена");
    }

    #[tokio::test]
    async fn token_is_503_when_the_livekit_room_cannot_be_ensured() {
        let (app, gate, _) = test_app();
        let (_, secret) = create_with_secret(&app).await;
        gate.ensure_fails.store(true, Ordering::SeqCst);
        let (status, json) =
            call(&app, "POST", "/api/rooms/default/token", Some(json!({ "name": "Анна" })), Some(&secret)).await;
        assert_eq!((status, json["error"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!("room_unavailable")));
    }

    #[tokio::test]
    async fn refusals_are_checked_in_order_link_room_name() {
        let (app, gate, _) = test_app();
        let (_, secret) = create_with_secret(&app).await;
        // Ссылка: неизвестный секрет — 403, даже с испорченным телом.
        let (status, json) = call(&app, "POST", "/api/rooms/default/token", None, Some("nope")).await;
        assert_eq!((status, json["error"].clone()), (StatusCode::FORBIDDEN, json!("invalid_link")));
        let (status, json) = call(&app, "GET", "/api/rooms/default/participants", None, Some("nope")).await;
        assert_eq!((status, json["error"].clone()), (StatusCode::FORBIDDEN, json!("invalid_link")));
        // Комната: не из списка комнат сервера — 404.
        let (status, json) = call(&app, "POST", "/api/rooms/other/token", Some(json!({ "name": "Анна" })), Some(&secret)).await;
        assert_eq!((status, json["error"].clone()), (StatusCode::NOT_FOUND, json!("unknown_room")));
        let (status, json) = call(&app, "GET", "/api/rooms/other/participants", None, Some(&secret)).await;
        assert_eq!((status, json["error"].clone()), (StatusCode::NOT_FOUND, json!("unknown_room")));
        // Имя: пустое, из пробелов и длиннее 64 символов — 400; без тела и с не-JSON — тоже.
        for body in [json!({ "name": "" }), json!({ "name": "   " }), json!({ "name": "я".repeat(65) })] {
            let (status, json) = call(&app, "POST", "/api/rooms/default/token", Some(body), Some(&secret)).await;
            assert_eq!((status, json["error"].clone()), (StatusCode::BAD_REQUEST, json!("bad_request")));
        }
        for body in [None, Some(json!("не json"))] {
            let (status, _) = call(&app, "POST", "/api/rooms/default/token", body, Some(&secret)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        // Поля срока нет ни в одном ответе: у ссылки и токена его больше нет.
        let (_, server) = call(&app, "GET", "/api/server", None, Some(&secret)).await;
        let (_, created) = call(&app, "POST", "/api/servers", Some(json!({ "name": "Ещё" })), Some(ORGANIZER)).await;
        assert!(!server.to_string().contains("expires") && !created.to_string().contains("expires"), "{server} {created}");
        // До верного имени в LiveKit не ходили.
        assert!(gate.asked.lock().unwrap().is_empty(), "{:?}", gate.asked.lock().unwrap());
    }

    #[tokio::test]
    async fn create_rejects_blank_and_long_names() {
        let (app, gate, _) = test_app();
        for name in ["", "   ", &"я".repeat(65)] {
            let (status, json) = call(&app, "POST", "/api/servers", Some(json!({ "name": name })), Some(ORGANIZER)).await;
            assert_eq!((status, json["error"].clone()), (StatusCode::BAD_REQUEST, json!("bad_request")), "имя {name:?}");
        }
        for body in [None, Some(json!({ "name": 7 })), Some(json!("не json"))] {
            let (status, _) = call(&app, "POST", "/api/servers", body, Some(ORGANIZER)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        // Граничное имя из 64 символов проходит, пробелы по краям отбрасываются.
        let created = create(&app, &format!(" {} ", "я".repeat(64))).await;
        assert_eq!(created["name"], "я".repeat(64));
        assert!(gate.asked.lock().unwrap().is_empty(), "создание сервера не трогает LiveKit");
    }

    #[test]
    fn room_options_close_an_empty_room_after_five_minutes_without_a_limit() {
        let options = room_options();
        assert_eq!(options.empty_timeout, 300);
        assert_eq!(options.max_participants, 0, "предел участников не задаётся");
    }

    #[test]
    fn missing_livekit_room_is_an_empty_list() {
        let code = |code: &str| {
            ServiceError::Twirp(ServerError::Twirp(ServerErrorCode {
                code: code.to_string(),
                msg: "room not found".to_string(),
                meta: Default::default(),
            }))
        };
        assert_eq!(listed(Err(code(ServerErrorCode::NOT_FOUND))).unwrap(), Vec::<proto::ParticipantInfo>::new());
        assert!(listed(Err(code(ServerErrorCode::INTERNAL))).is_err(), "другая ошибка LiveKit — не пустой список");
        assert!(listed(Err(ServiceError::Env(std::env::VarError::NotPresent))).is_err());
        assert_eq!(listed(Ok(Vec::new())).unwrap(), Vec::<proto::ParticipantInfo>::new());
    }

    #[test]
    fn participant_flags_follow_unmuted_tracks() {
        let sound_of_share = proto::ParticipantInfo {
            tracks: vec![proto::TrackInfo {
                source: proto::TrackSource::ScreenShareAudio as i32,
                muted: false,
                ..Default::default()
            }],
            ..Default::default()
        };
        let dto = ParticipantDto::from(sound_of_share);
        assert!(!dto.microphone_on && !dto.screen_on, "звук показа — не показ и не микрофон");
        let muted = participant("p_v", "Вера", proto::TrackSource::ScreenShare, true);
        assert!(!ParticipantDto::from(muted).screen_on, "выключенный трек считается выключенным");
    }

    #[test]
    fn names_are_1_to_64_characters_after_trimming() {
        assert!(name_is_valid(" Анна "));
        assert!(name_is_valid(&"я".repeat(64)));
        assert!(!name_is_valid("   "));
        assert!(!name_is_valid(&"я".repeat(65)));
    }

    #[test]
    fn secret_matches_only_identical_secrets() {
        assert!(secret_matches("organizer", "organizer"));
        assert!(!secret_matches("organizer", "organize"));
        assert!(!secret_matches("organizer", "organizers"));
        assert!(!secret_matches("organizer", "organizeS"));
    }
}
