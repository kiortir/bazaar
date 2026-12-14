//! Привязка устройства к сессии. Одноразовый вызов и изменение ключей
//! хранилище проверяет под одной блокировкой записи.

use kiotalk_publication::meeting::Receipt;
use kiotalk_publication::registration::{Challenge, Registered, Signed};

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Rejected,
    NotFound,
    Conflict,
    RecipientsChanged,
    KeyPending,
    StaleFence,
    CursorExpired,
    Recording(String),
    Limit,
    Storage,
}

impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

pub struct Session<'a> {
    pub account: &'a str,
    pub service: &'a str,
    pub token_hash: [u8; 32],
    pub now_ms: fn() -> u64,
}

pub trait DeviceStore {
    /// Можно ли запрашивать новый снимок до атомарной записи начала встречи.
    /// # Errors
    /// Хранилище не ответило при предварительной проверке.
    fn needs_snapshot(&self, session: &Session<'_>, request: &Signed) -> Result<bool, Failure>;

    /// Выполняет команду автора после проверки активной подписи и сессии.
    /// # Errors
    /// Чужое устройство, встреча или сервер, конфликт либо сбой хранилища.
    fn meeting(&self, session: &Session<'_>, request: &Signed) -> Result<Receipt, Failure>;

    /// # Errors
    /// Сессия недействительна, достигнут лимит вызовов либо хранилище недоступно.
    fn issue_challenge(&self, session: &Session<'_>) -> Result<Challenge, Failure>;

    /// # Errors
    /// Незнакомый или использованный вызов, неверная подпись, права либо версия.
    fn change_device(&self, session: &Session<'_>, request: &Signed) -> Result<Registered, Failure>;

    /// # Errors
    /// Не удалось загрузить собственные устройства.
    fn devices(&self, account: &str) -> Result<Vec<Registered>, Failure>;
}
