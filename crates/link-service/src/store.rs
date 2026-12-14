//! Хранилище серверов. Обработчики знают только типаж `Store`: замена `SQLite` на Postgres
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

/// Учётная запись сервиса. Хеш пароля — внутренняя деталь: наружу не выходит.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredAccount {
    /// `UUIDv7`: упорядочен по времени заводки (RFC 9562).
    pub id: String,
    /// Логин в нормализованном виде: в нижнем регистре.
    pub username: String,
    pub display_name: String,
    /// Хеш пароля в формате PHC: параметры хранятся вместе с хешем.
    pub password_hash: String,
    pub is_admin: bool,
}

/// Сессия клиента. В базе — только хеш токена: утечка базы не даёт готовых
/// пропусков (зонтик, раздел 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSession {
    pub token_hash: [u8; 32],
    pub account_id: String,
    pub created_at: u64,
    pub last_used: u64,
}

/// Участник сервера: данные учётки для показа состава. `account_id` — постоянный
/// идентификатор учётки: он же identity в `LiveKit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredMember {
    pub account_id: String,
    pub username: String,
    pub display_name: String,
    pub is_admin: bool,
}

/// Логин: 1–254 символа, без пробелов; латиница, цифры, `._-+@`, не более
/// одного `@`. Может быть адресом почты — сервис её не проверяет и письма
/// не шлёт (спека У1, раздел 6). Регистр не различается: возвращается
/// приведённый к нижнему регистру логин.
#[must_use]
pub fn normalize_username(raw: &str) -> Option<String> {
    let username = raw.trim().to_lowercase();
    let valid = !username.is_empty()
        && username.len() <= 254
        && !username.contains(char::is_whitespace)
        && username.matches('@').count() <= 1
        && username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '@'));
    valid.then_some(username)
}

/// Отображаемое имя: 1–64 символа после отбрасывания пробелов по краям.
#[must_use]
pub fn display_name_is_valid(raw: &str) -> bool {
    let name = raw.trim();
    !name.is_empty() && name.chars().count() <= 64
}

/// Пароль: 8–128 символов. Длинный пароль важнее «спецсимволов» (зонтик, раздел 5).
#[must_use]
pub fn password_is_valid(password: &str) -> bool {
    (8..=128).contains(&password.chars().count())
}

/// Ошибка хранилища: «уже в составе» — ожидаемый отказ операции, остальное —
/// сбой базы; сообщение уже готово для журнала и пользователя (спека У3, раздел 4).
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Повторное добавление участника: пара «сервер ↔ учётка» уникальна.
    #[error("участник уже в составе")]
    AlreadyMember,
    /// Сбой базы: сообщение готово для журнала и пользователя.
    #[error("{0}")]
    Storage(String),
}

pub trait Store:
    Send
    + Sync
    + crate::devices::DeviceStore
    + crate::presence::PresenceStore
    + crate::workers::WorkerStore
    + crate::inputs::InputStore
    + crate::jobs::JobStore
{
    /// Сервер с комнатами по идентификатору. `None` — сервера нет.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или ответила ошибкой.
    fn server_by_id(&self, id: &str) -> Result<Option<StoredServer>, StoreError>;
    /// Создаёт сервер одной операцией: в базе либо появляются и сервер, и комнаты,
    /// и строка состава создателя, либо ничего.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если вставка не удалась и операция откатилась
    /// целиком: дубликат идентификатора сервера, недоступность базы.
    fn create_server(&self, server: &StoredServer, creator_account_id: &str, created_at: u64)
    -> Result<(), StoreError>;
    /// Серверы, где состоит учётка, в порядке их идентификаторов.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или ответила ошибкой.
    fn my_servers(&self, account_id: &str) -> Result<Vec<StoredServer>, StoreError>;
    /// Все учётные записи в порядке логинов: список для администратора.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или ответила ошибкой.
    fn accounts(&self) -> Result<Vec<StoredAccount>, StoreError>;
    /// Все серверы в порядке их идентификаторов: список для администратора.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или ответила ошибкой.
    fn servers(&self) -> Result<Vec<StoredServer>, StoreError>;
    /// Состав сервера: данные учёток участников.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или ответила ошибкой.
    fn members_of(&self, server_id: &str) -> Result<Vec<StoredMember>, StoreError>;
    /// Добавляет участника в состав. Пара «сервер ↔ учётка» уникальна: повтор — ошибка.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если участник уже в составе или база недоступна.
    fn add_member(&self, server_id: &str, account_id: &str, created_at: u64) -> Result<(), StoreError>;
    /// Убирает участника из состава. `false` — участия не было.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна.
    fn remove_member(&self, server_id: &str, account_id: &str) -> Result<bool, StoreError>;
    /// Состоит ли учётка в составе сервера.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или ответила ошибкой.
    fn is_member(&self, server_id: &str, account_id: &str) -> Result<bool, StoreError>;
    /// Создаёт учётную запись. Логин уникален: повтор — ошибка хранилища.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или логин уже занят.
    fn create_account(&self, account: &StoredAccount, created_at: u64) -> Result<(), StoreError>;
    /// Учётная запись по нормализованному логину. `None` — логина нет.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или ответила ошибкой.
    fn account_by_username(&self, username: &str) -> Result<Option<StoredAccount>, StoreError>;
    /// Новый пароль учётки. Сессии не трогает: отзыв — отдельная операция.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если учётки с таким идентификатором нет или база
    /// недоступна.
    fn set_password(&self, account_id: &str, password_hash: &str) -> Result<(), StoreError>;
    /// Новое отображаемое имя учётки. Сессии и составы не трогает: имя — данные
    /// учётки, а не право на связь (спека У6, Р6).
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если учётки с таким идентификатором нет или база
    /// недоступна.
    fn update_display_name(&self, account_id: &str, display_name: &str) -> Result<(), StoreError>;
    /// Создаёт сессию. Учётка должна существовать: внешний ключ.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если учётки нет или база недоступна.
    fn create_session(&self, session: &StoredSession) -> Result<(), StoreError>;
    /// Учётка сессии и время последнего использования. `None` — токена нет.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна или ответила ошибкой.
    fn session_by_token(&self, token_hash: &[u8; 32]) -> Result<Option<(StoredAccount, u64)>, StoreError>;
    /// Отмечает использование сессии. Пишет ли и когда — решает вызывающий:
    /// отметка ленивая, не чаще раза в час (спека У1, раздел 5).
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна.
    fn touch_session(&self, token_hash: &[u8; 32], last_used: u64) -> Result<(), StoreError>;
    /// Отзывает одну сессию: «выйти из учётной записи». Отсутствующий токен — не ошибка.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна.
    fn revoke_session(&self, token_hash: &[u8; 32]) -> Result<(), StoreError>;
    /// Отзывает все сессии учётки: смена пароля и сброс пароля администратором.
    ///
    /// # Errors
    ///
    /// Возвращает `StoreError`, если база недоступна.
    fn revoke_account_sessions(&self, account_id: &str) -> Result<(), StoreError>;
}

/// SHA-256 токена сессии: сам токен есть только у клиента.
#[must_use]
pub fn session_token_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

#[must_use]
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |passed| passed.as_secs())
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_token_hash_is_sha256_of_the_token_text() {
        assert_eq!(
            session_token_hash("abc").map(|byte| format!("{byte:02x}")).concat(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_ne!(session_token_hash("abd"), session_token_hash("abc"));
    }

    #[test]
    fn username_normalizes_to_lowercase_and_stays() {
        assert_eq!(
            normalize_username("  Dima@Example.com "),
            Some("dima@example.com".to_string())
        );
        assert_eq!(
            normalize_username("Anna.Kuznetsova"),
            Some("anna.kuznetsova".to_string())
        );
    }

    #[test]
    fn bad_usernames_are_refused() {
        assert_eq!(normalize_username(""), None, "пустой");
        assert_eq!(normalize_username("а bc"), None, "пробел внутри");
        assert_eq!(normalize_username("a@b@c"), None, "два @");
        assert_eq!(normalize_username("дима"), None, "кириллица не в наборе");
        let long = "a".repeat(255);
        assert_eq!(normalize_username(&long), None, "255 символов — много");
        assert!(normalize_username(&"a".repeat(254)).is_some(), "254 — предел");
    }

    #[test]
    fn display_name_and_password_bounds() {
        assert!(display_name_is_valid(" Анна "));
        assert!(!display_name_is_valid("   "), "только пробелы");
        assert!(display_name_is_valid(&"я".repeat(64)));
        assert!(!display_name_is_valid(&"я".repeat(65)));
        assert!(password_is_valid("12345678"));
        assert!(!password_is_valid("1234567"), "короче 8");
        assert!(password_is_valid(&"x".repeat(128)));
        assert!(!password_is_valid(&"x".repeat(129)));
    }
}
