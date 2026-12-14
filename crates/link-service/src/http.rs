use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{
        HeaderMap, HeaderName, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};

use crate::{
    auth::{self, Identity, LoginLimiter},
    config::Config,
    http::dto::{
        AccountDto, AccountsResponse, AddMemberRequestDto, ApiError, ChangePasswordRequestDto, CreateAccountRequestDto,
        CreateServerRequestDto, LoginRequestDto, LoginResponse, MemberDto, MyServersResponse, ParticipantDto,
        ParticipantsResponse, RoomDto, ServerDto, ServerOverviewDto, ServerResponse, ServersResponse,
        SetPasswordRequestDto, UpdateMeRequestDto,
    },
    http::gate::RoomGate,
    ident::{random_account_id, random_id, random_key, random_session_token},
    store::{self, DEFAULT_ROOM_ID, DEFAULT_ROOM_NAME, Store, StoredAccount, StoredRoom, StoredServer, StoredSession},
    tokens::{TokenConfig, TokenError, TokenResponse, issue_token},
};

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub gate: Arc<dyn RoomGate>,
    pub store: Arc<dyn Store>,
    /// Способ входа: сейчас «пароль», позже — «внешний провайдер» (зонтик, раздел 4).
    pub identity: Arc<dyn Identity>,
    /// Счётчик неудачных входов: пауза при переборе.
    pub limiter: Arc<LoginLimiter>,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/capabilities", get(v1::capabilities))
        .route("/api/v1/events/livekit", post(webhook::receive))
        .route("/api/v1/servers/{server}/meetings", post(v1::signed_command))
        .route("/api/v1/meetings/{meeting}/finish", post(v1::signed_command))
        .route("/api/v1/meetings/{meeting}/audio-grants", get(v1::publication))
        .route(
            "/api/v1/meetings/{meeting}/audio-grants/{account}",
            axum::routing::put(v1::signed_command).delete(v1::signed_command),
        )
        .route(
            "/api/v1/meetings/{meeting}/input",
            get(v1::input_permit).put(v1::signed_command),
        )
        .route(
            "/api/v1/meetings/{meeting}/sources/{device}",
            axum::routing::put(v1::signed_command).delete(v1::signed_command),
        )
        .route("/api/v1/presence/{device}", axum::routing::put(v1::signed_command))
        .route("/api/v1/jobs", get(v1::jobs))
        .route("/api/v1/downloads", get(v1::publication))
        .route("/api/v1/meetings/{meeting}/downloads/{grant}", post(v1::signed_command))
        .route("/api/v1/meetings", get(v1::publication))
        .route("/api/v1/meetings/{meeting}", get(v1::publication))
        .route("/api/v1/meetings/{meeting}/retry", post(v1::signed_command))
        .route("/api/v1/changes", get(v1::publication))
        .route(
            "/api/v1/meetings/{meeting}/transfers",
            post(v1::publication).layer(axum::extract::DefaultBodyLimit::max(0)),
        )
        .route(
            "/api/v1/transfers/{id}/signals",
            get(v1::publication)
                .post(v1::publication)
                .delete(v1::publication)
                .layer(axum::extract::DefaultBodyLimit::max(256 * 1024)),
        )
        .route("/api/v1/meetings/{meeting}/versions/{revision}", get(v1::publication))
        .route("/api/v1/jobs/{job}/claim", post(v1::signed_command))
        .route("/api/v1/jobs/{job}/heartbeat", post(v1::signed_command))
        .route("/api/v1/jobs/{job}/release", post(v1::signed_command))
        .route("/api/v1/jobs/{job}/recipients", get(v1::publication))
        .route(
            "/api/v1/jobs/{job}/result",
            axum::routing::put(v1::publication).layer(axum::extract::DefaultBodyLimit::max(48 * 1024 * 1024)),
        )
        .route("/api/v1/devices/challenges", post(v1::challenge))
        .route("/api/v1/devices", get(v1::list_devices).post(v1::signed_command))
        .route("/api/v1/devices/{id}/approve", post(v1::signed_command))
        .route("/api/v1/devices/{id}", delete(v1::signed_command))
        .route("/api/v1/devices/{id}/workers", get(workers::offers))
        .route("/api/v1/servers/{server}/workers", get(workers::list))
        .route(
            "/api/v1/servers/{server}/workers/{account}",
            get(workers::candidate).put(workers::assign).delete(workers::assign),
        )
        .route(
            "/api/v1/servers/{server}/workers/me/devices/{id}",
            axum::routing::put(v1::signed_command).delete(v1::signed_command),
        )
        .route("/api/login", post(login))
        .route("/api/me", get(me).put(update_me))
        .route("/api/logout", post(logout))
        .route("/api/me/password", post(change_password))
        .route("/api/accounts", post(create_account).get(list_accounts))
        .route("/api/accounts/{username}/password", post(admin_set_password))
        .route("/api/my/servers", get(my_servers))
        .route("/api/my/servers/{id}", delete(leave_server))
        .route("/api/servers", post(create_server).get(list_servers))
        .route("/api/servers/{id}", get(server_view))
        .route("/api/servers/{id}/members", post(add_member))
        .route("/api/servers/{id}/members/{username}", delete(remove_member))
        .route("/api/servers/{id}/rooms/{room}/participants", get(participants))
        .route("/api/servers/{id}/rooms/{room}/token", post(token))
        .route("/admin", get(admin_page))
        .route("/admin/admin.css", get(admin_stylesheet))
        .route("/admin/admin.js", get(admin_script))
        .layer(axum::Extension(transfers::Hub::default()))
        .with_state(state)
}

/// Страница и ассеты веб-консоли администратора: собираются Vite из `admin-ui/`,
/// встраиваются в бинарь — деплой не везёт файлы отдельно (спека У4, разделы 3 и 6).
const ADMIN_PAGE_HTML: &str = include_str!("../assets/admin/index.html");
const ADMIN_STYLESHEET_CSS: &str = include_str!("../assets/admin/admin.css");
const ADMIN_SCRIPT_JS: &str = include_str!("../assets/admin/admin.js");

/// CSP консоли: внешних ресурсов нет по построению; `frame-ancestors` — отдельно,
/// у неё нет значения по умолчанию из `default-src` (спека У4, раздел 3).
const ADMIN_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

/// Ответ со статикой консоли: тип, запрет кэша и CSP на каждом файле.
fn admin_asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (CONTENT_TYPE, content_type),
            (CACHE_CONTROL, "no-store"),
            (HeaderName::from_static("content-security-policy"), ADMIN_CSP),
        ],
        body,
    )
        .into_response()
}

/// Страница консоли: отдаётся без сессии — сама и есть форма входа (спека У4, раздел 6).
async fn admin_page() -> Response {
    admin_asset("text/html; charset=utf-8", ADMIN_PAGE_HTML)
}

/// Стили консоли (спека У4, раздел 6).
async fn admin_stylesheet() -> Response {
    admin_asset("text/css; charset=utf-8", ADMIN_STYLESHEET_CSS)
}

/// Скрипт консоли (спека У4, раздел 6).
async fn admin_script() -> Response {
    admin_asset("text/javascript; charset=utf-8", ADMIN_SCRIPT_JS)
}

/// Секрет из заголовка `Authorization: Bearer …`.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get("authorization").and_then(|value| value.to_str().ok());
    value.and_then(|value| value.strip_prefix("Bearer "))
}

fn storage_error(error: &store::StoreError) -> ApiError {
    log::error!("база сервиса ссылок: {error}");
    ApiError::RoomUnavailable(format!("база данных: {error}"))
}

/// Комната сервера по идентификатору из пути.
fn room_of<'a>(server: &'a StoredServer, id: &str) -> Result<&'a StoredRoom, ApiError> {
    server
        .rooms
        .iter()
        .find(|room| room.id == id)
        .ok_or(ApiError::UnknownRoom)
}

/// Имя комнаты `LiveKit`: `<id сервера>-<id комнаты>`. Техническое: пользователь его не видит.
fn livekit_room_name(server_id: &str, room_id: &str) -> String {
    format!("{server_id}-{room_id}")
}

/// Имя участника или сервера: от 1 до 64 символов после отбрасывания пробелов.
fn name_is_valid(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name.chars().count() <= 64
}

/// Создание сервера: только администратор. Создатель сразу попадает в состав.
async fn create_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<ServerOverviewDto>, ApiError> {
    let account = session_account(&state, &headers)?;
    if !account.is_admin {
        return Err(ApiError::Forbidden);
    }
    // Единый разбор тел маршрутов У1: кривое тело — bad_request, а не ошибка
    // экстрактора (спека У3, раздел 4).
    let request: CreateServerRequestDto = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
    if !name_is_valid(&request.name) {
        return Err(ApiError::BadRequest);
    }
    let server = StoredServer {
        id: random_id(),
        name: request.name.trim().to_string(),
        key: random_key(),
        rooms: vec![StoredRoom {
            id: DEFAULT_ROOM_ID.to_string(),
            name: DEFAULT_ROOM_NAME.to_string(),
        }],
    };
    state
        .store
        .create_server(&server, &account.id, store::now_unix())
        .map_err(|error| storage_error(&error))?;
    Ok(Json(ServerOverviewDto::from(&server)))
}

/// Серверы, где состоит учётка запросившего.
async fn my_servers(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<MyServersResponse>, ApiError> {
    let account = session_account(&state, &headers)?;
    let servers = state
        .store
        .my_servers(&account.id)
        .map_err(|error| storage_error(&error))?;
    Ok(Json(MyServersResponse {
        servers: servers.iter().map(ServerOverviewDto::from).collect(),
    }))
}

/// Все учётные записи: только администратору; хеши паролей наружу не выходят.
async fn list_accounts(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<AccountsResponse>, ApiError> {
    let admin = session_account(&state, &headers)?;
    if !admin.is_admin {
        return Err(ApiError::Forbidden);
    }
    let accounts = state.store.accounts().map_err(|error| storage_error(&error))?;
    Ok(Json(AccountsResponse {
        accounts: accounts.iter().map(AccountDto::from).collect(),
    }))
}

/// Все серверы: только администратору; тот же вид, что у «моих серверов».
async fn list_servers(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<ServersResponse>, ApiError> {
    let admin = session_account(&state, &headers)?;
    if !admin.is_admin {
        return Err(ApiError::Forbidden);
    }
    let servers = state.store.servers().map_err(|error| storage_error(&error))?;
    Ok(Json(ServersResponse {
        servers: servers.iter().map(ServerOverviewDto::from).collect(),
    }))
}

/// «Покинуть сервер»: состав уменьшается, право на связь теряется; идущая встреча
/// не обрывается — у `RoomGate` операции выкидывания нет.
async fn leave_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let account = session_account(&state, &headers)?;
    let removed = state
        .store
        .remove_member(&id, &account.id)
        .map_err(|error| storage_error(&error))?;
    if !removed {
        return Err(ApiError::UnknownMembership);
    }
    Ok(StatusCode::OK)
}

/// Просмотр сервера: имя, комнаты и полный состав. Не-участник — 403, но
/// администратору-не-участнику можно: он управляет любым сервером (спека, раздел 3).
async fn server_view(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ServerResponse>, ApiError> {
    let account = session_account(&state, &headers)?;
    let stored = state
        .store
        .server_by_id(&id)
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::UnknownServer)?;
    let member = state
        .store
        .is_member(&id, &account.id)
        .map_err(|error| storage_error(&error))?;
    if !member && !account.is_admin {
        return Err(ApiError::Forbidden);
    }
    let members = state.store.members_of(&id).map_err(|error| storage_error(&error))?;
    Ok(Json(ServerResponse {
        server: ServerDto {
            id: stored.id.clone(),
            name: stored.name.clone(),
        },
        rooms: stored.rooms.iter().cloned().map(RoomDto::from).collect(),
        members: members.iter().map(MemberDto::from).collect(),
    }))
}

/// Добавление участника по логину: только администратор.
async fn add_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<MemberDto>, ApiError> {
    let admin = session_account(&state, &headers)?;
    if !admin.is_admin {
        return Err(ApiError::Forbidden);
    }
    // Единый разбор тел маршрутов У1: кривое тело — bad_request, а не ошибка
    // экстрактора (спека У3, раздел 4).
    let request: AddMemberRequestDto = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
    let Some(username) = store::normalize_username(&request.username) else {
        // Невалидный логин не совпадёт ни с одной учёткой — тот же отказ.
        return Err(ApiError::UnknownAccount);
    };
    state
        .store
        .server_by_id(&id)
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::UnknownServer)?;
    let account = state
        .store
        .account_by_username(&username)
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::UnknownAccount)?;
    state
        .store
        .add_member(&id, &account.id, store::now_unix())
        .map_err(|error| match error {
            // «Уже в составе» — ожидаемый отказ операции, остальное — сбой базы
            // (OW-17b: контракт на вариантах, не на строке).
            store::StoreError::AlreadyMember => ApiError::BadRequest,
            other @ store::StoreError::Storage(_) => storage_error(&other),
        })?;
    Ok(Json(MemberDto::from(&account)))
}

/// Убирание участника по логину: только администратор.
async fn remove_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, username)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let admin = session_account(&state, &headers)?;
    if !admin.is_admin {
        return Err(ApiError::Forbidden);
    }
    state
        .store
        .server_by_id(&id)
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::UnknownServer)?;
    let Some(username) = store::normalize_username(&username) else {
        return Err(ApiError::UnknownAccount);
    };
    let account = state
        .store
        .account_by_username(&username)
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::UnknownAccount)?;
    let removed = state
        .store
        .remove_member(&id, &account.id)
        .map_err(|error| storage_error(&error))?;
    if !removed {
        return Err(ApiError::UnknownMembership);
    }
    Ok(StatusCode::OK)
}

/// Кто в комнате сейчас: список `LiveKit` — как сейчас, но авторизация сессией и составом.
async fn participants(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, room)): Path<(String, String)>,
) -> Result<Json<ParticipantsResponse>, ApiError> {
    let account = session_account(&state, &headers)?;
    let stored = state
        .store
        .server_by_id(&id)
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::UnknownServer)?;
    room_of(&stored, &room)?;
    let member = state
        .store
        .is_member(&id, &account.id)
        .map_err(|error| storage_error(&error))?;
    if !member {
        return Err(ApiError::Forbidden);
    }
    let asked = livekit_room_name(&stored.id, &room);
    let listed = state
        .gate
        .participants(asked)
        .await
        .map_err(|error| ApiError::RoomUnavailable(error.0))?;
    Ok(Json(ParticipantsResponse {
        participants: listed.into_iter().map(ParticipantDto::from).collect(),
    }))
}

/// Порядок проверок: сессия, сервер, комната, состав, затем комната `LiveKit` и токен.
/// Тела нет: личность берётся из учётной записи.
async fn token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, room)): Path<(String, String)>,
) -> Result<Json<TokenResponse>, ApiError> {
    let account = session_account(&state, &headers)?;
    let stored = state
        .store
        .server_by_id(&id)
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::UnknownServer)?;
    room_of(&stored, &room)?;
    let member = state
        .store
        .is_member(&id, &account.id)
        .map_err(|error| storage_error(&error))?;
    if !member {
        return Err(ApiError::Forbidden);
    }
    let livekit_room = livekit_room_name(&stored.id, &room);
    state
        .gate
        .ensure(livekit_room.clone())
        .await
        .map_err(|error| ApiError::RoomUnavailable(error.0))?;
    let tokens = TokenConfig {
        livekit_url: state.cfg.livekit_url.clone(),
        livekit_key: state.cfg.livekit_key.clone(),
        livekit_secret: state.cfg.livekit_secret.clone(),
        token_ttl_secs: state.cfg.token_ttl_secs,
    };
    let response =
        issue_token(&tokens, &livekit_room, &stored.key, &account.id, &account.display_name).map_err(|error| {
            match error {
                TokenError::TokenSigning => ApiError::RoomUnavailable("не удалось подписать токен".to_string()),
            }
        })?;
    Ok(Json(response))
}

/// Единый отказ входа: по телу и статусу нельзя отличить несуществующий логин
/// от неверного пароля (спека У1, раздел 6).
fn wrong_credentials() -> ApiError {
    ApiError::Unauthorized
}

/// Вход: верные данные — токен сессии и учётная запись, иные — один и тот же 401.
async fn login(State(state): State<AppState>, body: Bytes) -> Result<Json<LoginResponse>, ApiError> {
    let request: LoginRequestDto = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
    let Some(username) = store::normalize_username(&request.username) else {
        // Логин вне набора символов не совпадёт ни с одной учёткой — тот же отказ.
        return Err(wrong_credentials());
    };
    // Пауза при переборе — по нормализованному логину, до проверки данных.
    let delay = state.limiter.delay(&username);
    if delay > Duration::ZERO {
        tokio::time::sleep(delay).await;
    }
    let identity = Arc::clone(&state.identity);
    let user = username.clone();
    let password = request.password.clone();
    // Блокирующий аргон2 — вне тредов tokio (conventions.md, раздел 13).
    let account = tokio::task::spawn_blocking(move || identity.verify(&user, &password))
        .await
        .map_err(|error| ApiError::RoomUnavailable(format!("проверка входа: {error}")))?
        .map_err(|error| storage_error(&error))?;
    if let Some(account) = account {
        state.limiter.reset(&username);
        let token = random_session_token();
        let now = store::now_unix();
        state
            .store
            .create_session(&StoredSession {
                token_hash: store::session_token_hash(&token),
                account_id: account.id.clone(),
                created_at: now,
                last_used: now,
            })
            .map_err(|error| storage_error(&error))?;
        Ok(Json(LoginResponse {
            token,
            account: AccountDto::from(&account),
        }))
    } else {
        state.limiter.record_failure(&username);
        Err(wrong_credentials())
    }
}

/// Учётка сессии из `Authorization: Bearer …`. Нет или просрочена — 401.
fn session_account(state: &AppState, headers: &HeaderMap) -> Result<StoredAccount, ApiError> {
    let token = bearer(headers).ok_or(ApiError::Unauthorized)?;
    auth::account_by_session(state.store.as_ref(), token, store::now_unix())
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::Unauthorized)
}

async fn me(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<AccountDto>, ApiError> {
    let account = session_account(&state, &headers)?;
    Ok(Json(AccountDto::from(&account)))
}

/// Смена отображаемого имени: меняет только `display_name` — пароль отдельным
/// маршрутом, сессии и составы не трогает (спека У6, Р6). Проверка имени та же,
/// что при создании учётки.
async fn update_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<AccountDto>, ApiError> {
    let mut account = session_account(&state, &headers)?;
    let request: UpdateMeRequestDto = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
    if !store::display_name_is_valid(&request.display_name) {
        return Err(ApiError::BadRequest);
    }
    account.display_name = request.display_name.trim().to_string();
    state
        .store
        .update_display_name(&account.id, &account.display_name)
        .map_err(|error| storage_error(&error))?;
    Ok(Json(AccountDto::from(&account)))
}

/// Выход: токен отзывается на сервисе; клиент свой стирает.
async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let token = bearer(&headers).ok_or(ApiError::Unauthorized)?;
    auth::account_by_session(state.store.as_ref(), token, store::now_unix())
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::Unauthorized)?;
    state
        .store
        .revoke_session(&store::session_token_hash(token))
        .map_err(|error| storage_error(&error))?;
    Ok(StatusCode::OK)
}

/// Смена пароля: старый проверяется, новый валидируется; все сессии учётки
/// отзываются — включая текущую (зонтик: клиент перелогинивается сам).
async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let account = session_account(&state, &headers)?;
    let request: ChangePasswordRequestDto = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
    let password_hash = account.password_hash.clone();
    let old = request.old.clone();
    // Блокирующий аргон2 — вне тредов tokio (conventions.md, раздел 13).
    let old_is_correct = tokio::task::spawn_blocking(move || auth::verify_password(&password_hash, &old))
        .await
        .map_err(|error| ApiError::RoomUnavailable(format!("проверка пароля: {error}")))?;
    if !old_is_correct || !store::password_is_valid(&request.new) {
        return Err(ApiError::BadRequest);
    }
    let password = request.new.clone();
    // Блокирующий аргон2 — вне тредов tokio (conventions.md, раздел 13).
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&password))
        .await
        .map_err(|error| ApiError::RoomUnavailable(format!("хеширование пароля: {error}")))?
        .map_err(ApiError::RoomUnavailable)?;
    state
        .store
        .set_password(&account.id, &hash)
        .map_err(|error| storage_error(&error))?;
    state
        .store
        .revoke_account_sessions(&account.id)
        .map_err(|error| storage_error(&error))?;
    Ok(StatusCode::OK)
}

/// Создание учётки администратором. API создаёт только участников (спека У1, раздел 6).
async fn create_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<AccountDto>, ApiError> {
    let admin = session_account(&state, &headers)?;
    if !admin.is_admin {
        return Err(ApiError::Forbidden);
    }
    let request: CreateAccountRequestDto = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
    let Some(username) = store::normalize_username(&request.username) else {
        return Err(ApiError::BadRequest);
    };
    if !store::display_name_is_valid(&request.display_name) || !store::password_is_valid(&request.password) {
        return Err(ApiError::BadRequest);
    }
    if state
        .store
        .account_by_username(&username)
        .map_err(|error| storage_error(&error))?
        .is_some()
    {
        return Err(ApiError::BadRequest); // логин занят
    }
    let password = request.password.clone();
    // Блокирующий аргон2 — вне тредов tokio (conventions.md, раздел 13).
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&password))
        .await
        .map_err(|error| ApiError::RoomUnavailable(format!("хеширование пароля: {error}")))?
        .map_err(ApiError::RoomUnavailable)?;
    let account = StoredAccount {
        id: random_account_id(),
        username,
        display_name: request.display_name.trim().to_string(),
        password_hash: hash,
        is_admin: false,
    };
    state
        .store
        .create_account(&account, store::now_unix())
        .map_err(|error| storage_error(&error))?;
    Ok(Json(AccountDto::from(&account)))
}

/// Сброс потерянного пароля учётки. Почты нет — сам человек восстановиться не
/// может, пароль задаёт администратор (зонтик, раздел 6).
async fn admin_set_password(
    State(state): State<AppState>,
    Path(username): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let admin = session_account(&state, &headers)?;
    if !admin.is_admin {
        return Err(ApiError::Forbidden);
    }
    let request: SetPasswordRequestDto = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
    if !store::password_is_valid(&request.password) {
        return Err(ApiError::BadRequest);
    }
    let Some(username) = store::normalize_username(&username) else {
        return Err(ApiError::BadRequest);
    };
    let Some(target) = state
        .store
        .account_by_username(&username)
        .map_err(|error| storage_error(&error))?
    else {
        return Err(ApiError::UnknownAccount);
    };
    let password = request.password.clone();
    // Блокирующий аргон2 — вне тредов tokio (conventions.md, раздел 13).
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&password))
        .await
        .map_err(|error| ApiError::RoomUnavailable(format!("хеширование пароля: {error}")))?
        .map_err(ApiError::RoomUnavailable)?;
    state
        .store
        .set_password(&target.id, &hash)
        .map_err(|error| storage_error(&error))?;
    state
        .store
        .revoke_account_sessions(&target.id)
        .map_err(|error| storage_error(&error))?;
    Ok(StatusCode::OK)
}

pub mod dto;
pub mod gate;
pub(crate) mod observe;
mod transfers;
mod v1;
mod webhook;
mod workers;

#[cfg(test)]
mod tests;
