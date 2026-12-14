//! Полный список доступен администратору. В комнате показываем только тех,
//! кто может помогать с конкретной записью.

use super::{ApiError, AppState, StoredAccount, session_account, v1::Code};
use crate::workers::Assignment;
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub(super) struct Filter {
    #[serde(default)]
    cursor: String,
    view: Option<String>,
    room_id: Option<String>,
}

fn actor(state: &AppState, headers: &HeaderMap, admin: bool) -> Result<StoredAccount, Code> {
    let account = session_account(state, headers).map_err(|e| match e {
        ApiError::Unauthorized => Code::Unauthorized,
        _ => Code::Unavailable,
    })?;
    if !state.cfg.rollout.workers || state.cfg.public_url.is_none() {
        return Err(Code::NotFound);
    }
    if admin && !account.is_admin {
        return Err(Code::Forbidden);
    }
    Ok(account)
}

fn reply(body: impl Serialize) -> Response {
    ([(CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn page<T: Serialize>(mut items: Vec<T>, key: impl Fn(&T) -> &str) -> Response {
    let more = items.len() > 50;
    items.truncate(50);
    let next = items.last().filter(|_| more).map(key);
    reply(serde_json::json!({"next_cursor":next,"items":items}))
}

pub(super) async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server): Path<String>,
    Query(filter): Query<Filter>,
) -> Result<Response, Code> {
    let account = actor(&state, &headers, false)?;
    if !account.is_admin || filter.view.as_deref() == Some("notice") || filter.room_id.is_some() {
        return Ok(reply(state.store.notice(
            &server,
            &account.id,
            filter.room_id.as_deref(),
        )?));
    }
    Ok(page(state.store.candidates(&server, None, &filter.cursor)?, |v| {
        &v.device_id
    }))
}

pub(super) async fn candidate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((server, account)): Path<(String, String)>,
    Query(filter): Query<Filter>,
) -> Result<Response, Code> {
    actor(&state, &headers, true)?;
    Ok(page(
        state.store.candidates(&server, Some(&account), &filter.cursor)?,
        |v| &v.device_id,
    ))
}

pub(super) async fn assign(
    State(state): State<AppState>,
    headers: HeaderMap,
    method: Method,
    Path((server, account)): Path<(String, String)>,
    body: Bytes,
) -> Result<Response, Code> {
    actor(&state, &headers, true)?;
    if body.len() > 16_384 {
        return Err(Code::TooLarge);
    }
    let change: Assignment = serde_json::from_slice(&body).map_err(|_| Code::BadRequest)?;
    Ok(reply(state.store.assign(
        &server,
        &account,
        &change,
        method == Method::PUT,
    )?))
}

pub(super) async fn offers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(device): Path<String>,
    Query(filter): Query<Filter>,
) -> Result<Response, Code> {
    let account = actor(&state, &headers, false)?;
    Ok(page(state.store.offers(&account.id, &device, &filter.cursor)?, |v| {
        &v.server_id
    }))
}
