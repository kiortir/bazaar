use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};

use kiotalk_core::APP_NAME;
use kiotalk_core::link::Link;

use crate::{
    auth::{self, Identity, LoginLimiter},
    config::Config,
    http::dto::{
        AccountDto, ApiError, ChangePasswordRequestDto, CreateAccountRequestDto, CreateServerRequestDto,
        CreatedServerResponse, LoginRequestDto, LoginResponse, ParticipantDto, ParticipantsResponse, RoomDto,
        ServerDto, ServerResponse, SetPasswordRequestDto, TokenRequestDto,
    },
    http::gate::RoomGate,
    ident::{random_account_id, random_id, random_key, random_link_secret, random_session_token},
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
        .route("/j", get(page))
        .route("/api/login", post(login))
        .route("/api/me", get(me))
        .route("/api/logout", post(logout))
        .route("/api/me/password", post(change_password))
        .route("/api/accounts", post(create_account))
        .route("/api/accounts/{username}/password", post(admin_set_password))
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
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html)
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
    expected.len() == actual.len() && expected.iter().zip(actual).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// Участник: тот, кто предъявил секрет ссылки. Секрета нет в базе — 403 `invalid_link`,
/// других отказов по ссылке нет: у неё нет ни срока, ни отзыва.
fn server_for(state: &AppState, headers: &HeaderMap) -> Result<StoredServer, ApiError> {
    let secret = bearer(headers).ok_or(ApiError::InvalidLink)?;
    state
        .store
        .server_by_link(&store::link_hash(secret))
        .map_err(|error| storage_error(&error))?
        .ok_or(ApiError::InvalidLink)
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
        rooms: vec![StoredRoom {
            id: DEFAULT_ROOM_ID.to_string(),
            name: DEFAULT_ROOM_NAME.to_string(),
        }],
    };
    state
        .store
        .create_server(&server, &store::link_hash(&secret), store::now_unix())
        .map_err(|error| storage_error(&error))?;
    let link = Link {
        base: state.cfg.public_url.clone(),
        secret,
    };
    let StoredServer { id, name, rooms, .. } = server;
    Ok(Json(CreatedServerResponse {
        id,
        name,
        url: link.url(),
        rooms: rooms.into_iter().map(RoomDto::from).collect(),
    }))
}

/// Проверка ссылки: читает только базу, ничего не создаёт.
async fn server(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<ServerResponse>, ApiError> {
    let stored = server_for(&state, &headers)?;
    let response = ServerResponse {
        server: ServerDto {
            id: stored.id.clone(),
            name: stored.name.clone(),
        },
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
    let listed = state
        .gate
        .participants(asked)
        .await
        .map_err(|error| ApiError::RoomUnavailable(error.0))?;
    Ok(Json(ParticipantsResponse {
        participants: listed.into_iter().map(ParticipantDto::from).collect(),
    }))
}

/// Порядок проверок: ссылка, комната, имя, затем комната `LiveKit` и токен.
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
        issue_token(&tokens, &livekit_room, &stored.key, request.name.trim()).map_err(|error| match error {
            TokenError::TokenSigning => ApiError::RoomUnavailable("не удалось подписать токен".to_string()),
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

#[cfg(test)]
mod tests;
