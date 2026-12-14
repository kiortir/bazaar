//! У службы остаются только параметры комплекта и срок доступности источника.
use crate::devices::{Failure, Session};
use kiotalk_publication::{
    meeting::{InputPermit, Queued},
    registration::Signed,
};

pub trait InputStore {
    /// До подтверждения состава возвращает None, чужая встреча не видна.
    /// # Errors
    /// Нет доступа к записи либо хранилищу.
    fn input_permit(&self, account: &str, meeting: &str) -> Result<Option<InputPermit>, Failure>;

    /// Регистрация входа или изменение доступности источника.
    /// # Errors
    /// Не совпали подпись, состав встречи, устройство или вход.
    fn input(&self, session: &Session<'_>, request: &Signed) -> Result<Queued, Failure>;
}
