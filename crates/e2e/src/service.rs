//! Сервис ссылок приёмки: настоящий [`kiotalk_link_service::serve`] на случайном
//! порту и временной базе, с ключами режима `--dev` контейнера.

use kiotalk_link_service::serve::Running;

/// Секрет организатора в приёмке: любой непустой, сервис проверяет его по конфигу.
pub const ORGANIZER_SECRET: &str = "e2e-organizer";

/// Ключи режима `--dev` livekit-server: сервис подписывает токены ими.
const LIVEKIT_KEY: &str = "devkey";
const LIVEKIT_SECRET: &str = "secret";

/// Адреса стека под конфиг сервиса.
pub struct Parts {
    /// Свободный порт под сам сервис.
    pub listen_port: u16,
    /// Порт сигналинга контейнера на хосте.
    pub livekit_port: u16,
}

/// Поднимает сервис с временным именем базы (`std::env::temp_dir`, §5); после `Ok`
/// сервис принимает запросы.
///
/// # Errors
///
/// Возвращает текст ошибки от `Config::from_lookup` или `serve::start`.
pub async fn start(parts: Parts) -> Result<Running, String> {
    let db = std::env::temp_dir().join(format!(
        "kiotalk-e2e-{}.db",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |passed| passed.as_nanos())
    ));
    let cfg = kiotalk_link_service::config::Config::from_lookup(|name| match name {
        "KIOTALK_LISTEN" => Some(format!("127.0.0.1:{}", parts.listen_port)),
        "KIOTALK_PUBLIC_URL" => Some(format!("http://127.0.0.1:{}", parts.listen_port)),
        "KIOTALK_LIVEKIT_URL" => Some(format!("ws://127.0.0.1:{}", parts.livekit_port)),
        "KIOTALK_LIVEKIT_API" => Some(format!("http://127.0.0.1:{}", parts.livekit_port)),
        "KIOTALK_LIVEKIT_KEY" => Some(LIVEKIT_KEY.to_string()),
        "KIOTALK_LIVEKIT_SECRET" => Some(LIVEKIT_SECRET.to_string()),
        "KIOTALK_ORGANIZER_SECRET" => Some(ORGANIZER_SECRET.to_string()),
        "KIOTALK_DB" => Some(db.display().to_string()),
        _ => None,
    })?;
    kiotalk_link_service::serve::start(cfg).await
}
