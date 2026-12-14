//! Список и журнал изменений не содержат реплик или локальных путей.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Person {
    pub account_id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub revision: u32,
    pub digest: String,
    pub published_at_ms: i64,
    pub has_key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Meeting {
    /// Только автору на устройстве исходной записи, включая сбой до отправки итога.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_recording_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_fence: Option<i64>,
    pub meeting_id: String,
    pub server_id: String,
    pub server: String,
    pub room: String,
    pub started_at_ms: i64,
    pub duration_ms: Option<i64>,
    pub state: String,
    pub participants: Vec<Person>,
    pub author: Person,
    pub performer: Option<Person>,
    pub version: Option<Version>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub items: Vec<Meeting>,
    pub next_cursor: Option<String>,
    pub changes_cursor: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub sequence: i64,
    pub meeting_id: String,
    pub version: i64,
    /// При отзыве права остаётся только идентификатор.
    pub item: Option<Meeting>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    pub items: Vec<Change>,
    pub next_cursor: String,
    pub more: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum Reply {
    Page(Page),
    Changes(Changes),
    Detail(Box<Meeting>),
}
