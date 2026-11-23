use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use rand::RngCore;

/// 12 символов base64url: 9 случайных байт.
pub fn random_room_name() -> String {
    let mut bytes = [0u8; 9];
    rand::thread_rng().fill_bytes(&mut bytes);
    B64.encode(bytes)
}

pub fn random_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    key
}

/// Идентификатор участника в LiveKit: уникальный, без пробелов.
pub fn random_identity() -> String {
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!("p_{}", B64.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_name_is_12_base64url_chars() {
        let name = random_room_name();
        assert_eq!(name.len(), 12);
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'), "{name}");
    }

    #[test]
    fn room_names_differ() {
        assert_ne!(random_room_name(), random_room_name());
    }

    #[test]
    fn random_key_is_32_bytes_and_differs() {
        assert_ne!(random_key(), random_key());
    }

    #[test]
    fn identity_has_prefix() {
        assert!(random_identity().starts_with("p_"));
    }
}
