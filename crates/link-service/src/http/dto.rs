//! Проводка: тела запросов и ответов (`*Dto`, `*Response`), их сборка из доменных
//! типов и ошибка API с HTTP-ответом (`ApiError`).

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use livekit_protocol as proto;
use serde::{Deserialize, Serialize};

use crate::store::{StoredAccount, StoredRoom};

#[derive(Deserialize)]
pub struct CreateServerRequestDto {
    pub name: String,
}

#[derive(Deserialize)]
pub struct TokenRequestDto {
    pub name: String,
}

#[derive(Deserialize)]
pub struct LoginRequestDto {
    pub username: String,
    pub password: String,
}

/// Тело `POST /api/me/password`: старый и новый пароль.
#[derive(Deserialize)]
pub struct ChangePasswordRequestDto {
    pub old: String,
    pub new: String,
}

/// Тело `POST /api/accounts`: логин, отображаемое имя и пароль новой учётки.
#[derive(Deserialize)]
pub struct CreateAccountRequestDto {
    pub username: String,
    pub display_name: String,
    pub password: String,
}

/// Тело `POST /api/accounts/<логин>/password`: новый пароль учётки.
#[derive(Deserialize)]
pub struct SetPasswordRequestDto {
    pub password: String,
}

#[derive(Serialize)]
pub struct RoomDto {
    pub id: String,
    pub name: String,
}

impl From<StoredRoom> for RoomDto {
    fn from(room: StoredRoom) -> Self {
        Self {
            id: room.id,
            name: room.name,
        }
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

/// Учётная запись в ответах API. Хеш пароля наружу не выходит (спека У1, раздел 6).
#[derive(Serialize)]
pub struct AccountDto {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub is_admin: bool,
}

impl From<&StoredAccount> for AccountDto {
    fn from(account: &StoredAccount) -> Self {
        Self {
            id: account.id.clone(),
            username: account.username.clone(),
            display_name: account.display_name.clone(),
            is_admin: account.is_admin,
        }
    }
}

/// Ответ `POST /api/login`.
#[derive(Serialize)]
pub struct LoginResponse {
    pub token: String,
    pub account: AccountDto,
}

pub enum ApiError {
    Unauthorized,
    BadRequest,
    InvalidLink,
    UnknownRoom,
    Forbidden,      // 403 "forbidden": сессия есть, прав нет
    UnknownAccount, // 404 "unknown_account": логина нет
    /// `LiveKit` или база не ответили; в значении — причина.
    RoomUnavailable(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, detail) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized", String::new()),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "bad_request", String::new()),
            Self::InvalidLink => (StatusCode::FORBIDDEN, "invalid_link", String::new()),
            Self::UnknownRoom => (StatusCode::NOT_FOUND, "unknown_room", String::new()),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden", String::new()),
            Self::UnknownAccount => (StatusCode::NOT_FOUND, "unknown_account", String::new()),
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
