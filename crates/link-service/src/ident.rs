use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use rand::RngCore;

/// 12 символов base64url: 9 случайных байт. Так рождаются идентификаторы серверов.
#[must_use]
pub fn random_id() -> String {
    let mut bytes = [0u8; 9];
    rand::thread_rng().fill_bytes(&mut bytes);
    B64.encode(bytes)
}

#[must_use]
pub fn random_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    key
}

/// Идентификатор учётной записи: `UUIDv7` — упорядочен по времени заводки (RFC 9562).
#[must_use]
pub fn random_account_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Токен сессии: 32 случайных байта в base64url без заполнения — 43 символа.
/// В базе остаётся только его SHA-256.
#[must_use]
pub fn random_session_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    B64.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_base64url(text: &str) -> bool {
        text.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    }

    #[test]
    fn id_is_12_base64url_chars() {
        let id = random_id();
        assert_eq!(id.len(), 12);
        assert!(is_base64url(&id), "{id}");
    }

    #[test]
    fn ids_differ() {
        assert_ne!(random_id(), random_id());
    }

    #[test]
    fn random_key_is_32_bytes_and_differs() {
        assert_ne!(random_key(), random_key());
        assert_eq!(random_key().len(), 32);
    }

    #[test]
    fn account_id_is_uuidv7() {
        let id = random_account_id();
        let parsed = uuid::Uuid::parse_str(&id).unwrap();
        assert_eq!(parsed.get_version_num(), 7, "{id}");
        assert_ne!(random_account_id(), random_account_id());
    }

    #[test]
    fn consecutive_account_ids_are_ordered_by_creation() {
        let first = random_account_id();
        let second = random_account_id();
        assert!(
            first < second,
            "UUIDv7 упорядочен по времени заводки: {first} !< {second}"
        );
    }

    #[test]
    fn session_token_is_43_base64url_chars() {
        let token = random_session_token();
        assert_eq!(token.len(), 43, "{token}");
        assert!(is_base64url(&token), "{token}");
        assert_ne!(random_session_token(), random_session_token());
    }
}
