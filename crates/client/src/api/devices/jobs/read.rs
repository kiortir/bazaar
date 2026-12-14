//! Чтение с повторной проверкой доступа. Текст остаётся в текущем окне.
use super::{ApiError, Command, Control, Error, Path, Transcript, connect, decode, keys, valid_segment};
use kiotalk_publication::{Delivery, Recent};
use std::io::Read;

const LIMIT: u64 = 48 * 1024 * 1024;

/// # Errors
/// Нет действующей сессии, ключей или соединения со службой.
pub fn recent(root: &Path, base: &str, token: &str, account: &str, control: &Control) -> Result<Vec<Recent>, Error> {
    let dir = root.join("meeting-keys");
    let session = connect(root, &dir, base, token, account, control)?;
    let items: Vec<Recent> = decode(session.signed(Command::Recent)?.call())?;
    session.client.check()?;
    if items.len() > 20 || items.iter().any(|i| !valid_segment(&i.meeting_id) || i.revision == 0) {
        return Err(Error::Api(ApiError::BadResponse));
    }
    Ok(items)
}

/// # Errors
/// Отозваны ключи, нет доступа или конверта, подменены подпись, версия или текст.
pub fn open(
    root: &Path,
    base: &str,
    token: &str,
    account: &str,
    control: &Control,
    item: &Recent,
) -> Result<Transcript, Error> {
    if !valid_segment(&item.meeting_id) || !item.has_key {
        return Err(Error::Local);
    }
    let dir = root.join("meeting-keys");
    let session = connect(root, &dir, base, token, account, control)?;
    verified(&session, &item.meeting_id, &item.server_id, item.revision, &item.digest)
}

pub(super) fn verified(
    session: &super::Author<'_>,
    meeting: &str,
    server: &str,
    revision: u32,
    digest: &str,
) -> Result<Transcript, Error> {
    let cmd = Command::ReadVersion {
        meeting_id: meeting.into(),
        revision,
    };
    let response = match session.signed(cmd)?.call() {
        Ok(response) if response.status() == 200 => response,
        other => return decode(other),
    };
    let mut data = Vec::new();
    response
        .into_reader()
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| Error::Api(ApiError::Unavailable))?;
    if data.len() as u64 > LIMIT {
        return Err(Error::Api(ApiError::BadResponse));
    }
    session.client.check()?;
    let delivery: Delivery = serde_json::from_slice(&data).map_err(|_| Error::Api(ApiError::BadResponse))?;
    let expected = &delivery.assignment;
    if expected.header.meeting_id != meeting
        || expected.header.server_id != server
        || expected.header.revision != u64::from(revision)
        || delivery.publication.digest != digest
    {
        return Err(Error::Conflict);
    }
    let private =
        keys::open(session.dir, session.client.base, session.client.account, false).map_err(|_| Error::Local)?;
    let receiver = private.for_team(server.to_owned(), session.client.account.to_owned());
    let text = receiver
        .open(expected, &delivery.publication)
        .map_err(|_| Error::Api(ApiError::BadResponse))?;
    session.client.check()?;
    Ok(text)
}
