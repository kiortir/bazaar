use std::time::Duration;

use base64::Engine;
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

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("токен LiveKit не удалось подписать")]
    TokenSigning,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TokenResponse {
    pub url: String,
    pub token: String,
    /// Ключ шифрования: 32 байта в base64url без заполнения. Клиент берёт его отсюда
    /// при каждом входе и нигде не хранит.
    pub key: String,
}

/// Подписывает токен для первого подключения к комнате `LiveKit`. Токен несёт случайный
/// идентификатор участника, имя и права публиковать медиа и данные и подписываться.
///
/// # Errors
///
/// Возвращает [`TokenError::TokenSigning`], если токен не удалось подписать ключом
/// из конфигурации.
pub fn issue_token(cfg: &TokenConfig, room: &str, key: &[u8; 32], name: &str) -> Result<TokenResponse, TokenError> {
    let token = AccessToken::with_api_key(&cfg.livekit_key, &cfg.livekit_secret)
        .with_identity(&random_identity())
        .with_name(name)
        .with_ttl(Duration::from_secs(cfg.token_ttl_secs))
        .with_grants(VideoGrants {
            room_join: true,
            room: room.to_string(),
            can_publish: Some(true),
            can_subscribe: Some(true),
            can_publish_data: Some(true),
            ..Default::default()
        })
        .to_jwt()
        .map_err(|_| TokenError::TokenSigning)?;

    Ok(TokenResponse {
        url: cfg.livekit_url.clone(),
        token,
        key: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;

    fn cfg() -> TokenConfig {
        TokenConfig {
            livekit_url: "wss://lk.example.com".into(),
            livekit_key: "key".into(),
            livekit_secret: "secret".into(),
            token_ttl_secs: 600,
        }
    }

    fn jwt_payload(token: &str) -> serde_json::Value {
        let payload = token.split('.').nth(1).unwrap();
        let bytes = B64.decode(payload).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn token_carries_room_name_and_grants() {
        let resp = issue_token(&cfg(), "Ab3xYzQwEr12-default", &[9; 32], "Анна").unwrap();
        assert_eq!(resp.url, "wss://lk.example.com");
        let payload = jwt_payload(&resp.token);
        assert_eq!(payload["video"]["room"], "Ab3xYzQwEr12-default");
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
    }

    #[test]
    fn token_response_carries_the_key() {
        let resp = issue_token(&cfg(), "Ab3xYzQwEr12-default", &[9; 32], "Анна").unwrap();
        // 32 байта в base64url без заполнения — 43 символа.
        assert_eq!(resp.key.len(), 43);
        assert_eq!(B64.decode(&resp.key).unwrap(), vec![9; 32]);
    }
}
