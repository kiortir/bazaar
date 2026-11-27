#[derive(Clone, Debug)]
pub struct Config {
    pub listen: String,
    pub public_url: String,
    pub livekit_url: String,
    pub livekit_api: String,
    pub livekit_key: String,
    pub livekit_secret: String,
    pub organizer_secret: String,
    pub token_ttl_secs: u64,
    /// Путь к файлу базы SQLite (`KIOTALK_DB`): серверы, комнаты и ключи шифрования.
    pub db: String,
}

impl Config {
    /// Читает настройки через `lookup`: окружение на практике, словарь в тестах.
    ///
    /// # Errors
    ///
    /// Возвращает текст ошибки, если обязательная переменная не задана или
    /// `KIOTALK_TOKEN_TTL_SECS` задана не числом.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let required = |name: &str| lookup(name).ok_or_else(|| format!("не задана переменная {name}"));
        let secs = |name: &str, default: u64| match lookup(name) {
            Some(value) => value
                .parse()
                .map_err(|_| format!("переменная {name} не число: {value}")),
            None => Ok(default),
        };
        Ok(Self {
            listen: lookup("KIOTALK_LISTEN").unwrap_or_else(|| "127.0.0.1:8080".to_string()),
            public_url: required("KIOTALK_PUBLIC_URL")?,
            livekit_url: required("KIOTALK_LIVEKIT_URL")?,
            livekit_api: required("KIOTALK_LIVEKIT_API")?,
            livekit_key: required("KIOTALK_LIVEKIT_KEY")?,
            livekit_secret: required("KIOTALK_LIVEKIT_SECRET")?,
            organizer_secret: required("KIOTALK_ORGANIZER_SECRET")?,
            db: required("KIOTALK_DB")?,
            // Срок токена — параметр транспорта и сессию не ограничивает: 6 часов, как раньше.
            token_ttl_secs: secs("KIOTALK_TOKEN_TTL_SECS", 21_600)?,
        })
    }

    /// # Errors
    ///
    /// Возвращает текст ошибки чтения окружения: обязательная переменная не задана
    /// или число в `KIOTALK_TOKEN_TTL_SECS` не разбирается.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const REQUIRED: [(&str, &str); 7] = [
        ("KIOTALK_PUBLIC_URL", "https://voice.example.com"),
        ("KIOTALK_LIVEKIT_URL", "wss://voice.example.com"),
        ("KIOTALK_LIVEKIT_API", "http://127.0.0.1:7880"),
        ("KIOTALK_LIVEKIT_KEY", "key"),
        ("KIOTALK_LIVEKIT_SECRET", "secret"),
        ("KIOTALK_ORGANIZER_SECRET", "organizer"),
        ("KIOTALK_DB", "/var/lib/kiotalk/link.db"),
    ];

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn missing_variable_is_named() {
        let pairs: Vec<_> = REQUIRED
            .iter()
            .copied()
            .filter(|(key, _)| *key != "KIOTALK_DB")
            .collect();
        let error = Config::from_lookup(lookup(&pairs)).unwrap_err();
        assert!(error.contains("KIOTALK_DB"), "{error}");
    }

    #[test]
    fn defaults_are_applied() {
        let cfg = Config::from_lookup(lookup(&REQUIRED)).unwrap();
        assert_eq!(cfg.listen, "127.0.0.1:8080");
        // Шесть часов: срок токена не ограничивает сессию, сервер сам шлёт обновления.
        assert_eq!(cfg.token_ttl_secs, 21_600);
        assert_eq!(cfg.db, "/var/lib/kiotalk/link.db");
    }

    #[test]
    fn old_link_variables_are_ignored() {
        // Срок и подпись ссылки ушли вместе с переменными: оставшиеся в окружении
        // переменные не читаются и ошибкой не становятся.
        let mut leftover: Vec<_> = REQUIRED.to_vec();
        leftover.push(("KIOTALK_LINK_SECRET", "unused"));
        leftover.push(("KIOTALK_LINK_TTL_SECS", "soon"));
        let cfg = Config::from_lookup(lookup(&leftover)).unwrap();
        assert_eq!(cfg.token_ttl_secs, 21_600);
    }

    #[test]
    fn bad_number_is_reported() {
        let mut pairs: Vec<_> = REQUIRED.to_vec();
        pairs.push(("KIOTALK_TOKEN_TTL_SECS", "soon"));
        let error = Config::from_lookup(lookup(&pairs)).unwrap_err();
        assert!(error.contains("KIOTALK_TOKEN_TTL_SECS"), "{error}");
    }
}
