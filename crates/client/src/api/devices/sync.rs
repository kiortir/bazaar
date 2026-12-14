//! Доставка из журнала профиля. Даже после потери ответа повторяем ту же пару
//! команд со свежими одноразовыми вызовами. Приватные пути остаются у клиента.

use std::path::PathBuf;

use kiotalk_publication::meeting::{ErrorCode, Finish, Receipt, Start, State, Status};

use super::{ApiError, AtomicBool, Client, Command, Error, Path, TIMEOUT, supported};
use crate::meetings::journal::{Journal, Pending};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trigger {
    Recover,
    Started(PathBuf),
    Finished(PathBuf),
    Incomplete(PathBuf),
}

impl Trigger {
    fn matches(&self, entry: &Pending) -> bool {
        match self {
            Self::Recover => entry.verified_duration_ms.is_some(),
            Self::Started(folder) | Self::Finished(folder) | Self::Incomplete(folder) => *folder == entry.folder,
        }
    }
}

pub(super) fn valid_segment(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn start(client: &Client<'_>, dir: &Path, entry: &Pending) -> Result<Receipt, Error> {
    let room_sid = entry.room_sid.clone().ok_or(Error::Local)?;
    if !valid_segment(&entry.server_id) {
        return Err(Error::Local);
    }
    let cmd = Start {
        policy_hash: entry.policy_hash.clone(),
        server_id: entry.server_id.clone(),
        room_id: entry.room_id.clone(),
        room_sid,
        recording_id: entry.recording_id.clone(),
        started_at_ms: entry.started_at_ms,
    };
    let first: Receipt = client.change(dir, Command::Start(cmd))?;
    if first.author_id != client.account || !valid_segment(&first.meeting_id) || first.policy_version != 1 {
        return Err(Error::Api(ApiError::BadResponse));
    }
    Ok(first)
}

fn send(client: &Client<'_>, dir: &Path, entry: &Pending, trigger: &Trigger) -> Result<Receipt, Error> {
    let first = if let Some(id) = &entry.restored_for {
        if !valid_segment(id)
            || entry.verified_duration_ms.is_none()
            || !matches!(trigger, Trigger::Recover | Trigger::Finished(_))
        {
            return Err(Error::Local);
        }
        Receipt {
            author_id: client.account.to_owned(),
            meeting_id: id.clone(),
            policy_version: 1,
            state: State::Incomplete,
        }
    } else {
        start(client, dir, entry)?
    };
    if matches!(trigger, Trigger::Started(_)) {
        return Ok(first);
    }
    let complete = entry.verified_duration_ms.is_some() && !matches!(trigger, Trigger::Incomplete(_));
    let cmd = Finish {
        meeting_id: first.meeting_id.clone(),
        recording_id: entry.recording_id.clone(),
        duration_ms: if complete {
            entry.verified_duration_ms.unwrap_or_default()
        } else {
            0
        },
        status: if complete { Status::Complete } else { Status::Incomplete },
        observed_account_ids: if complete {
            entry.observed_account_ids.clone()
        } else {
            Vec::new()
        },
        error_code: (!complete).then_some(ErrorCode::NotSealed),
    };
    let receipt: Receipt = client.change(
        dir,
        if entry.restored_for.is_some() {
            Command::Restore(cmd)
        } else {
            Command::Finish(cmd)
        },
    )?;
    if receipt.author_id != first.author_id
        || receipt.meeting_id != first.meeting_id
        || receipt.policy_version != first.policy_version
        || !matches!(
            (complete, receipt.state),
            (true, State::Verifying | State::Preparing | State::Queued) | (false, State::Incomplete)
        )
    {
        return Err(Error::Api(ApiError::BadResponse));
    }
    Ok(receipt)
}

/// Выполняется в блокирующем потоке для профиля с подтверждённым устройством.
/// Возвращает последнее состояние либо отсутствие подходящих записей.
///
/// # Errors
/// Не прочитан журнал, запрос отклонён, произошла ошибка канала или профиль закрыт.
pub fn deliver(
    root: &Path,
    base: &str,
    token: &str,
    account: &str,
    canceled: &AtomicBool,
    trigger: &Trigger,
) -> Result<Option<State>, Error> {
    let base = base.trim_end_matches('/');
    if !supported(base) {
        return Ok(None);
    }
    let client = Client {
        agent: ureq::AgentBuilder::new().timeout(TIMEOUT).redirects(0).build(),
        base,
        token,
        account,
        canceled,
    };
    client.check()?;
    let journal = Journal::new(&root.join("meetings"), base, account);
    let dir = root.join("meeting-keys");
    let mut state = None;
    let mut failure = None;
    for entry in journal.read_entries(true).map_err(|_| Error::Local)? {
        if !trigger.matches(&entry) {
            continue;
        }
        client.check()?;
        match send(&client, &dir, &entry, trigger) {
            Ok(receipt) => {
                client.check()?;
                if !matches!(trigger, Trigger::Started(_)) {
                    let bytes = serde_json::to_vec(&receipt).map_err(|_| Error::Local)?;
                    journal.acknowledge(&entry, &bytes).map_err(|_| Error::Local)?;
                }
                state = Some(receipt.state);
            }
            Err(error @ (Error::Api(ApiError::Unauthorized | ApiError::Unavailable) | Error::Canceled)) => {
                return Err(error);
            }
            Err(Error::Conflict) if entry.restored_for.is_none() => {
                client.check()?;
                // Конфликт двух авторов окончателен. Не превращаем локальную
                // копию в новую встречу при следующем запуске клиента.
                journal
                    .acknowledge(&entry, br#"{"state":"local_only"}"#)
                    .map_err(|_| Error::Local)?;
                failure = Some(Error::Conflict);
            }
            Err(error) => failure = Some(error),
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(state)
}
