//! Ответы нового API отделены от прежних маршрутов входа и комнат.

use crate::devices::{Failure as DeviceFailure, Session};
use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, OriginalUri, Request, State},
    http::{HeaderMap, Method, StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use kiotalk_publication::registration::{Command, Signed};
use serde::Serialize;

use super::{ApiError, AppState, random_id, session_account};

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Code {
    Unauthorized,
    Unavailable,
    BadRequest,
    Forbidden,
    NotFound,
    Conflict,
    StaleFence,
    CursorExpired,
    RecipientsChanged,
    KeyPending,
    RateLimited,
    TooLarge,
}

#[derive(Serialize)]
struct Failure {
    code: Code,
    #[serde(skip_serializing_if = "Option::is_none")]
    meeting_id: Option<String>,
    retry_after_ms: Option<u64>,
    request_id: String,
}

impl IntoResponse for Code {
    fn into_response(self) -> Response {
        let (status, retry_after_ms) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, None),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, Some(5000)),
            Self::BadRequest => (StatusCode::BAD_REQUEST, None),
            Self::Forbidden => (StatusCode::FORBIDDEN, None),
            Self::NotFound => (StatusCode::NOT_FOUND, None),
            Self::CursorExpired => (StatusCode::GONE, None),
            Self::Conflict | Self::StaleFence | Self::RecipientsChanged | Self::KeyPending => {
                (StatusCode::CONFLICT, None)
            }
            Self::RateLimited => (StatusCode::TOO_MANY_REQUESTS, Some(120_000)),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, None),
        };
        let failure = Failure {
            code: self,
            meeting_id: None,
            retry_after_ms,
            request_id: random_id(),
        };
        (status, [(CACHE_CONTROL, "no-store")], Json(failure)).into_response()
    }
}

#[derive(Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "независимые флаги протокола, любую функцию можно выключить отдельно"
)]
struct Features {
    workers: bool,
    devices: bool,
    meetings: bool,
    inputs: bool,
    jobs: bool,
    queue: bool,
    audio_grants: bool,
    original_transfer: bool,
    revision_retry: bool,
    publication: bool,
    recent: bool,
    transcription: bool,
    direct_transfer: bool,
    history: bool,
    agents: bool,
}

#[derive(Serialize)]
struct Limits {
    block_bytes: usize,
    frame_bytes: usize,
    page_size: usize,
    max_page_size: usize,
}

#[derive(Serialize)]
struct Capabilities {
    api_version: u32,
    input_version: u32,
    encryption_version: u32,
    features: Features,
    limits: Limits,
}

pub(super) async fn capabilities(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Code> {
    session_account(&state, &headers).map_err(|e| match e {
        ApiError::Unauthorized => Code::Unauthorized,
        _ => Code::Unavailable,
    })?;
    let mode = state.cfg.rollout;
    let body = Capabilities {
        api_version: 1,
        input_version: 1,
        encryption_version: 1,
        features: Features {
            workers: mode.workers,
            devices: mode.history,
            meetings: mode.registration,
            inputs: mode.claims,
            jobs: mode.claims,
            queue: mode.claims,
            audio_grants: mode.history,
            original_transfer: mode.direct,
            revision_retry: mode.claims,
            publication: mode.claims,
            recent: mode.history,
            transcription: mode.claims && mode.registration,
            direct_transfer: mode.direct,
            history: mode.history,
            agents: mode.agents,
        },
        limits: Limits {
            block_bytes: 1_048_576,
            frame_bytes: 16_384,
            page_size: 50,
            max_page_size: 100,
        },
    };
    Ok(([(CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

impl From<DeviceFailure> for Code {
    fn from(error: DeviceFailure) -> Self {
        match error {
            DeviceFailure::Rejected => Self::Forbidden,
            DeviceFailure::RecipientsChanged => Self::RecipientsChanged,
            DeviceFailure::StaleFence => Self::StaleFence,
            DeviceFailure::CursorExpired => Self::CursorExpired,
            DeviceFailure::KeyPending => Self::KeyPending,
            DeviceFailure::NotFound => Self::NotFound,
            DeviceFailure::Conflict | DeviceFailure::Recording(_) => Self::Conflict,
            DeviceFailure::Limit => Self::RateLimited,
            DeviceFailure::Storage => Self::Unavailable,
        }
    }
}

pub(super) use crate::store::now_ms;

fn device_session<'a>(state: &'a AppState, headers: &HeaderMap, account: &'a str) -> Result<Session<'a>, Code> {
    if !state.cfg.rollout.history {
        return Err(Code::NotFound);
    }
    Ok(Session {
        account,
        service: state.cfg.public_url.as_deref().ok_or(Code::NotFound)?,
        token_hash: crate::store::session_token_hash(super::bearer(headers).ok_or(Code::Unauthorized)?),
        now_ms,
    })
}

fn account(state: &AppState, headers: &HeaderMap) -> Result<String, Code> {
    session_account(state, headers).map(|a| a.id).map_err(|e| match e {
        ApiError::Unauthorized => Code::Unauthorized,
        _ => Code::Unavailable,
    })
}

pub(super) async fn challenge(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Code> {
    let id = account(&state, &headers)?;
    let session = device_session(&state, &headers, &id)?;
    let result = state.store.issue_challenge(&session)?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

pub(super) async fn list_devices(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Code> {
    let id = account(&state, &headers)?;
    let session = device_session(&state, &headers, &id)?;
    let items = state.store.devices(session.account)?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(items)).into_response())
}

pub(super) async fn input_permit(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(meeting): axum::extract::Path<String>,
) -> Result<Response, Code> {
    let id = account(&state, &headers)?;
    let session = device_session(&state, &headers, &id)?;
    if !state.cfg.rollout.claims {
        return Err(Code::NotFound);
    }
    let permit = state.store.input_permit(session.account, &meeting)?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(permit)).into_response())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct QueueQuery {
    device_id: String,
    status_for: Option<String>,
    #[serde(default)]
    details: bool,
}

pub(super) async fn jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<QueueQuery>,
) -> Result<Response, Code> {
    let id = account(&state, &headers)?;
    let session = device_session(&state, &headers, &id)?;
    if !state.cfg.rollout.claims {
        return Err(Code::NotFound);
    }
    if let Some(id) = query.status_for {
        let status = state.store.status(&session, &query.device_id, &id)?;
        return Ok(([(CACHE_CONTROL, "no-store")], Json(status)).into_response());
    }
    let mut jobs = state.store.jobs(&session, &query.device_id)?;
    if !query.details {
        // Прежние клиенты ищут одну работу. Для подтверждения пакета
        // нужен полный снимок подходящих записей из одной транзакции.
        jobs.truncate(100);
        for item in &mut jobs {
            item.details = None;
        }
    }
    if !state.cfg.rollout.direct {
        jobs.retain(|job| !job.recording_id.is_empty());
    }
    Ok(([(CACHE_CONTROL, "no-store")], Json(jobs)).into_response())
}

/// Возможности в интерфейсе могут устареть во время перезапуска службы.
/// Чтение и отзыв остаются доступны независимо от выдачи новых заданий.
fn permitted(mode: crate::config::Rollout, command: &Command) -> Result<(), Code> {
    let enabled = match command {
        Command::Register { .. }
        | Command::Approve { .. }
        | Command::Revoke { .. }
        | Command::Recent
        | Command::History { .. }
        | Command::Changes { .. }
        | Command::Detail { .. }
        | Command::ReadVersion { .. }
        | Command::AudioGrants { .. } => mode.history,
        Command::AudioGrant(g) => mode.direct || g.original.is_none(),
        Command::Consent(_) => mode.workers,
        Command::Start(_) | Command::Finish(_) => mode.registration,
        Command::Input(_)
        | Command::Source(_)
        | Command::Retry(_)
        | Command::Restore(_)
        | Command::Claim(_)
        | Command::Heartbeat(_)
        | Command::Release(_)
        | Command::Recipients { .. }
        | Command::Publish { .. } => mode.claims,
        Command::Presence(p) => mode.claims && (!p.direct || mode.direct),
        Command::Transfer { .. } | Command::Downloads | Command::Download { .. } => mode.direct,
    };
    if mode.history && enabled {
        Ok(())
    } else {
        Err(Code::NotFound)
    }
}

// Для большого тела и GET подтверждение устройства передаётся отдельно.
// PUT подписывает хеш именно полученных байтов и ключ повтора.
pub(super) async fn publication(
    State(state): State<AppState>,
    axum::Extension(hub): axum::Extension<super::transfers::Hub>,
    headers: HeaderMap,
    method: Method,
    OriginalUri(uri): OriginalUri,
    raw: Request,
) -> Result<Response, Code> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    // Извлечение Bytes в аргументах прочитало бы весь результат до проверки сессии.
    // Даже поиск учётной записи может ждать единственное соединение с базой.
    let auth = state.clone();
    let (id, headers) = tokio::task::spawn_blocking(move || {
        let id = account(&auth, &headers)?;
        device_session(&auth, &headers, &id)?;
        Ok::<_, Code>((id, headers))
    })
    .await
    .map_err(|_| Code::Unavailable)??;
    let proof = headers
        .get("x-kiotalk-command")
        .filter(|v| v.len() <= 8192)
        .ok_or(Code::BadRequest)?;
    let bytes = URL_SAFE_NO_PAD.decode(proof.as_bytes()).map_err(|_| Code::BadRequest)?;
    let request: Signed = serde_json::from_slice(&bytes).map_err(|_| Code::BadRequest)?;
    let (expected, path) = request.command.route();
    if method.as_str() != expected || uri.path_and_query().is_none_or(|pq| pq.as_str() != path) {
        return Err(Code::BadRequest);
    }
    permitted(state.cfg.rollout, &request.command)?;
    if let Command::Publish { command_id, .. } = &request.command
        && headers
            .get("idempotency-key")
            .is_none_or(|v| v.as_bytes() != command_id.as_bytes())
    {
        return Err(Code::BadRequest);
    }

    // Сохраняем DefaultBodyLimit каждого маршрута, в том числе для потоковых тел.
    let body = Bytes::from_request(raw, &state).await.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Code::TooLarge
        } else {
            Code::BadRequest
        }
    })?;
    tokio::task::spawn_blocking(move || {
        // За время загрузки доступ могли отозвать. Подпись и одноразовый вызов
        // хранилище дополнительно проверяет в самой транзакции.
        if matches!(request.command, Command::Publish { .. }) && account(&state, &headers)? != id {
            return Err(Code::Unauthorized);
        }
        let session = device_session(&state, &headers, &id)?;
        publication_response(&state, &hub, &session, &request, &body)
    })
    .await
    .map_err(|_| Code::Unavailable)?
}

// Чтение и сериализация больших зашифрованных версий выполняются вне потока Tokio.
fn publication_response(
    state: &AppState,
    hub: &super::transfers::Hub,
    session: &Session<'_>,
    request: &Signed,
    body: &[u8],
) -> Result<Response, Code> {
    fn response(value: impl Serialize) -> Response {
        ([(CACHE_CONTROL, "no-store")], Json(value)).into_response()
    }

    let store = &state.store;
    Ok(match &request.command {
        Command::Downloads if body.is_empty() => response(store.download(session, request)?),
        Command::AudioGrants { .. } if body.is_empty() => response(store.audio_grants(session, request)?),
        Command::Transfer { operation, .. } => {
            let grant = store.transfer(session, request)?;
            response(hub.handle(grant, operation, body)?)
        }
        Command::History { .. } | Command::Changes { .. } | Command::Detail { .. } if body.is_empty() => {
            response(store.history(session, request)?)
        }
        Command::Recent if body.is_empty() => response(store.recent(session, request)?),
        Command::ReadVersion { .. } if body.is_empty() => response(store.delivery(session, request)?),
        Command::Recipients { .. } if body.is_empty() => response(store.recipients(session, request)?),
        Command::Publish { .. } => response(store.publish(session, request, body)?),
        _ => return Err(Code::BadRequest),
    })
}

pub(super) async fn signed_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, Code> {
    let id = account(&state, &headers)?;
    let session = device_session(&state, &headers, &id)?;
    if body.len() > 16_384 {
        return Err(Code::TooLarge);
    }
    let request: Signed = serde_json::from_slice(&body).map_err(|_| Code::BadRequest)?;
    let (expected, path) = request.command.route();
    if method.as_str() != expected || uri.path() != path || uri.query().is_some() {
        return Err(Code::BadRequest);
    }
    permitted(state.cfg.rollout, &request.command)?;
    if let Command::AudioGrant(_) = &request.command {
        let grants = state.store.audio_grants(&session, &request)?;
        return Ok(([(CACHE_CONTROL, "no-store")], Json(grants)).into_response());
    }
    if let Command::Download { .. } = &request.command {
        let reply = state.store.download(&session, &request)?;
        return Ok(([(CACHE_CONTROL, "no-store")], Json(reply)).into_response());
    }
    if matches!(
        request.command,
        Command::Presence(_) | Command::Claim(_) | Command::Heartbeat(_) | Command::Release(_)
    ) {
        let reply = state.store.job(&session, &request)?;
        return Ok(([(CACHE_CONTROL, "no-store")], Json(reply)).into_response());
    }
    if let Command::Retry(r) = &request.command
        && headers
            .get("idempotency-key")
            .is_none_or(|v| v.as_bytes() != r.command_id.as_bytes())
    {
        return Err(Code::BadRequest);
    }
    if matches!(
        request.command,
        Command::Input(_) | Command::Source(_) | Command::Retry(_)
    ) {
        let job = state.store.input(&session, &request)?;
        return Ok(([(CACHE_CONTROL, "no-store")], Json(job)).into_response());
    }
    if matches!(request.command, Command::Consent(_)) {
        let offer = state.store.consent(&session, &request)?;
        return Ok(([(CACHE_CONTROL, "no-store")], Json(offer)).into_response());
    }
    if let (Command::Start(start), true) = (&request.command, state.store.needs_snapshot(&session, &request)?) {
        let name = super::livekit_room_name(&start.server_id, &start.room_id);
        let gate = state.gate.as_ref();
        let room = super::gate::Instance {
            name,
            sid: start.room_sid.clone(),
        };
        let sample = async {
            let before = gate.instances(vec![room.name.clone()]).await.ok()?;
            if before.as_slice() != std::slice::from_ref(&room) {
                return None;
            }
            super::observe::sample(gate, room).await
        };
        if let Ok(Some(snapshot)) = tokio::time::timeout(std::time::Duration::from_secs(3), sample).await {
            state.store.record_snapshot(&snapshot)?;
        }
    }
    if let Command::Restore(r) = &request.command
        && headers
            .get("idempotency-key")
            .is_none_or(|v| v.as_bytes() != r.recording_id.as_bytes())
    {
        return Err(Code::BadRequest);
    }
    if matches!(
        request.command,
        Command::Start(_) | Command::Finish(_) | Command::Restore(_)
    ) {
        let receipt = match state.store.meeting(&session, &request) {
            Err(DeviceFailure::Recording(meeting_id)) => {
                let conflict = Failure {
                    code: Code::Conflict,
                    meeting_id: Some(meeting_id),
                    retry_after_ms: None,
                    request_id: random_id(),
                };
                return Ok((StatusCode::CONFLICT, [(CACHE_CONTROL, "no-store")], Json(conflict)).into_response());
            }
            result => result?,
        };
        return Ok(([(CACHE_CONTROL, "no-store")], Json(receipt)).into_response());
    }
    let result = state.store.change_device(&session, &request)?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(result)).into_response())
}
