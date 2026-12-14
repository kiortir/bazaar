//! Тесты HTTP: маршруты, состав участников, ошибки хранилища; `LiveKit` подменяется
//! заглушкой `RoomGate`.

mod devices;
mod presence;

use livekit_api::services::{ServerError, ServerErrorCode, ServiceError};
use livekit_protocol as proto;

use super::dto::ParticipantDto;
use super::gate::{BoxFut, RoomError, RoomGate, listed, room_options};
use super::*;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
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

/// Идентификаторы сеянных учёток: детерминированные, чтобы тесты могли их называть.
const ADMIN_ID: &str = "019543c0-0000-7000-8000-000000000002";
const SECOND_ADMIN_ID: &str = "019543c0-0000-7000-8000-000000000003";

/// Комнаты `LiveKit` подменой: помнит запросы, отдаёт заготовленных участников.
#[derive(Default)]
struct FakeGate {
    instances: Mutex<Vec<gate::Instance>>,
    ensured: AtomicUsize,
    ensure_fails: AtomicBool,
    participants_fail: AtomicBool,
    /// Имена комнат `LiveKit`, о которых спрашивали, в порядке запросов.
    asked: Mutex<Vec<String>>,
    participants: Mutex<Vec<proto::ParticipantInfo>>,
}

impl RoomGate for FakeGate {
    fn instances(&self, _: Vec<String>) -> BoxFut<'static, Result<Vec<gate::Instance>, RoomError>> {
        let instances = self.instances.lock().unwrap().clone();
        Box::pin(async move { Ok(instances) })
    }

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
    test_app_with_direct(false)
}

fn test_app_with_direct(direct_transfer: bool) -> (Router, Arc<FakeGate>, Arc<SqliteStore>, Arc<LoginLimiter>) {
    test_app_with_mode(crate::config::Rollout {
        history: true,
        registration: true,
        claims: true,
        direct: direct_transfer,
        workers: direct_transfer,
        agents: false,
    })
}

fn test_app_with_mode(rollout: crate::config::Rollout) -> (Router, Arc<FakeGate>, Arc<SqliteStore>, Arc<LoginLimiter>) {
    let gate = Arc::new(FakeGate::default());
    let store = Arc::new(SqliteStore::open_in_memory().unwrap());
    let cfg = Arc::new(Config {
        listen: "127.0.0.1:8080".to_string(),
        livekit_url: "wss://voice.example.com".to_string(),
        livekit_api: "http://127.0.0.1:7880".to_string(),
        livekit_key: "key".to_string(),
        livekit_secret: "secret".to_string(),
        token_ttl_secs: 600,
        public_url: Some("https://talk.example.com".into()),
        rollout,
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
    if let Some(token) = auth {
        request = request.header("authorization", format!("Bearer {token}"));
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

/// Запрос с произвольным телом (не JSON): статус и тело ответа.
async fn call_raw(app: &Router, method: &str, uri: &str, body: &str, auth: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(token) = auth {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

/// Запрос без авторизации и без JSON: статус, заголовки и тело — для статики консоли.
async fn call_full(app: &Router, uri: &str) -> (StatusCode, HeaderMap, String) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8_lossy(&bytes).into_owned();
    (status, headers, body)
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

/// Сеет администратора с заданными логином, именем и идентификатором.
fn seed_admin(store: &SqliteStore, username: &str, display_name: &str, id: &str) {
    store
        .create_account(
            &StoredAccount {
                id: id.to_string(),
                username: username.to_string(),
                display_name: display_name.to_string(),
                password_hash: hash_password(PASSWORD).unwrap(),
                is_admin: true,
            },
            0,
        )
        .unwrap();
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
/// Админ сеется напрямую в базу, токен берётся через `POST /api/login` — регресс У1.
async fn admin_app() -> (Router, String) {
    let (app, _, store, _) = test_app();
    seed_admin(&store, "root", "Админ", ADMIN_ID);
    let token = login_token(&app, "root", PASSWORD).await;
    (app, token)
}

/// Готовая сцена: администратор `root`, сервер «Штаб», участница `anna` в составе.
struct Scene {
    app: Router,
    gate: Arc<FakeGate>,
    store: Arc<SqliteStore>,
    admin: String,
    member: String,
    server: String,
}

/// Собирает сцену: админ сеется в базу и входит, создаёт сервер, заводит `anna`
/// через API и добавляет её в состав.
async fn seeded_server() -> Scene {
    let (app, gate, store, _) = test_app();
    seed_admin(&store, "root", "Админ", ADMIN_ID);
    let admin = login_token(&app, "root", PASSWORD).await;
    let created = create_server(&app, &admin, "Штаб").await;
    let server = created["id"].as_str().unwrap().to_string();
    let member = member_token(&app, &admin, "anna", "Анна").await;
    let (status, json) = add_member(&app, &admin, &server, "anna").await;
    assert_eq!(status, StatusCode::OK, "{json}");
    Scene {
        app,
        gate,
        store,
        admin,
        member,
        server,
    }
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

/// Администратор заводит учётку через API и входит с ней; возвращает токен сессии.
async fn member_token(app: &Router, admin: &str, username: &str, display_name: &str) -> String {
    let (status, json) = call(
        app,
        "POST",
        "/api/accounts",
        Some(json!({ "username": username, "display_name": display_name, "password": PASSWORD })),
        Some(admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    login_token(app, username, PASSWORD).await
}

/// Идентификатор учётки по её токену сессии: `GET /api/me`.
async fn account_id_of(app: &Router, token: &str) -> String {
    let (status, me) = call(app, "GET", "/api/me", None, Some(token)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    me["id"].as_str().unwrap().to_string()
}

/// Создаёт сервер от имени администратора; возвращает тело ответа.
async fn create_server(app: &Router, admin: &str, name: &str) -> Value {
    let (status, json) = call(app, "POST", "/api/servers", Some(json!({ "name": name })), Some(admin)).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    json
}

/// Добавляет участника в состав сервера.
async fn add_member(app: &Router, admin: &str, server: &str, username: &str) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        &format!("/api/servers/{server}/members"),
        Some(json!({ "username": username })),
        Some(admin),
    )
    .await
}

/// Убирает участника из состава сервера.
async fn remove_member(app: &Router, admin: &str, server: &str, username: &str) -> (StatusCode, Value) {
    call(
        app,
        "DELETE",
        &format!("/api/servers/{server}/members/{username}"),
        None,
        Some(admin),
    )
    .await
}

/// Просит токен связи комнаты сервера.
async fn room_token(app: &Router, member: &str, server: &str, room: &str, body: Option<Value>) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        &format!("/api/servers/{server}/rooms/{room}/token"),
        body,
        Some(member),
    )
    .await
}

/// Просит список участников комнаты сервера.
async fn participants(app: &Router, member: &str, server: &str, room: &str) -> (StatusCode, Value) {
    call(
        app,
        "GET",
        &format!("/api/servers/{server}/rooms/{room}/participants"),
        None,
        Some(member),
    )
    .await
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
async fn requests_without_a_session_are_unauthorized() {
    let (app, _, store, _) = test_app();
    // Нет заголовка и мусор вместо Bearer — с телом и без, на GET и POST.
    for (method, uri, body, auth) in [
        ("GET", "/api/my/servers", None, None),
        ("POST", "/api/servers", Some(json!({ "name": "Штаб" })), None),
        ("GET", "/api/my/servers", None, Some("мусор")),
        (
            "POST",
            "/api/servers/Ab3xYzQwEr12/members",
            Some(json!({ "username": "peter" })),
            Some("мусор"),
        ),
    ] {
        let (status, json) = call(&app, method, uri, body, auth).await;
        assert_eq!(
            (status, json["error"].clone()),
            (StatusCode::UNAUTHORIZED, json!("unauthorized")),
            "{method} {uri} {auth:?}"
        );
    }
    // Истёкшая сессия — тоже 401.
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
    let (status, json) = call(&app, "GET", "/api/my/servers", None, Some("old-token")).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::UNAUTHORIZED, json!("unauthorized")),
        "сессия старше месяца"
    );
}

#[tokio::test]
async fn creating_a_server_needs_an_admin() {
    let (app, _, _, _) = seeded_app("anna");
    let anna = login_token(&app, "anna", PASSWORD).await;
    let (status, json) = call(
        &app,
        "POST",
        "/api/servers",
        Some(json!({ "name": "Штаб" })),
        Some(&anna),
    )
    .await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden")),
        "не администратор серверы не создаёт"
    );
    // Администратор создаёт: в ответе сервер с комнатой Default, ссылки больше нет.
    let (app, admin) = admin_app().await;
    let created = create_server(&app, &admin, "Штаб").await;
    assert!(created["id"].is_string());
    assert_eq!(created["name"], "Штаб");
    assert_eq!(
        created["rooms"],
        json!([{ "id": "default", "name": "Default" }]),
        "комната одна — Default"
    );
    assert!(created.get("url").is_none(), "ссылка ушла вместе с ссылками");
}

#[tokio::test]
async fn an_empty_or_oversized_server_name_is_refused() {
    let (app, admin) = admin_app().await;
    for name in ["", "   ", &"я".repeat(65)] {
        let (status, json) = call(
            &app,
            "POST",
            "/api/servers",
            Some(json!({ "name": name })),
            Some(&admin),
        )
        .await;
        assert_eq!(
            (status, json["error"].clone()),
            (StatusCode::BAD_REQUEST, json!("bad_request")),
            "имя {name:?}"
        );
    }
    // Граничное имя из 64 символов проходит, пробелы по краям отбрасываются.
    let created = create_server(&app, &admin, &format!(" {} ", "я".repeat(64))).await;
    assert_eq!(created["name"], "я".repeat(64));
}

#[tokio::test]
async fn created_server_is_visible_to_its_creator_at_once() {
    // Приложение собирается вручную: зонду колонки нужен коннекшн хранилища.
    let (app, _, store, _) = test_app();
    seed_admin(&store, "root", "Админ", ADMIN_ID);
    let admin = login_token(&app, "root", PASSWORD).await;
    let created = create_server(&app, &admin, "Штаб").await;
    let id = created["id"].as_str().unwrap();
    // Создатель заполнен в самой колонке `creator_account_id`, а не только по составу.
    assert_eq!(
        store.creator_account_id_of(id).unwrap(),
        Some(ADMIN_ID.to_string()),
        "у нового сервера создатель в колонке creator_account_id"
    );
    // Сразу в «моих серверах».
    let (status, mine) = call(&app, "GET", "/api/my/servers", None, Some(&admin)).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["servers"], json!([created]), "созданный сервер в списке создателя");
    // Создатель — в составе сервера.
    let (status, view) = call(&app, "GET", &format!("/api/servers/{id}"), None, Some(&admin)).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["server"], json!({ "id": id, "name": "Штаб" }));
    assert_eq!(view["rooms"], json!([{ "id": "default", "name": "Default" }]));
    let members = view["members"].as_array().unwrap();
    assert_eq!(members.len(), 1, "в составе один создатель");
    assert_eq!(
        members[0],
        json!({ "id": ADMIN_ID, "username": "root", "display_name": "Админ", "is_admin": true })
    );
}

#[tokio::test]
async fn adding_a_member_needs_an_admin() {
    let (app, admin) = admin_app().await;
    let created = create_server(&app, &admin, "Штаб").await;
    let id = created["id"].as_str().unwrap();
    let anna = member_token(&app, &admin, "anna", "Анна").await;
    let (status, json) = add_member(&app, &anna, id, "peter").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden")),
        "не администратор состав не меняет"
    );
    // Администратор добавляет существующую учётку: в ответе — данные добавленного.
    let _ = member_token(&app, &admin, "peter", "Пётр").await;
    let (status, json) = add_member(&app, &admin, id, "peter").await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert!(json["id"].is_string(), "id учётки — постоянный identity");
    assert_eq!(json["username"], "peter");
    assert_eq!(json["display_name"], "Пётр");
    assert_eq!(json["is_admin"], false);
}

#[tokio::test]
async fn an_unknown_server_is_refused_when_adding() {
    let (app, admin) = admin_app().await;
    let (status, json) = add_member(&app, &admin, "ghost", "peter").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_server"))
    );
}

#[tokio::test]
async fn an_unknown_login_is_refused_when_adding() {
    let (app, admin) = admin_app().await;
    let created = create_server(&app, &admin, "Штаб").await;
    let id = created["id"].as_str().unwrap();
    // Логина нет среди учёток.
    let (status, json) = add_member(&app, &admin, id, "ghost").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_account"))
    );
    // Невалидный формат логина — тот же отказ: не совпадёт ни с одной учёткой.
    let (status, json) = add_member(&app, &admin, id, "не валя").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_account"))
    );
}

#[tokio::test]
async fn adding_the_same_member_twice_is_refused() {
    let (app, admin) = admin_app().await;
    let created = create_server(&app, &admin, "Штаб").await;
    let id = created["id"].as_str().unwrap();
    let _ = member_token(&app, &admin, "peter", "Пётр").await;
    let (first, _) = add_member(&app, &admin, id, "peter").await;
    assert_eq!(first, StatusCode::OK);
    let (second, json) = add_member(&app, &admin, id, "peter").await;
    assert_eq!(
        (second, json["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("bad_request"))
    );
}

#[tokio::test]
async fn malformed_body_on_server_creation_is_bad_request() {
    let (app, admin) = admin_app().await;
    let (status, json) = call_raw(&app, "POST", "/api/servers", "не json", Some(&admin)).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("bad_request"))
    );
}

#[tokio::test]
async fn malformed_body_on_member_addition_is_bad_request() {
    let (app, admin) = admin_app().await;
    let created = create_server(&app, &admin, "Штаб").await;
    let id = created["id"].as_str().unwrap();
    let (status, json) = call_raw(
        &app,
        "POST",
        &format!("/api/servers/{id}/members"),
        "не json",
        Some(&admin),
    )
    .await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("bad_request"))
    );
}

#[tokio::test]
async fn accounts_listing_requires_admin() {
    let (app, admin) = admin_app().await;
    let anna = member_token(&app, &admin, "anna", "Анна").await;
    let (status, json) = call(&app, "GET", "/api/accounts", None, Some(&anna)).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden"))
    );
}

#[tokio::test]
async fn accounts_listing_lists_every_account_by_username() {
    let (app, admin) = admin_app().await;
    let _ = member_token(&app, &admin, "boris", "Борис").await;
    let _ = member_token(&app, &admin, "anna", "Анна").await;
    let (status, json) = call(&app, "GET", "/api/accounts", None, Some(&admin)).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let accounts = json["accounts"].as_array().unwrap();
    let logins: Vec<_> = accounts.iter().map(|a| a["username"].as_str().unwrap()).collect();
    assert_eq!(logins, ["anna", "boris", "root"], "все учётки в порядке логинов");
    assert!(
        accounts.iter().all(|a| a.get("password_hash").is_none()),
        "хеш пароля наружу не выходит"
    );
    assert!(
        accounts
            .iter()
            .all(|a| a["id"].is_string() && a["display_name"].is_string() && a["is_admin"].is_boolean()),
        "поля AccountDto на месте"
    );
}

#[tokio::test]
async fn servers_listing_requires_admin() {
    let (app, admin) = admin_app().await;
    let anna = member_token(&app, &admin, "anna", "Анна").await;
    let (status, json) = call(&app, "GET", "/api/servers", None, Some(&anna)).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden"))
    );
}

#[tokio::test]
async fn servers_listing_lists_every_server_by_id() {
    let (app, admin) = admin_app().await;
    create_server(&app, &admin, "Второй").await;
    create_server(&app, &admin, "Первый").await;
    let (status, json) = call(&app, "GET", "/api/servers", None, Some(&admin)).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let servers = json["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 2, "все серверы, не только свои");
    let ids: Vec<_> = servers.iter().map(|s| s["id"].as_str().unwrap()).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "порядок по идентификаторам");
    let entry = &servers[0];
    assert!(
        entry["rooms"].is_array() && entry["name"].is_string(),
        "вид как у my/servers"
    );
    assert!(entry.get("key").is_none(), "ключ шифрования наружу не выходит");
}

#[tokio::test]
async fn removing_a_member_needs_an_admin() {
    let (app, admin) = admin_app().await;
    let created = create_server(&app, &admin, "Штаб").await;
    let id = created["id"].as_str().unwrap();
    let anna = member_token(&app, &admin, "anna", "Анна").await;
    let (status, _) = add_member(&app, &admin, id, "anna").await;
    assert_eq!(status, StatusCode::OK);
    let (status, json) = remove_member(&app, &anna, id, "anna").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden"))
    );
}

#[tokio::test]
async fn removing_an_unknown_login_or_membership_is_refused() {
    let (app, admin) = admin_app().await;
    let created = create_server(&app, &admin, "Штаб").await;
    let id = created["id"].as_str().unwrap();
    // Неизвестный сервер.
    let (status, json) = remove_member(&app, &admin, "ghost", "peter").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_server"))
    );
    // Учётки нет.
    let (status, json) = remove_member(&app, &admin, id, "ghost").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_account"))
    );
    // Невалидный формат логина — тот же отказ: не совпадёт ни с одной учёткой
    // (два `@`; кириллица в пути URI не едет, поэтому проверяем телом маршрута).
    let (status, json) = remove_member(&app, &admin, id, "a@b@c").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_account"))
    );
    // Учётка есть, участия нет.
    let _ = member_token(&app, &admin, "peter", "Пётр").await;
    let (status, json) = remove_member(&app, &admin, id, "peter").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_membership"))
    );
}

#[tokio::test]
async fn removed_member_loses_the_server_and_the_token() {
    let scene = seeded_server().await;
    let (status, mine) = call(&scene.app, "GET", "/api/my/servers", None, Some(&scene.member)).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["servers"].as_array().unwrap().len(), 1, "участник видит сервер");
    let (status, _) = room_token(&scene.app, &scene.member, &scene.server, "default", None).await;
    assert_eq!(status, StatusCode::OK, "пока в составе — токен выдают");
    // Убрали: сервер пропал из «моих», токен больше не выдают.
    let (status, _) = remove_member(&scene.app, &scene.admin, &scene.server, "anna").await;
    assert_eq!(status, StatusCode::OK);
    let (status, mine) = call(&scene.app, "GET", "/api/my/servers", None, Some(&scene.member)).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["servers"], json!([]), "сервер пропал из «моих»");
    let (status, json) = room_token(&scene.app, &scene.member, &scene.server, "default", None).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden")),
        "право на связь — строго по составу"
    );
}

#[tokio::test]
async fn removing_a_member_does_not_touch_the_gate() {
    let scene = seeded_server().await;
    let (status, _) = room_token(&scene.app, &scene.member, &scene.server, "default", None).await;
    assert_eq!(status, StatusCode::OK, "встреча идёт");
    let asked_before = scene.gate.asked.lock().unwrap().len();
    let (status, _) = remove_member(&scene.app, &scene.admin, &scene.server, "anna").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        scene.gate.asked.lock().unwrap().len(),
        asked_before,
        "убранный участник не выкидывается из идущей встречи: у типажа нет такой операции"
    );
}

#[tokio::test]
async fn leaving_removes_the_membership() {
    let scene = seeded_server().await;
    let (status, _) = call(
        &scene.app,
        "DELETE",
        &format!("/api/my/servers/{}", scene.server),
        None,
        Some(&scene.member),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, mine) = call(&scene.app, "GET", "/api/my/servers", None, Some(&scene.member)).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["servers"], json!([]), "сервер пропал из «моих»");
    let (status, json) = room_token(&scene.app, &scene.member, &scene.server, "default", None).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden")),
        "токен после ухода не выдают"
    );
}

#[tokio::test]
async fn leaving_without_a_membership_is_refused() {
    let scene = seeded_server().await;
    // `anna` — единственная участница: создаём вторую учётку без состава.
    let admin = &scene.admin;
    let peter = member_token(&scene.app, admin, "peter", "Пётр").await;
    let (status, json) = call(
        &scene.app,
        "DELETE",
        &format!("/api/my/servers/{}", scene.server),
        None,
        Some(&peter),
    )
    .await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_membership"))
    );
    // Неизвестный сервер — тот же отказ: участия всё равно нет.
    let (status, json) = call(&scene.app, "DELETE", "/api/my/servers/ghost", None, Some(&peter)).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_membership"))
    );
}

#[tokio::test]
async fn my_servers_lists_only_the_accounts_servers() {
    let (app, admin) = admin_app().await;
    let first = create_server(&app, &admin, "Альфа").await;
    let second = create_server(&app, &admin, "Бета").await;
    let anna = member_token(&app, &admin, "anna", "Анна").await;
    let _ = add_member(&app, &admin, first["id"].as_str().unwrap(), "anna").await;
    let (status, mine) = call(&app, "GET", "/api/my/servers", None, Some(&anna)).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["servers"], json!([first]), "только тот, где состою");
    // У администратора оба: он создатель каждого.
    let (status, admins) = call(&app, "GET", "/api/my/servers", None, Some(&admin)).await;
    assert_eq!(status, StatusCode::OK, "{admins}");
    let listed = admins["servers"].as_array().unwrap();
    assert_eq!(listed.len(), 2, "оба сервера в списке");
    assert!(
        listed.iter().any(|s| s["id"] == first["id"]) && listed.iter().any(|s| s["id"] == second["id"]),
        "и «Альфа», и «Бета»"
    );
}

#[tokio::test]
async fn the_roster_shows_logins_names_and_admin_flags() {
    let (app, admin) = admin_app().await;
    let created = create_server(&app, &admin, "Штаб").await;
    let id = created["id"].as_str().unwrap();
    let anna = member_token(&app, &admin, "anna", "Анна").await;
    let peter = member_token(&app, &admin, "peter", "Пётр").await;
    let _ = add_member(&app, &admin, id, "anna").await;
    let (status, view) = call(&app, "GET", &format!("/api/servers/{id}"), None, Some(&anna)).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    // Полный состав с флагами: создатель-администратор и добавленная участница.
    let members = view["members"].as_array().unwrap();
    assert_eq!(members.len(), 2, "полный состав");
    let root = members.iter().find(|m| m["username"] == "root").unwrap();
    assert_eq!(
        root,
        &json!({ "id": ADMIN_ID, "username": "root", "display_name": "Админ", "is_admin": true })
    );
    let anna_entry = members.iter().find(|m| m["username"] == "anna").unwrap();
    assert_eq!(anna_entry["display_name"], "Анна");
    assert_eq!(anna_entry["is_admin"], false);
    // Не-участник сервер не видит.
    let (status, json) = call(&app, "GET", &format!("/api/servers/{id}"), None, Some(&peter)).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden"))
    );
}

#[tokio::test]
async fn an_admin_who_is_not_a_member_can_view_a_server() {
    let (app, _, store, _) = test_app();
    seed_admin(&store, "root", "Админ", ADMIN_ID);
    seed_admin(&store, "boss", "Босс", SECOND_ADMIN_ID);
    let root = login_token(&app, "root", PASSWORD).await;
    let boss = login_token(&app, "boss", PASSWORD).await;
    let created = create_server(&app, &boss, "Штаб").await;
    let id = created["id"].as_str().unwrap();
    // root — администратор, но не участник: просматривать может.
    let (status, view) = call(&app, "GET", &format!("/api/servers/{id}"), None, Some(&root)).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let members = view["members"].as_array().unwrap();
    assert_eq!(members.len(), 1, "в составе только создатель");
    assert_eq!(members[0]["username"], "boss");
    // Право на связь остаётся строго по составу: root токен не получает.
    let (status, json) = room_token(&app, &root, id, "default", None).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden")),
        "админ-не-участник смотрит состав, но не входит в комнату"
    );
}

#[tokio::test]
async fn room_participants_follow_the_roster() {
    let scene = seeded_server().await;
    let peter = member_token(&scene.app, &scene.admin, "peter", "Пётр").await;
    let anna_id = account_id_of(&scene.app, &scene.member).await;
    *scene.gate.participants.lock().unwrap() =
        vec![participant(&anna_id, "Анна", proto::TrackSource::Microphone, false)];
    // Участник видит список комнаты.
    let (status, json) = participants(&scene.app, &scene.member, &scene.server, "default").await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(
        json["participants"],
        json!([{ "identity": anna_id, "name": "Анна", "microphone_on": true, "screen_on": false }])
    );
    // Спрошена комната LiveKit этого сервера: `<id сервера>-<id комнаты>`.
    assert_eq!(*scene.gate.asked.lock().unwrap(), [format!("{}-default", scene.server)]);
    // Не-участник — 403.
    let (status, json) = participants(&scene.app, &peter, &scene.server, "default").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden"))
    );
    // Неизвестный сервер — 404, неизвестная комната — 404.
    let (status, json) = participants(&scene.app, &scene.member, "ghost", "default").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_server"))
    );
    let (status, json) = participants(&scene.app, &scene.member, &scene.server, "other").await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_room"))
    );
}

#[tokio::test]
async fn room_token_requires_the_roster() {
    let scene = seeded_server().await;
    // Не-участник: `peter` — учётка без состава.
    let _ = member_token(&scene.app, &scene.admin, "peter", "Пётр").await;
    let peter = login_token(&scene.app, "peter", PASSWORD).await;
    let (status, json) = room_token(&scene.app, &peter, &scene.server, "default", None).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::FORBIDDEN, json!("forbidden"))
    );
    assert!(
        scene.gate.asked.lock().unwrap().is_empty(),
        "комната LiveKit из-за отказа не создавалась"
    );
}

#[tokio::test]
async fn an_unknown_room_is_refused() {
    let scene = seeded_server().await;
    let (status, json) = room_token(&scene.app, &scene.member, &scene.server, "other", None).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::NOT_FOUND, json!("unknown_room"))
    );
    assert!(
        scene.gate.asked.lock().unwrap().is_empty(),
        "до отказа по комнате в LiveKit не ходили"
    );
}

#[tokio::test]
async fn the_token_carries_the_accounts_identity_and_name() {
    let scene = seeded_server().await;
    let anna_id = account_id_of(&scene.app, &scene.member).await;
    let (status, json) = room_token(&scene.app, &scene.member, &scene.server, "default", None).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["url"], "wss://voice.example.com");
    let payload = jwt_payload(json["token"].as_str().unwrap());
    assert_eq!(payload["sub"], anna_id.as_str(), "identity — идентификатор учётки");
    assert_eq!(payload["name"], "Анна", "имя — отображаемое имя учётки");
    assert_eq!(payload["video"]["room"], format!("{}-default", scene.server));
    assert_eq!(payload["video"]["roomJoin"], true);
    assert_eq!(payload["video"]["canPublish"], true);
    assert_eq!(payload["video"]["canSubscribe"], true);
    assert_eq!(payload["video"]["canPublishData"], true);
    // Ключ шифрования едет с токеном: тот самый, что лежит в базе.
    assert_eq!(
        json["key"].as_str().unwrap().len(),
        43,
        "32 байта в base64url без заполнения"
    );
    let stored = scene.store.server_by_id(&scene.server).unwrap().unwrap();
    assert_eq!(json["key"], B64.encode(stored.key));
}

#[tokio::test]
async fn a_name_sent_in_the_body_is_ignored() {
    let scene = seeded_server().await;
    let anna_id = account_id_of(&scene.app, &scene.member).await;
    // Тела больше нет: переданное имя не влияет на личность в токене.
    let (status, json) = room_token(
        &scene.app,
        &scene.member,
        &scene.server,
        "default",
        Some(json!({ "name": "Кто-то другой" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let payload = jwt_payload(json["token"].as_str().unwrap());
    assert_eq!(payload["name"], "Анна", "имя берётся из учётки, тело игнорируется");
    assert_eq!(payload["sub"], anna_id.as_str());
}

#[tokio::test]
async fn two_tokens_for_the_same_account_carry_the_same_identity() {
    let scene = seeded_server().await;
    let anna_id = account_id_of(&scene.app, &scene.member).await;
    let (_, first) = room_token(&scene.app, &scene.member, &scene.server, "default", None).await;
    let (_, second) = room_token(&scene.app, &scene.member, &scene.server, "default", None).await;
    let first_payload = jwt_payload(first["token"].as_str().unwrap());
    let second_payload = jwt_payload(second["token"].as_str().unwrap());
    assert_eq!(
        first_payload["sub"], second_payload["sub"],
        "identity постоянный: одна учётка — один гость"
    );
    assert_eq!(first_payload["sub"], anna_id.as_str());
}

#[tokio::test]
async fn participants_are_503_when_livekit_does_not_answer() {
    let scene = seeded_server().await;
    scene.gate.participants_fail.store(true, Ordering::SeqCst);
    let (status, json) = participants(&scene.app, &scene.member, &scene.server, "default").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json["error"], "room_unavailable");
    assert!(json["detail"].is_string(), "у 503 есть поле detail: {json}");
}

#[tokio::test]
async fn token_is_503_when_the_livekit_room_cannot_be_ensured() {
    let scene = seeded_server().await;
    scene.gate.ensure_fails.store(true, Ordering::SeqCst);
    let (status, json) = room_token(&scene.app, &scene.member, &scene.server, "default", None).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::SERVICE_UNAVAILABLE, json!("room_unavailable"))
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
async fn capabilities_default_to_local_recording_even_with_a_coordinator_address() {
    let (app, _, store, _) = test_app_with_mode(crate::config::Rollout::default());
    seeded_session(&store, "local", now_unix());
    let auth = Some("local");
    let (status, caps) = call(&app, "GET", "/api/v1/capabilities", None, auth).await;
    assert_eq!(status, StatusCode::OK);
    assert!(caps["features"].as_object().unwrap().values().all(|flag| flag == false));
    assert_eq!(call(&app, "GET", "/api/me", None, auth).await.1["username"], "anna");
    for (method, path) in [
        ("GET", "/api/v1/jobs?device_id=old"),
        ("GET", "/api/v1/devices"),
        ("POST", "/api/v1/devices/challenges"),
        ("GET", "/api/v1/servers/team/workers"),
        ("GET", "/api/v1/meetings"),
    ] {
        assert_eq!(
            call(&app, method, path, None, auth).await.0,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
}

#[tokio::test]
async fn capabilities_require_a_session_and_do_not_enable_optional_integrations() {
    let (app, _, store, _) = test_app();
    let path = "/api/v1/capabilities";
    let (status, error) = call(&app, "GET", path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error["code"], "unauthorized");
    assert!(error["retry_after_ms"].is_null());
    assert!(error["request_id"].is_string());
    assert!(error.get("detail").is_none());
    seeded_session(&store, "capabilities", now_unix());
    let (status, body) = call(&app, "GET", path, None, Some("capabilities")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["api_version"], 1);
    assert_eq!(body["features"]["transcription"], true);
    assert_eq!(body["features"]["agents"], false);
    assert_eq!(body["features"]["direct_transfer"], false);
    assert_eq!(body["limits"]["block_bytes"], 1_048_576);
    let (status, me) = call(&app, "GET", "/api/me", None, Some("capabilities")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["username"], "anna");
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
async fn put_me_updates_display_name() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    let (status, json) = call(
        &app,
        "PUT",
        "/api/me",
        Some(json!({ "display_name": "Анна Петрова" })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(
        json,
        json!({ "id": "019543c0-0000-7000-8000-000000000001", "username": "anna", "display_name": "Анна Петрова", "is_admin": false }),
        "тело — AccountDto с новым именем, без хеша пароля"
    );
    let (status, me) = call(&app, "GET", "/api/me", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["display_name"], "Анна Петрова", "GET /api/me возвращает новое имя");
    // Пробелы по краям отбрасываются — как при создании учётки.
    let (status, json) = call(
        &app,
        "PUT",
        "/api/me",
        Some(json!({ "display_name": "  Анна Новая  " })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["display_name"], "Анна Новая", "пробелы по краям отброшены");
}

#[tokio::test]
async fn put_me_requires_session() {
    let (app, _, _, _) = seeded_app("anna");
    // Без заголовка и с мусором вместо Bearer — один и тот же 401.
    for auth in [None, Some("мусор")] {
        let (status, json) = call(
            &app,
            "PUT",
            "/api/me",
            Some(json!({ "display_name": "Анна Петрова" })),
            auth,
        )
        .await;
        assert_eq!(
            (status, json["error"].clone()),
            (StatusCode::UNAUTHORIZED, json!("unauthorized")),
            "auth {auth:?}"
        );
    }
    // Имени это не меняло: без сессии писать некому.
    let token = login_token(&app, "anna", PASSWORD).await;
    let (status, me) = call(&app, "GET", "/api/me", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["display_name"], "Анна", "имя без сессии не изменилось");
}

#[tokio::test]
async fn put_me_rejects_bad_name() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    for name in ["", "   ", &"я".repeat(65)] {
        let (status, json) = call(
            &app,
            "PUT",
            "/api/me",
            Some(json!({ "display_name": name })),
            Some(&token),
        )
        .await;
        assert_eq!(
            (status, json["error"].clone()),
            (StatusCode::BAD_REQUEST, json!("bad_request")),
            "имя {name:?}"
        );
    }
    let (status, me) = call(&app, "GET", "/api/me", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["display_name"], "Анна", "имя после отказа не изменилось");
}

#[tokio::test]
async fn put_me_rejects_name_over_64_scalars() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    // Мера — скаляры, а не байты: 64 буквы «я» — это 128 байтов `UTF-8`, и они проходят.
    let name = "я".repeat(64);
    assert_eq!(
        name.len(),
        128,
        "64 кириллических скаляра — 128 байтов: по байтам не пройти"
    );
    let (status, json) = call(
        &app,
        "PUT",
        "/api/me",
        Some(json!({ "display_name": name })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["display_name"], "я".repeat(64), "64 скаляра — в пределах");
    let (status, json) = call(
        &app,
        "PUT",
        "/api/me",
        Some(json!({ "display_name": "я".repeat(65) })),
        Some(&token),
    )
    .await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("bad_request")),
        "65 скаляров — за пределом"
    );
}

#[tokio::test]
async fn malformed_body_on_name_change_is_bad_request() {
    let (app, _, _, _) = seeded_app("anna");
    let token = login_token(&app, "anna", PASSWORD).await;
    let (status, json) = call_raw(&app, "PUT", "/api/me", "не json", Some(&token)).await;
    assert_eq!(
        (status, json["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("bad_request"))
    );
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

/// Консоль отдаётся без сессии: страница сама и есть форма входа (спека У4, раздел 6).
#[tokio::test]
async fn the_admin_page_is_served_without_a_session() {
    let (app, _gate, _store, _limiter) = test_app();
    let (status, headers, body) = call_full(&app, "/admin").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    assert_eq!(headers["cache-control"], "no-store");
    let csp = headers["content-security-policy"].to_str().unwrap();
    assert!(csp.contains("default-src 'none'"), "{csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    assert!(body.contains("<title>kiotalk — консоль администратора</title>"));
}

/// Ассеты консоли: свои типы, тот же запрет кэша и CSP (спека У4, разделы 3 и 6).
#[tokio::test]
async fn admin_assets_carry_types_and_no_store() {
    let (app, _gate, _store, _limiter) = test_app();
    for (uri, content_type) in [
        ("/admin/admin.css", "text/css; charset=utf-8"),
        ("/admin/admin.js", "text/javascript; charset=utf-8"),
    ] {
        let (status, headers, _body) = call_full(&app, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(headers["content-type"], content_type, "{uri}");
        assert_eq!(headers["cache-control"], "no-store", "{uri}");
        let csp = headers["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("default-src 'none'"), "{uri}: {csp}");
        assert!(csp.contains("frame-ancestors 'none'"), "{uri}: {csp}");
    }
}

/// Прочие пути под `/admin` не существуют — страница ровно одна (спека У4, раздел 6).
#[tokio::test]
async fn unknown_admin_paths_are_not_found() {
    let (app, _gate, _store, _limiter) = test_app();
    for uri in ["/admin/", "/admin/nope"] {
        let (status, _headers, _body) = call_full(&app, uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
}
