//! Сервис приёмки: настоящий [`kiotalk_link_service::serve`] на заданном порту
//! и заданной временной базе, с ключами режима `--dev` контейнера.

use std::path::PathBuf;

use kiotalk_link_service::serve::Running;

/// Ключи режима `--dev` livekit-server: сервис подписывает токены ими.
const LIVEKIT_KEY: &str = "devkey";
const LIVEKIT_SECRET: &str = "secret";

/// Адреса и база стека под конфиг сервиса.
pub struct Parts {
    /// Свободный порт под сам сервис.
    pub listen_port: u16,
    /// Порт сигналинга контейнера на хосте.
    pub livekit_port: u16,
    /// Временная база: администратор и учётки заводки заводятся CLI у неё же
    /// до старта сервиса (спека У7, Р6 — «та же цепочка, что у человека»).
    pub db: PathBuf,
}

/// Поднимает сервис на базе `parts.db`; после `Ok` сервис принимает запросы.
///
/// # Errors
///
/// Возвращает текст ошибки от `Config::from_lookup` или `serve::start`.
pub async fn start(parts: Parts) -> Result<Running, String> {
    let cfg = kiotalk_link_service::config::Config::from_lookup(|name| match name {
        "KIOTALK_LISTEN" => Some(format!("127.0.0.1:{}", parts.listen_port)),
        "KIOTALK_LIVEKIT_URL" => Some(format!("ws://127.0.0.1:{}", parts.livekit_port)),
        "KIOTALK_LIVEKIT_API" => Some(format!("http://127.0.0.1:{}", parts.livekit_port)),
        "KIOTALK_LIVEKIT_KEY" => Some(LIVEKIT_KEY.to_string()),
        "KIOTALK_LIVEKIT_SECRET" => Some(LIVEKIT_SECRET.to_string()),
        "KIOTALK_DB" => Some(parts.db.display().to_string()),
        _ => None,
    })?;
    kiotalk_link_service::serve::start(cfg).await
}
