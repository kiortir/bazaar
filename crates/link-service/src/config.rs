use axum::http::Uri;

/// Возможности включаются явно. Без родительской возможности зависимые
/// операции остаются недоступны даже при сохранённых настройках пилота.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "шесть отдельных переключателей развёртывания"
)]
pub struct Rollout {
    pub history: bool,
    pub registration: bool,
    pub claims: bool,
    pub direct: bool,
    pub workers: bool,
    pub agents: bool,
}

impl Rollout {
    fn load(coordinator: bool, lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let flag = |key: &str| match lookup(key).as_deref() {
            None | Some("0") => Ok(false),
            Some("1") => Ok(true),
            _ => Err(format!("переменная {key} должна быть 0 или 1")),
        };
        let history = flag("KIOTALK_HISTORY_READ")? && coordinator;
        let registration = flag("KIOTALK_RECORDING_REGISTRATION")? && history;
        let claims = flag("KIOTALK_RECOGNITION_CLAIMS")? && history;
        let direct = flag("KIOTALK_DIRECT_TRANSFER")? && claims;
        Ok(Self {
            history,
            registration,
            claims,
            direct,
            workers: flag("KIOTALK_TEAM_WORKERS")? && direct,
            agents: flag("KIOTALK_LOCAL_INTEGRATIONS")? && history,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub listen: String,
    /// Канонический адрес для подписей устройств. Без него доступен прежний режим.
    pub public_url: Option<String>,
    pub rollout: Rollout,
    pub livekit_url: String,
    pub livekit_api: String,
    pub livekit_key: String,
    pub livekit_secret: String,
    pub token_ttl_secs: u64,
    /// Путь к файлу базы `SQLite` (`KIOTALK_DB`): серверы, составы и ключи шифрования.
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
        let public_url = lookup("KIOTALK_COORDINATOR_URL")
            .filter(|value| !value.is_empty())
            .map(|value| value.trim_end_matches('/').to_owned());
        if let Some(url) = &public_url {
            let invalid = || "недопустимый адрес KIOTALK_COORDINATOR_URL".to_string();
            let uri = url.parse::<Uri>().map_err(|_| invalid())?;
            let local = matches!(uri.host(), Some("localhost" | "127.0.0.1" | "[::1]"));
            if !(uri.scheme_str() == Some("https") || (local && uri.scheme_str() == Some("http")))
                || uri.host().is_none_or(str::is_empty)
                || url.contains(['@', '?', '#', '\\'])
            {
                return Err(invalid());
            }
        }
        Ok(Self {
            rollout: Rollout::load(public_url.is_some(), &lookup)?,
            public_url,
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
    fn rollout_requires_explicit_switches_and_a_coordinator() {
        let mut pairs = REQUIRED.to_vec();
        let read = |pairs: &[(&str, &str)]| Config::from_lookup(lookup(pairs)).unwrap().rollout;
        pairs.push(("KIOTALK_DIRECT_TRANSFER", "1"));
        pairs.push(("KIOTALK_TEAM_WORKERS", "1"));
        assert_eq!(read(&pairs), Rollout::default());
        pairs.push(("KIOTALK_COORDINATOR_URL", "https://service.example"));
        assert_eq!(read(&pairs), Rollout::default());
        pairs.push(("KIOTALK_HISTORY_READ", "1"));
        assert_eq!(
            read(&pairs),
            Rollout {
                history: true,
                ..Rollout::default()
            }
        );
        pairs.push(("KIOTALK_RECOGNITION_CLAIMS", "1"));
        assert!(read(&pairs).workers);
        assert!(!read(&pairs).registration);
        pairs.push(("KIOTALK_DIRECT_TRANSFER", "0"));
        assert!(!read(&pairs).workers);
        assert!(read(&pairs).claims);
        pairs.push(("KIOTALK_LOCAL_INTEGRATIONS", "1"));
        pairs.push(("KIOTALK_RECORDING_REGISTRATION", "1"));
        pairs.push(("KIOTALK_RECOGNITION_CLAIMS", "0"));
        assert_eq!(
            read(&pairs),
            Rollout {
                history: true,
                registration: true,
                agents: true,
                ..Rollout::default()
            }
        );
        pairs.push(("KIOTALK_HISTORY_READ", "0"));
        assert_eq!(read(&pairs), Rollout::default());
        pairs.push(("KIOTALK_HISTORY_READ", "yes"));
        assert!(Config::from_lookup(lookup(&pairs)).is_err());
    }

    #[test]
    fn coordinator_requires_https_outside_localhost() {
        let mut pairs = REQUIRED.to_vec();
        pairs.push(("KIOTALK_COORDINATOR_URL", "http://service.example"));
        assert!(Config::from_lookup(lookup(&pairs)).is_err());
        pairs.pop();
        pairs.push(("KIOTALK_COORDINATOR_URL", "https://service.example/"));
        assert_eq!(
            Config::from_lookup(lookup(&pairs)).unwrap().public_url.as_deref(),
            Some("https://service.example")
        );
    }

    #[test]
    fn old_link_variables_are_ignored() {
        // Переменные мира ссылок (в том числе секрет организатора) ушли с У2:
        // оставшиеся в окружении не читаются и ошибкой не становятся.
        let mut leftover: Vec<_> = REQUIRED.to_vec();
        leftover.push(("KIOTALK_LINK_SECRET", "unused"));
        leftover.push(("KIOTALK_LINK_TTL_SECS", "soon"));
        leftover.push(("KIOTALK_PUBLIC_URL", "unused"));
        leftover.push(("KIOTALK_ORGANIZER_SECRET", "unused"));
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
