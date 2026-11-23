use std::time::Duration;

use kiotalk_core::invite::Invite;
use livekit_api::access_token::{AccessToken, VideoGrants};
use serde::Serialize;

use crate::ident::random_identity;

#[derive(Clone, Debug)]
pub struct TokenConfig {
    pub livekit_url: String,
    pub livekit_key: String,
    pub livekit_secret: String,
    pub token_ttl_secs: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TokenError {
    InvalidInvite,
    BadName,
    TokenSigning,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TokenResponse {
    pub url: String,
    pub token: String,
}

pub fn issue_token(
    cfg: &TokenConfig,
    invite: &Invite,
    link_secret: &[u8],
    name: &str,
    now: u64,
) -> Result<TokenResponse, TokenError> {
    invite.verify(link_secret, now).map_err(|_| TokenError::InvalidInvite)?;

    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(TokenError::BadName);
    }

    let token = AccessToken::with_api_key(&cfg.livekit_key, &cfg.livekit_secret)
        .with_identity(&random_identity())
        .with_name(name)
        .with_ttl(Duration::from_secs(cfg.token_ttl_secs))
        .with_grants(VideoGrants {
            room_join: true,
            room: invite.room.clone(),
            can_publish: Some(true),
            can_subscribe: Some(true),
            can_publish_data: Some(true),
            ..Default::default()
        })
        .to_jwt()
        .map_err(|_| TokenError::TokenSigning)?;

    Ok(TokenResponse { url: cfg.livekit_url.clone(), token })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    const LINK_SECRET: &[u8] = b"link-secret-for-tests";

    fn cfg() -> TokenConfig {
        TokenConfig {
            livekit_url: "wss://lk.example.com".into(),
            livekit_key: "key".into(),
            livekit_secret: "secret".into(),
            token_ttl_secs: 600,
        }
    }

    fn invite() -> Invite {
        Invite::create("room1", 2_000, [7u8; 32], LINK_SECRET)
    }

    fn jwt_payload(token: &str) -> serde_json::Value {
        let payload = token.split('.').nth(1).unwrap();
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn token_carries_room_name_and_grants() {
        let resp = issue_token(&cfg(), &invite(), LINK_SECRET, "  Анна ", 1_000).unwrap();
        assert_eq!(resp.url, "wss://lk.example.com");
        let payload = jwt_payload(&resp.token);
        assert_eq!(payload["video"]["room"], "room1");
        assert_eq!(payload["video"]["roomJoin"], true);
        assert_eq!(payload["video"]["canPublish"], true);
        assert_eq!(payload["video"]["canSubscribe"], true);
        assert_eq!(payload["name"], "Анна");
    }

    #[test]
    fn token_is_rejected_for_bad_invite() {
        let mut tampered = invite();
        tampered.room = "room2".into();
        assert_eq!(issue_token(&cfg(), &tampered, LINK_SECRET, "Анна", 1_000), Err(TokenError::InvalidInvite));
        assert_eq!(issue_token(&cfg(), &invite(), LINK_SECRET, "Анна", 2_000), Err(TokenError::InvalidInvite));
    }

    #[test]
    fn token_is_rejected_for_blank_or_long_name() {
        assert_eq!(issue_token(&cfg(), &invite(), LINK_SECRET, "   ", 1_000), Err(TokenError::BadName));
        let long = "я".repeat(65);
        assert_eq!(issue_token(&cfg(), &invite(), LINK_SECRET, &long, 1_000), Err(TokenError::BadName));
    }
}
