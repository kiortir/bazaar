//! Проводка: тела запросов и ответов (`*Dto`, `*Response`), их сборка из доменных
//! типов и ошибка API с HTTP-ответом (`ApiError`).

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use livekit_protocol as proto;
use serde::{Deserialize, Serialize};

use crate::store::{StoredAccount, StoredMember, StoredRoom, StoredServer};

#[derive(Deserialize)]
pub struct CreateServerRequestDto {
    pub name: String,
}

/// Тело `POST /api/servers/<id>/members`: логин добавляемого участника.
#[derive(Deserialize)]
pub struct AddMemberRequestDto {
    pub username: String,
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

/// Тело `PUT /api/me`: новое отображаемое имя учётки сессии.
#[derive(Deserialize)]
pub struct UpdateMeRequestDto {
    pub display_name: String,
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

/// Сервер с комнатами: ответ создания и элемент «моих серверов».
#[derive(Serialize)]
pub struct ServerOverviewDto {
    pub id: String,
    pub name: String,
    pub rooms: Vec<RoomDto>,
}

impl From<&StoredServer> for ServerOverviewDto {
    fn from(server: &StoredServer) -> Self {
        Self {
            id: server.id.clone(),
            name: server.name.clone(),
            rooms: server.rooms.iter().cloned().map(RoomDto::from).collect(),
        }
    }
}

/// Ответ `GET /api/my/servers`.
#[derive(Serialize)]
pub struct MyServersResponse {
    pub servers: Vec<ServerOverviewDto>,
}

/// Ответ `GET /api/accounts`: все учётные записи (только администратор).
#[derive(Serialize)]
pub struct AccountsResponse {
    pub accounts: Vec<AccountDto>,
}

/// Ответ `GET /api/servers`: все серверы — тот же вид, что «мои серверы».
#[derive(Serialize)]
pub struct ServersResponse {
    pub servers: Vec<ServerOverviewDto>,
}

#[derive(Serialize)]
pub struct ServerDto {
    pub id: String,
    pub name: String,
}

/// Участник сервера в ответах API. `id` — постоянный идентификатор учётки, он же
/// identity в `LiveKit`: ключ сопоставления состава и комнаты в У6 (решение плана).
#[derive(Serialize)]
pub struct MemberDto {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub is_admin: bool,
}

impl From<&StoredMember> for MemberDto {
    fn from(member: &StoredMember) -> Self {
        Self {
            id: member.account_id.clone(),
            username: member.username.clone(),
            display_name: member.display_name.clone(),
            is_admin: member.is_admin,
        }
    }
}

impl From<&StoredAccount> for MemberDto {
    fn from(account: &StoredAccount) -> Self {
        Self {
            id: account.id.clone(),
            username: account.username.clone(),
            display_name: account.display_name.clone(),
            is_admin: account.is_admin,
        }
    }
}

/// Ответ `GET /api/servers/<id>`: сервер, комнаты и полный состав.
#[derive(Serialize)]
pub struct ServerResponse {
    pub server: ServerDto,
    pub rooms: Vec<RoomDto>,
    pub members: Vec<MemberDto>,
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
    UnknownRoom,
    Forbidden,         // 403 "forbidden": сессия есть, прав нет
    UnknownAccount,    // 404 "unknown_account": логина нет
    UnknownServer,     // 404 "unknown_server": сервера нет
    UnknownMembership, // 404 "unknown_membership": участия в составе нет
    /// `LiveKit` или база не ответили; в значении — причина.
    RoomUnavailable(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, detail) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized", String::new()),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "bad_request", String::new()),
            Self::UnknownRoom => (StatusCode::NOT_FOUND, "unknown_room", String::new()),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden", String::new()),
            Self::UnknownAccount => (StatusCode::NOT_FOUND, "unknown_account", String::new()),
            Self::UnknownServer => (StatusCode::NOT_FOUND, "unknown_server", String::new()),
            Self::UnknownMembership => (StatusCode::NOT_FOUND, "unknown_membership", String::new()),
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
