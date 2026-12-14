//! Общие команды регистрации. В запросы не попадают пути, имена файлов и речь.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_hash: Option<String>,
    pub server_id: String,
    pub room_id: String,
    pub room_sid: String,
    pub recording_id: String,
    pub started_at_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Complete,
    Incomplete,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finish {
    pub meeting_id: String,
    pub recording_id: String,
    pub duration_ms: u64,
    pub status: Status,
    pub observed_account_ids: Vec<String>,
    pub error_code: Option<ErrorCode>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotSealed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Recording,
    Verifying,
    Incomplete,
    Preparing,
    Queued,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub meeting_id: String,
    pub author_id: String,
    pub policy_version: u64,
    pub state: State,
}

/// Разрешение на подготовку только для автора завершённой записи.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputPermit {
    pub meeting_id: String,
    pub recording_id: String,
    pub device_id: String,
    pub duration_ms: u64,
    pub roster_version: u32,
    pub accounts: Vec<String>,
}

/// В службу передаются только размер, число дорожек и отпечаток описания.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub meeting_id: String,
    pub recording_id: String,
    pub input_hash: String,
    pub bytes: u64,
    pub tracks: u32,
    pub format_version: u32,
    pub roster_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub meeting_id: String,
    pub device_id: String,
    pub input_hash: String,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queued {
    pub job_id: String,
    pub meeting_id: String,
    pub recording_id: String,
    pub input_hash: String,
    pub revision: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum RetryMode {
    Rerun,
    Resume { fence: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retry {
    pub meeting_id: String,
    pub expected_revision: u32,
    pub action: RetryMode,
    pub command_id: String,
}

/// Отдельный отпечаток исходных WAV. Здесь нет путей или имён файлов.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Original {
    pub recording_id: String,
    pub wav_sha256: String,
    pub bytes: u64,
}

/// Отсутствие оригинала означает отзыв. Метод и путь входят в подпись.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioGrant {
    pub meeting_id: String,
    pub account_id: String,
    pub original: Option<Original>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioPermit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_permission: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub saved: bool,
    pub grant_id: String,
    pub meeting_id: String,
    pub account_id: String,
    pub source_device_id: String,
    pub original: Original,
}
