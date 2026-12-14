//! Контракты очереди. Ни причины возврата, ни прогресс не содержат свободного текста.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Manual,
    Auto,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Busy,
    WaitingSource,
    WaitingDirect,
    Changed,
}

/// Отдельные согласия для текущей команды. Установка модуля их не меняет.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Scope {
    pub own: bool,
    pub participant: bool,
    pub helper: bool,
}

impl Scope {
    #[must_use]
    pub fn allows(self, role: Role) -> bool {
        match role {
            Role::Author => self.own,
            Role::Participant => self.participant,
            Role::Helper => self.helper,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Author,
    Participant,
    Helper,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Transferring,
    Recognizing,
    Publishing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Returned,
    NoDirect,
    Network,
    Model,
    Memory,
    InvalidInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    pub server_id: String,
    pub device_id: String,
    pub mode: Mode,
    pub available: bool,
    pub input_version: u32,
    pub self_test_passed: bool,
    pub source_recording_ids: Vec<String>,
    /// Поддержка прямой передачи подтверждается текущим клиентом явно.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secondary_sources: bool,
    pub device_id: String,
    pub job_id: String,
    pub mode: Mode,
    pub expected_revision: u32,
    pub expected_fence: i64,
    pub input_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Heartbeat {
    pub job_id: String,
    pub revision: u32,
    pub input_hash: String,
    pub fence: i64,
    pub stage: Stage,
    pub done: u32,
    pub total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub job_id: String,
    pub revision: u32,
    pub input_hash: String,
    pub fence: i64,
    pub reason: Reason,
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Details>,
    pub job_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub meeting_id: String,
    pub server_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub recording_id: String,
    pub revision: u32,
    pub input_hash: String,
    pub fence: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Details {
    pub role: Role,
    pub started_at_ms: i64,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    /// Если звук передаёт участник, автор встречи определяется отдельно.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    pub job_id: String,
    pub meeting_id: String,
    pub server_id: String,
    pub recording_id: String,
    pub revision: u32,
    pub input_hash: String,
    pub fence: i64,
    pub bytes: i64,
    pub device_id: String,
    pub state: String,
    pub lease_until_ms: i64,
    pub source_device_ids: Vec<String>,
    /// Данные для подписей реплик приходят только назначенному исполнителю.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub speakers: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Reply {
    Presence {
        available_until_ms: i64,
        offer: Option<Item>,
        offer_until_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        transfers: Vec<crate::transfer::Request>,
    },
    Assignment(Assignment),
    Progress {
        fence: i64,
        lease_until_ms: i64,
    },
    Released {
        fence: i64,
        retry_at_ms: Option<i64>,
    },
}
