#[derive(Clone, Debug)]
pub struct Config {
    pub listen: String,
    pub livekit_url: String,
    pub livekit_api: String,
    pub livekit_key: String,
    pub livekit_secret: String,
    pub token_ttl_secs: u64,
    /// Путь к файлу базы SQLite (`KIOTALK_DB`): серверы, составы и ключи шифрования.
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
            livekit_url: required("KIOTALK_LIVEKIT_URL")?,
            livekit_api: required("KIOTALK_LIVEKIT_API")?,
            livekit_key: required("KIOTALK_LIVEKIT_KEY")?,
            livekit_secret: required("KIOTALK_LIVEKIT_SECRET")?,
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

    const REQUIRED: [(&str, &str); 5] = [
        ("KIOTALK_LIVEKIT_URL", "wss://voice.example.com"),
        ("KIOTALK_LIVEKIT_API", "http://127.0.0.1:7880"),
        ("KIOTALK_LIVEKIT_KEY", "key"),
        ("KIOTALK_LIVEKIT_SECRET", "secret"),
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
        // Переменные ссылок и секрет организатора ушли: оставшиеся в окружении
        // переменные не читаются и ошибкой не становятся. Имена развёртывания
        // (с опечаткой `KIOTALT_`) не меняются — переход конфига стенда в У7.
        let mut leftover: Vec<_> = REQUIRED.to_vec();
        leftover.push(("KIOTALK_LINK_SECRET", "unused"));
        leftover.push(("KIOTALK_LINK_TTL_SECS", "soon"));
        leftover.push(("KIOTALT_PUBLIC_URL", "unused"));
        leftover.push(("KIOTALT_ORGANIZER_SECRET", "unused"));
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
