//! Назначение администратора, согласие владельца и право конкретной попытки.

use kiotalk_publication::{
    registration::Signed,
    worker::{Notice, Offer, Status},
};
use serde::{Deserialize, Serialize};

use crate::devices::{Failure, Session};

#[derive(Debug, Serialize)]
pub struct Candidate {
    pub account_id: String,
    pub username: String,
    pub display_name: String,
    pub device_id: String,
    pub generation: u32,
    pub status: Status,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub device_id: String,
    /// Для назначения предыдущий номер (0 для нового), для отзыва действующий.
    pub generation: u32,
}

pub trait WorkerStore {
    /// # Errors
    /// Не удалось найти команду или прочитать подтверждённые компьютеры.
    fn candidates(&self, server: &str, account: Option<&str>, after: &str) -> Result<Vec<Candidate>, Failure>;
    /// # Errors
    /// Неактуальный номер назначения, неизвестная пара или отказ хранилища.
    fn assign(&self, server: &str, account: &str, request: &Assignment, enable: bool) -> Result<Candidate, Failure>;
    /// # Errors
    /// Сбой чтения назначений своего компьютера.
    fn offers(&self, account: &str, device: &str, after: &str) -> Result<Vec<Offer>, Failure>;
    /// # Errors
    /// Чужая сессия, устройство, группа, устаревший номер либо отозванный доступ.
    fn consent(&self, session: &Session<'_>, request: &Signed) -> Result<Offer, Failure>;
    /// # Errors
    /// Нет членства либо не удалось прочитать список для уведомления в комнате.
    fn notice(&self, server: &str, account: &str, room: Option<&str>) -> Result<Notice, Failure>;
    /// Текущие права внешнего помощника относительно снимка конкретной записи.
    /// # Errors
    /// Не удалось проверить право.
    fn can_help(&self, meeting: &str, device: &str) -> Result<bool, Failure>;
}
