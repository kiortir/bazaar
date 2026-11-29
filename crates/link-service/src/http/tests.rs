//! Тесты HTTP: маршруты, проверки секретов, ошибки хранилища; `LiveKit` подменяется
//! заглушкой `RoomGate`.

use livekit_api::services::{ServerError, ServerErrorCode, ServiceError};
use livekit_protocol as proto;

use super::dto::ParticipantDto;
use super::gate::{BoxFut, RoomError, RoomGate, listed, room_options};
use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use http_body_util::BodyExt;
use std::collections::HashMap;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use tower::ServiceExt;

use crate::auth::{LoginLimiter, PasswordIdentity, SESSION_TOUCH_SECS, SESSION_TTL_SECS, hash_password};
use crate::sqlite::SqliteStore;
use crate::store::{StoredAccount, StoredSession, now_unix, session_token_hash};
use serde_json::{Value, json};

const ORGANIZER: &str = "org-secret";

/// Комнаты `LiveKit` подменой: помнит запросы, отдаёт заготовленных участников.
#[derive(Default)]
struct FakeGate {
    ensured: AtomicUsize,
    ensure_fails: AtomicBool,
    participants_fail: AtomicBool,
    /// Имена комнат `LiveKit`, о которых спрашивали, в порядке запросов.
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
        let answer = if self.participants_fail.load(Ordering::SeqCst) {
            Err(RoomError("livekit не ответил".to_string()))
        } else {
            Ok(self.participants.lock().unwrap().clone())
        };
        Box::pin(async move { answer })
    }
}

/// Приложение с базой в памяти, подменой `LiveKit` и способом входа «пароль».
fn test_app() -> (Router, Arc<FakeGate>, Arc<SqliteStore>, Arc<LoginLimiter>) {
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
    let limiter = Arc::new(LoginLimiter::new(
        3,
        Duration::from_millis(1),
        Duration::from_millis(5),
        10_000,
    ));
    let app = router(AppState {
        cfg,
        gate: gate.clone(),
        store: store.clone(),
        identity: Arc::new(PasswordIdentity::new(store.clone() as Arc<dyn Store>)),
        limiter: limiter.clone(),
    });
    (app, gate, store, limiter)
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>, auth: Option<&str>) -> (StatusCode, Value) {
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

const PASSWORD: &str = "parol-12345";
const NEW_PASSWORD: &str = "новый-пароль-123";

/// Учётка для сеяния: логин и хеш пароля на выбор теста.
fn account(username: &str, password_hash: &str) -> StoredAccount {
    StoredAccount {
        id: "019543c0-0000-7000-8000-000000000001".to_string(),
        username: username.to_string(),
        display_name: "Анна".to_string(),
        password_hash: password_hash.to_string(),
        is_admin: false,
    }
}

/// Приложение с одной сеянной учёткой `anna` (или другим логином).
/// Четвёрка — как у `test_app`, чтобы тесты разбирали их одинаково.
fn seeded_app(username: &str) -> (Router, Arc<FakeGate>, Arc<SqliteStore>, Arc<LoginLimiter>) {
    let (app, gate, store, limiter) = test_app();
    store
        .create_account(&account(username, &hash_password(PASSWORD).unwrap()), 0)
        .unwrap();
    (app, gate, store, limiter)
}

/// Приложение с сеянным администратором `root`; возвращает его токен сессии.
async fn admin_app() -> (Router, String) {
    let (app, _, store, _) = test_app();
    store
        .create_account(
            &StoredAccount {
                id: "019543c0-0000-7000-8000-000000000002".to_string(),
                username: "root".to_string(),
                display_name: "Админ".to_string(),
                password_hash: hash_password(PASSWORD).unwrap(),
                is_admin: true,
            },
            0,
        )
        .unwrap();
    let token = login_token(&app, "root", PASSWORD).await;
    (app, token)
}

/// Запрос входа: статус и тело.
async fn login(app: &Router, username: &str, password: &str) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/api/login",
        Some(json!({ "username": username, "password": password })),
        None,
    )
    .await
}

/// Токен успешного входа.
async fn login_token(app: &Router, username: &str, password: &str) -> String {
    let (status, json) = login(app, username, password).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    json["token"].as_str().unwrap().to_string()
}

/// Создаёт сервер «Штаб» организатором и возвращает ответ сервиса.
async fn create(app: &Router, name: &str) -> Value {
    let (status, json) = call(
        app,
        "POST",
        "/api/servers",
        Some(json!({ "name": name })),
        Some(ORGANIZER),
    )
    .await;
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
        tracks: vec![proto::TrackInfo {
            source: source as i32,
            muted,
            ..Default::default()
        }],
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
    let (app, _, _, _) = test_app();
    let (status, json) = call(&app, "POST", "/api/servers", Some(json!({ "name": "Штаб" })), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(json["error"], "unauthorized");
}

#[tokio::test]
async fn servers_with_wrong_secret_is_401() {
    let (app, _, store, _) = test_app();
    let (status, json) = call(
        &app,
        "POST",
        "/api/servers",
        Some(json!({ "name": "Штаб" })),
        Some("nope"),
    )
    .await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::UNAUTHORIZED, json!("unauthorized"))
    );
    assert_eq!(store.server_by_link(&store::link_hash("nope")).unwrap(), None);
}

#[tokio::test]
async fn link_secret_does_not_create_servers() {
    let (app, _, _, _) = test_app();
    let (_, secret) = create_with_secret(&app).await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/servers",
        Some(json!({ "name": "Ещё" })),
        Some(&secret),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "секрет ссылки открывает вход, но не создание"
    );
}

#[tokio::test]
async fn created_link_opens_its_server() {
    let (app, _, _, _) = test_app();
    let (created, secret) = create_with_secret(&app).await;
    // Ссылка, которую вернул сервис, читается клиентом.
    let link = Link::parse(created["url"].as_str().unwrap()).unwrap();
    assert_eq!(
        link,
        Link {
            base: "https://voice.example.com".to_string(),
            secret: secret.clone()
        }
    );
    assert_eq!(created["name"], "Штаб");
    assert_eq!(
        created["rooms"],
        json!([{ "id": "default", "name": "Default" }]),
        "комната одна — Default"
    );
    let (status, server) = call(&app, "GET", "/api/server", None, Some(&secret)).await;
    assert_eq!(status, StatusCode::OK, "{server}");
    assert_eq!(server["server"], json!({ "id": created["id"], "name": "Штаб" }));
    assert_eq!(server["rooms"], json!([{ "id": "default", "name": "Default" }]));
}

#[tokio::test]
async fn creation_stores_the_hash_of_the_secret() {
    let (app, _, store, _) = test_app();
    let (created, secret) = create_with_secret(&app).await;
    // Сервер находится по SHA-256 секрета — значит, в базе лежит хеш, а не секрет.
    let stored = store
        .server_by_link(&store::link_hash(&secret))
        .unwrap()
        .expect("сервер найден по хешу ссылки");
    assert_eq!(stored.id, created["id"].as_str().unwrap());
    assert_eq!(stored.key.len(), 32);
    assert_eq!(stored.rooms.len(), 1, "комната одна");
    assert_eq!(
        (stored.rooms[0].id.as_str(), stored.rooms[0].name.as_str()),
        ("default", "Default")
    );
    assert_eq!(
        store
            .server_by_link(&store::link_hash("Kl9mNopQrSt8Uv7Wx6Yz5Q"))
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn checking_a_link_reads_only_the_database() {
    let (app, gate, _, _) = test_app();
    let (_, secret) = create_with_secret(&app).await;
    for _ in 0..2 {
        let (status, _) = call(&app, "GET", "/api/server", None, Some(&secret)).await;
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(
        gate.ensured.load(Ordering::SeqCst),
        0,
        "проверка ссылки не создаёт комнату LiveKit"
    );
    assert!(gate.asked.lock().unwrap().is_empty(), "в LiveKit не ходили");
}

#[tokio::test]
async fn unknown_link_is_403() {
    let (app, gate, _, _) = test_app();
    for auth in [None, Some("nope"), Some("Kl9mNopQrSt8Uv7Wx6Yz5Q"), Some("")] {
        let (status, json) = call(&app, "GET", "/api/server", None, auth).await;
        assert_eq!(
            (status, json["error"].clone()),
            (StatusCode::FORBIDDEN, json!("invalid_link")),
            "секрет {auth:?}"
        );
    }
    assert!(
        gate.asked.lock().unwrap().is_empty(),
        "по неверной ссылке в LiveKit не ходили"
    );
}

#[tokio::test]
async fn participants_come_from_the_room_api() {
    let (app, gate, _, _) = test_app();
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
    let (app, _, _, _) = test_app();
    let (_, secret) = create_with_secret(&app).await;
    let (status, json) = call(&app, "GET", "/api/rooms/default/participants", None, Some(&secret)).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["participants"], json!([]));
}

#[tokio::test]
async fn participants_are_503_when_livekit_does_not_answer() {
    let (app, gate, _, _) = test_app();
    let (_, secret) = create_with_secret(&app).await;
    gate.participants_fail.store(true, Ordering::SeqCst);
    let (status, json) = call(&app, "GET", "/api/rooms/default/participants", None, Some(&secret)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json["error"], "room_unavailable");
    assert!(json["detail"].is_string(), "у 503 есть поле detail: {json}");
}

#[tokio::test]
async fn token_carries_the_key_and_grants_and_ensures_the_room() {
    let (app, gate, store, _) = test_app();
    let (created, secret) = create_with_secret(&app).await;
    let (status, json) = call(
        &app,
        "POST",
        "/api/rooms/default/token",
        Some(json!({ "name": "Анна" })),
        Some(&secret),
    )
    .await;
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
    assert!(
        payload["sub"]
            .as_str()
            .is_some_and(|identity| identity.starts_with("p_")),
        "случайный идентификатор"
    );
    // Ключ шифрования едет с токеном: тот самый, что лежит в базе.
    assert_eq!(
        json["key"].as_str().unwrap().len(),
        43,
        "32 байта в base64url без заполнения"
    );
    let stored = store.server_by_link(&store::link_hash(&secret)).unwrap().unwrap();
    assert_eq!(json["key"], B64.encode(stored.key));
    assert_eq!(
        *gate.asked.lock().unwrap(),
        [livekit_room],
        "комната LiveKit создана при выдаче токена"
    );
}

#[tokio::test]
async fn token_is_503_when_the_livekit_room_cannot_be_ensured() {
    let (app, gate, _, _) = test_app();
    let (_, secret) = create_with_secret(&app).await;
    gate.ensure_fails.store(true, Ordering::SeqCst);
    let (status, json) = call(
        &app,
        "POST",
        "/api/rooms/default/token",
        Some(json!({ "name": "Анна" })),
        Some(&secret),
    )
    .await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::SERVICE_UNAVAILABLE, json!("room_unavailable"))
    );
}

#[tokio::test]
async fn refusals_are_checked_in_order_link_room_name() {
    let (app, gate, _, _) = test_app();
    let (_, secret) = create_with_secret(&app).await;
    // Ссылка: неизвестный секрет — 403, даже с испорченным телом.
    let (status, json) = call(&app, "POST", "/api/rooms/default/token", None, Some("nope")).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("invalid_link"))
    );
    let (status, json) = call(&app, "GET", "/api/rooms/default/participants", None, Some("nope")).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("invalid_link"))
    );
    // Комната: не из списка комнат сервера — 404.
    let (status, json) = call(
        &app,
        "POST",
        "/api/rooms/other/token",
        Some(json!({ "name": "Анна" })),
        Some(&secret),
    )
    .await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_room"))
    );
    let (status, json) = call(&app, "GET", "/api/rooms/other/participants", None, Some(&secret)).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_room"))
    );
    // Имя: пустое, из пробелов и длиннее 64 символов — 400; без тела и с не-JSON — тоже.
    for body in [
        json!({ "name": "" }),
        json!({ "name": "   " }),
        json!({ "name": "я".repeat(65) }),
    ] {
        let (status, json) = call(&app, "POST", "/api/rooms/default/token", Some(body), Some(&secret)).await;
        assert_eq!(
            (status, json["error"].clone()),
            (StatusCode::BAD_REQUEST, json!("bad_request"))
        );
    }
    for body in [None, Some(json!("не json"))] {
        let (status, _) = call(&app, "POST", "/api/rooms/default/token", body, Some(&secret)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    // Поля срока нет ни в одном ответе: у ссылки и токена его больше нет.
    let (_, server) = call(&app, "GET", "/api/server", None, Some(&secret)).await;
    let (_, created) = call(
        &app,
        "POST",
        "/api/servers",
        Some(json!({ "name": "Ещё" })),
        Some(ORGANIZER),
    )
    .await;
    assert!(
        !server.to_string().contains("expires") && !created.to_string().contains("expires"),
        "{server} {created}"
    );
    // До верного имени в LiveKit не ходили.
    assert!(
        gate.asked.lock().unwrap().is_empty(),
        "{:?}",
        gate.asked.lock().unwrap()
    );
}

#[tokio::test]
async fn create_rejects_blank_and_long_names() {
    let (app, gate, _, _) = test_app();
    for name in ["", "   ", &"я".repeat(65)] {
        let (status, json) = call(
            &app,
            "POST",
            "/api/servers",
            Some(json!({ "name": name })),
            Some(ORGANIZER),
        )
        .await;
        assert_eq!(
            (status, json["error"].clone()),
            (StatusCode::BAD_REQUEST, json!("bad_request")),
            "имя {name:?}"
        );
    }
    for body in [None, Some(json!({ "name": 7 })), Some(json!("не json"))] {
        let (status, _) = call(&app, "POST", "/api/servers", body, Some(ORGANIZER)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    // Граничное имя из 64 символов проходит, пробелы по краям отбрасываются.
    let created = create(&app, &format!(" {} ", "я".repeat(64))).await;
    assert_eq!(created["name"], "я".repeat(64));
    assert!(
        gate.asked.lock().unwrap().is_empty(),
        "создание сервера не трогает LiveKit"
    );
}

#[tokio::test]
async fn login_with_valid_credentials_returns_a_43_char_token_and_the_account() {
    let (app, _, _, _) = seeded_app("anna");
    let (status, json) = login(&app, "anna", PASSWORD).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["account"]["username"], "anna");
    assert_eq!(json["account"]["display_name"], "Анна");
    assert_eq!(json["account"]["is_admin"], false);
    assert!(
        json.get("account").unwrap().get("password_hash").is_none(),
        "хеш наружу не выходит"
    );
    assert_eq!(json["token"].as_str().unwrap().len(), 43);
}

#[tokio::test]
async fn unknown_username_and_wrong_password_answer_identically() {
    let (app, _, store, _) = test_app();
    store
        .create_account(&account("anna", &hash_password(PASSWORD).unwrap()), 0)
        .unwrap();
    let (unknown_status, unknown_json) = login(&app, "ghost", "whatever").await;
    let (wrong_status, wrong_json) = login(&app, "anna", "wrong").await;
    assert_eq!(unknown_status, StatusCode::UNAUTHORIZED);
    assert_eq!(unknown_status, wrong_status);
    assert_eq!(unknown_json, wrong_json, "тело отказа одно и то же");
}

#[tokio::test]
async fn failures_slow_down_the_next_attempt_and_success_resets() {
    let (app, _, store, limiter) = test_app();
    store
        .create_account(&account("anna", &hash_password(PASSWORD).unwrap()), 0)
        .unwrap();
    for _ in 0..3 {
        let _ = login(&app, "anna", "wrong").await;
    }
    assert_eq!(
        limiter.delay("anna"),
        Duration::from_millis(1),
        "после трёх неудач — пауза"
    );
    let (status, _) = login(&app, "anna", PASSWORD).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(limiter.delay("anna"), Duration::ZERO, "успех обнулил счётчик");
}

#[tokio::test]
async fn me_without_a_session_is_unauthorized() {
    let (app, _, _, _) = test_app();
    let (status, _) = call(&app, "GET", "/api/me", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn unknown_token_is_unauthorized() {
    let (app, _, _, _) = test_app();
    let (status, _) = call(&app, "GET", "/api/me", None, Some("totally-unknown-token")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn expired_session_is_unauthorized() {
    let (app, _, store, _) = test_app();
    let anna = account("anna", "$argon2id$placeholder");
    store.create_account(&anna, 0).unwrap();
    store
        .create_session(&StoredSession {
            token_hash: session_token_hash("old-token"),
            account_id: anna.id.clone(),
            created_at: 0,
            last_used: now_unix().saturating_sub(SESSION_TTL_SECS + 1),
        })
        .unwrap();
    let (status, _) = call(&app, "GET", "/api/me", None, Some("old-token")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "сессия старше месяца");
}

/// Сеёт сессию учётки `anna` с заданной отметкой использования; возвращает её токен.
fn seeded_session(store: &SqliteStore, token: &str, last_used: u64) {
    let anna = account("anna", "$argon2id$placeholder");
    store.create_account(&anna, 0).unwrap();
    store
        .create_session(&StoredSession {
            token_hash: session_token_hash(token),
            account_id: anna.id.clone(),
            created_at: last_used,
            last_used,
        })
        .unwrap();
}

#[tokio::test]
async fn touch_is_written_when_the_session_is_older_than_an_hour() {
    let (app, _, store, _) = test_app();
    let seeded = now_unix().saturating_sub(SESSION_TOUCH_SECS);
    seeded_session(&store, "hour-old-token", seeded);
    let (status, json) = call(&app, "GET", "/api/me", None, Some("hour-old-token")).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let (_, last_used) = store
        .session_by_token(&session_token_hash("hour-old-token"))
        .unwrap()
        .unwrap();
    assert!(
        last_used > seeded,
        "отметка использования обновлена: {last_used} > {seeded}"
    );
}

#[tokio::test]
async fn touch_is_not_written_on_a_fresh_session() {
    let (app, _, store, _) = test_app();
    let seeded = now_unix();
    seeded_session(&store, "fresh-token", seeded);
    let (status, _) = call(&app, "GET", "/api/me", None, Some("fresh-token")).await;
    assert_eq!(status, StatusCode::OK);
    let (_, last_used) = store
        .session_by_token(&session_token_hash("fresh-token"))
        .unwrap()
        .unwrap();
    assert_eq!(last_used, seeded, "порог часа не пройден — отметка не писалась");
}

#[tokio::test]
async fn me_returns_the_account_of_a_fresh_session() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    let (status, json) = call(&app, "GET", "/api/me", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["username"], "anna");
    assert!(json.get("password_hash").is_none(), "хеш наружу не выходит");
}

#[tokio::test]
async fn logout_revokes_the_session_token() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    let (status, _) = call(&app, "POST", "/api/logout", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let (after, _) = call(&app, "GET", "/api/me", None, Some(&token)).await;
    assert_eq!(after, StatusCode::UNAUTHORIZED, "токен отозван");
}

#[tokio::test]
async fn password_change_with_wrong_old_password_is_refused() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/me/password",
        Some(json!({ "old": "wrong", "new": NEW_PASSWORD })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn password_change_with_a_short_new_password_is_refused() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/me/password",
        // «короткий» из плана — ровно 8 символов и проходит валидацию; берём 7, как в тестах store.
        Some(json!({ "old": PASSWORD, "new": "1234567" })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn password_change_revokes_every_session_including_the_current_one() {
    let (app, _, _, _) = seeded_app("anna");
    let first = login_token(&app, "anna", PASSWORD).await;
    let second = login_token(&app, "anna", PASSWORD).await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/me/password",
        Some(json!({ "old": PASSWORD, "new": NEW_PASSWORD })),
        Some(&first),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (first_after, _) = call(&app, "GET", "/api/me", None, Some(&first)).await;
    assert_eq!(first_after, StatusCode::UNAUTHORIZED, "текущая сессия тоже отозвана");
    let (second_after, _) = call(&app, "GET", "/api/me", None, Some(&second)).await;
    assert_eq!(second_after, StatusCode::UNAUTHORIZED, "остальные — тоже");
    let (relogin, _) = login(&app, "anna", NEW_PASSWORD).await;
    assert_eq!(relogin, StatusCode::OK, "вход с новым паролем работает");
    let (old_login, _) = login(&app, "anna", PASSWORD).await;
    assert_eq!(old_login, StatusCode::UNAUTHORIZED, "старый больше не подходит");
}

#[tokio::test]
async fn admin_creates_an_account_which_can_log_in() {
    let (app, admin_token) = admin_app().await;
    let (status, json) = call(
        &app,
        "POST",
        "/api/accounts",
        Some(json!({ "username": "peter@example.com", "display_name": "Пётр", "password": "parol-12345" })),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["username"], "peter@example.com");
    assert_eq!(json["is_admin"], false, "API создаёт только участников");
    assert!(json.get("password_hash").is_none());
    // Регистр логина не различается: вошли с большой буквы.
    let (login_status, _) = login(&app, "PETER@example.com", "parol-12345").await;
    assert_eq!(login_status, StatusCode::OK);
}

#[tokio::test]
async fn duplicate_username_is_bad_request() {
    let (app, admin_token) = admin_app().await;
    let payload = json!({ "username": "peter", "display_name": "Пётр", "password": "parol-12345" });
    let (first, _) = call(&app, "POST", "/api/accounts", Some(payload.clone()), Some(&admin_token)).await;
    assert_eq!(first, StatusCode::OK);
    let (second, _) = call(&app, "POST", "/api/accounts", Some(payload), Some(&admin_token)).await;
    assert_eq!(second, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn broken_username_weak_password_and_bad_display_name_are_bad_requests() {
    let (app, admin_token) = admin_app().await;
    let cases = [
        json!({ "username": "pe ter", "display_name": "Пётр", "password": "parol-12345" }), // пробел
        json!({ "username": "p@e@t", "display_name": "Пётр", "password": "parol-12345" }),  // два @
        // «короткий» из плана — ровно 8 символов и проходит валидацию; берём 7, как в тестах store.
        json!({ "username": "peter", "display_name": "Пётр", "password": "1234567" }), // слабый пароль
        json!({ "username": "peter", "display_name": "  ", "password": "parol-12345" }), // пустое имя
    ];
    for payload in cases {
        let (status, _) = call(&app, "POST", "/api/accounts", Some(payload), Some(&admin_token)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn non_admin_cannot_create_accounts() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/accounts",
        Some(json!({ "username": "peter", "display_name": "Пётр", "password": "parol-12345" })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn admin_password_reset_revokes_target_sessions() {
    let (app, admin_token) = admin_app().await;
    let _ = call(
        &app,
        "POST",
        "/api/accounts",
        Some(json!({ "username": "peter", "display_name": "Пётр", "password": "parol-12345" })),
        Some(&admin_token),
    )
    .await;
    let target_token = login_token(&app, "peter", "parol-12345").await;
    let (before, _) = call(&app, "GET", "/api/me", None, Some(&target_token)).await;
    assert_eq!(before, StatusCode::OK);
    let (status, _) = call(
        &app,
        "POST",
        "/api/accounts/peter/password",
        Some(json!({ "password": "новый-пароль-123" })),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (after, _) = call(&app, "GET", "/api/me", None, Some(&target_token)).await;
    assert_eq!(after, StatusCode::UNAUTHORIZED, "сессии учётки отозваны");
    let (relogin, _) = login(&app, "peter", "новый-пароль-123").await;
    assert_eq!(relogin, StatusCode::OK, "вход с новым паролем");
}

#[tokio::test]
async fn password_reset_of_unknown_username_is_not_found() {
    let (app, admin_token) = admin_app().await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/accounts/ghost/password",
        Some(json!({ "password": "новый-пароль-123" })),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn non_admin_cannot_reset_passwords() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/accounts/anna/password",
        Some(json!({ "password": "новый-пароль-123" })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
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
            meta: HashMap::default(),
        }))
    };
    assert_eq!(
        listed(Err(code(ServerErrorCode::NOT_FOUND))).unwrap(),
        Vec::<proto::ParticipantInfo>::new()
    );
    assert!(
        listed(Err(code(ServerErrorCode::INTERNAL))).is_err(),
        "другая ошибка LiveKit — не пустой список"
    );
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
    assert!(
        !dto.microphone_on && !dto.screen_on,
        "звук показа — не показ и не микрофон"
    );
    let muted = participant("p_v", "Вера", proto::TrackSource::ScreenShare, true);
    assert!(
        !ParticipantDto::from(muted).screen_on,
        "выключенный трек считается выключенным"
    );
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
