//! Хранилище серверов. Обработчики знают только типаж `Store`: замена SQLite на Postgres
//! не тронет их.

use sha2::{Digest, Sha256};

/// Идентификатор и имя единственной комнаты нового сервера.
pub const DEFAULT_ROOM_ID: &str = "default";
pub const DEFAULT_ROOM_NAME: &str = "Default";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRoom {
    pub id: String,
    pub name: String,
}

/// Сервер с комнатами, как его хранит сервис.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredServer {
    pub id: String,
    pub name: String,
    /// Ключ шифрования разговоров сервера — 32 байта.
    pub key: [u8; 32],
    pub rooms: Vec<StoredRoom>,
}

/// Ошибка хранилища: сообщение уже готово для журнала и пользователя.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StoreError(pub String);

pub trait Store: Send + Sync {
    /// Сервер с комнатами по SHA-256 секрета ссылки. `None` — секрета в базе нет.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или ответила ошибкой:
    /// сбой соединения, запрос не выполнен.
    fn server_by_link(&self, link_hash: &[u8; 32]) -> Result<Option<StoredServer>, StoreError>;
    /// Создаёт сервер с комнатами одной операцией: в базе либо есть и сервер, и комнаты, либо ничего.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если вставка не удалась и операция откатилась
    /// целиком: дубликат идентификатора сервера или хеша ссылки, недоступность базы.
    fn create_server(&self, server: &StoredServer, link_hash: &[u8; 32], created_at: u64) -> Result<(), StoreError>;
}

/// В базе лежит не секрет ссылки, а его хеш: вернуть потерянную ссылку сервис не может,
/// её берут у любого участника через «Пригласить по ссылке».
#[must_use]
pub fn link_hash(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

#[must_use]
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |passed| passed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_hash_is_sha256_of_the_secret_text() {
        // Эталон SHA-256("abc"): NIST FIPS 180-2, приложение B.1.
        assert_eq!(
            link_hash("abc").map(|byte| format!("{byte:02x}")).concat(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_ne!(link_hash("abd"), link_hash("abc"));
    }
}
