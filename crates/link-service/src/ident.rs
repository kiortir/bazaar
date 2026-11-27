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

/// Секрет ссылки: 16 случайных байтов в base64url без заполнения — 22 символа.
#[must_use]
pub fn random_link_secret() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    B64.encode(bytes)
}

/// Идентификатор участника в `LiveKit`: уникальный, без пробелов.
#[must_use]
pub fn random_identity() -> String {
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!("p_{}", B64.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiotalk_core::link::{Link, SECRET_LEN};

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
    fn link_secret_fits_the_link_format() {
        let secret = random_link_secret();
        assert_eq!(secret.len(), SECRET_LEN);
        assert!(is_base64url(&secret), "{secret}");
        // Секрет, который сервис сам породил, клиент обязан прочитать.
        let link = Link::parse(&format!("https://voice.example.com/j#s={secret}")).unwrap();
        assert_eq!(link.secret, secret);
        assert_ne!(random_link_secret(), random_link_secret());
    }

    #[test]
    fn identity_has_prefix() {
        assert!(random_identity().starts_with("p_"));
    }
}
