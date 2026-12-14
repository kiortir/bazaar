//! Очередь автора. Изменения подписаны и привязаны к текущей сессии.
use crate::devices::{Failure, Session};
use kiotalk_publication::{
    job::{Item, Reply},
    registration::Signed,
};

pub struct Grant {
    pub binding: kiotalk_publication::transfer::Binding,
    pub side: kiotalk_publication::transfer::Side,
    pub remaining_ms: u64,
}

pub trait JobStore {
    /// # Errors
    /// Нет доступа к выдаче, срок истёк или разрешение уже использовано.
    fn download(
        &self,
        session: &Session<'_>,
        request: &Signed,
    ) -> Result<Vec<kiotalk_publication::transfer::Request>, Failure>;
    /// # Errors
    /// Нет подтверждённого доступа автора или участника к данной записи.
    fn audio_grants(
        &self,
        session: &Session<'_>,
        request: &Signed,
    ) -> Result<Vec<kiotalk_publication::meeting::AudioPermit>, Failure>;
    /// # Errors
    /// Нет доступа к указанной задаче.
    fn status(
        &self,
        session: &Session<'_>,
        device: &str,
        job: &str,
    ) -> Result<kiotalk_publication::job::Status, Failure>;
    /// # Errors
    /// Срок попытки истёк, источник недоступен или устройство потеряло право.
    fn transfer(&self, session: &Session<'_>, request: &Signed) -> Result<Grant, Failure>;
    /// # Errors
    /// Устаревший курсор, нет доступа либо хранилище недоступно.
    fn history(&self, session: &Session<'_>, request: &Signed) -> Result<kiotalk_publication::history::Reply, Failure>;
    /// # Errors
    /// Нет действующей подписи или доступа к хранилищу.
    fn recent(&self, session: &Session<'_>, request: &Signed) -> Result<Vec<kiotalk_publication::Recent>, Failure>;
    /// # Errors
    /// Встреча недоступна или для устройства пока нет конверта.
    fn delivery(&self, session: &Session<'_>, request: &Signed) -> Result<kiotalk_publication::Delivery, Failure>;
    /// # Errors
    /// Устройство не ведёт текущую попытку.
    fn recipients(&self, session: &Session<'_>, request: &Signed) -> Result<kiotalk_publication::Recipients, Failure>;
    /// # Errors
    /// Подмена результата, конфликт попытки, состава, ключа повтора или ошибка записи.
    fn publish(
        &self,
        session: &Session<'_>,
        request: &Signed,
        body: &[u8],
    ) -> Result<kiotalk_publication::Receipt, Failure>;

    /// # Errors
    /// Не удалось получить доступные записи автора.
    fn jobs(&self, session: &Session<'_>, device: &str) -> Result<Vec<Item>, Failure>;
    /// # Errors
    /// Недействительная подпись, нет прав, занято устройство или истёк срок попытки.
    fn job(&self, session: &Session<'_>, request: &Signed) -> Result<Reply, Failure>;
    /// # Errors
    /// Не удалось вернуть просроченные назначения в очередь.
    fn expire_jobs(&self, now_ms: i64) -> Result<(), Failure>;
}
