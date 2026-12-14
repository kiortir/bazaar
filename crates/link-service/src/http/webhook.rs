//! Отдельная авторизация `LiveKit` по исходным байтам до разбора JSON.

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
};
use livekit_api::{
    access_token::TokenVerifier,
    webhooks::{WebhookError, WebhookReceiver},
};
use livekit_protocol::WebhookEvent;

use super::{AppState, v1::Code};
use crate::presence::{Event, Failure, Kind, Participant};

impl From<Failure> for Code {
    fn from(value: Failure) -> Self {
        match value {
            Failure::Invalid => Self::BadRequest,
            Failure::Conflict => Self::Conflict,
            Failure::Storage => Self::Unavailable,
        }
    }
}

fn parse(event: WebhookEvent) -> Result<Option<Event>, Code> {
    let mut at_ms = event
        .created_at
        .checked_mul(1000)
        .filter(|t| *t > 0 && *t <= i64::MAX - 999)
        .ok_or(Code::BadRequest)?;
    let mut seconds = true;
    let kind = match event.event.as_str() {
        "participant_joined" | "participant_left" => {
            let p = event.participant.ok_or(Code::BadRequest)?;
            let participant = Participant {
                account: p.identity,
                connection: p.sid,
            };
            if event.event == "participant_joined" {
                if p.joined_at_ms > at_ms + 999 || p.joined_at_ms < 0 {
                    return Err(Code::BadRequest);
                }
                if p.joined_at_ms > 0 {
                    at_ms = p.joined_at_ms;
                    seconds = false;
                }
                Kind::Joined(participant)
            } else {
                Kind::Left(participant)
            }
        }
        "room_finished" => Kind::Finished,
        // Включение дорожки, создание комнаты и сорвавшееся соединение не доказывают вход.
        _ => return Ok(None),
    };
    let room = event.room.ok_or(Code::BadRequest)?;
    Ok(Some(Event {
        id: event.id,
        name: room.name,
        sid: room.sid,
        kind,
        at_ms,
        seconds,
    }))
}

pub(super) async fn receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, Code> {
    if !state.cfg.rollout.registration || state.cfg.public_url.is_none() {
        return Err(Code::NotFound);
    }
    let auth = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(Code::Unauthorized)?;
    let receiver = WebhookReceiver::new(TokenVerifier::with_api_key(
        &state.cfg.livekit_key,
        &state.cfg.livekit_secret,
    ));
    let event = receiver
        .receive(
            std::str::from_utf8(&body).map_err(|_| Code::BadRequest)?,
            auth.strip_prefix("Bearer ").unwrap_or(auth),
        )
        .map_err(|err| match err {
            WebhookError::InvalidData(_) => Code::BadRequest,
            _ => Code::Unauthorized,
        })?;
    if let Some(event) = parse(event)? {
        tokio::task::spawn_blocking(move || state.store.record_event(&event))
            .await
            .map_err(|_| Code::Unavailable)??;
    }
    Ok(StatusCode::NO_CONTENT)
}
