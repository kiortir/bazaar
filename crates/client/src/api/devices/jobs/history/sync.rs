//! Снимок с верхней отметкой первой страницы, затем журнал до конца.
//! До ответа последней страницы частичный снимок не подменяет старый список.
use super::{ApiError, Author, Command, Error, Meeting, Snapshot, decode, valid_segment};
use kiotalk_publication::history::{Changes, Page};
use serde::de::DeserializeOwned;
use std::collections::HashMap;

const LIMIT: u32 = 50;
const MAX_PAGES: usize = 4096;

pub(super) enum Failure {
    Expired,
    Other(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
}

fn bad() -> Failure {
    Failure::Other(Error::Api(ApiError::BadResponse))
}

pub(super) trait Source {
    fn page(&self, cursor: Option<String>) -> Result<Page, Failure>;
    fn changes(&self, cursor: String) -> Result<Changes, Failure>;
}

impl Author<'_> {
    fn fetch<T: DeserializeOwned>(&self, command: Command) -> Result<T, Failure> {
        let response = self.signed(command)?.call();
        self.client.check()?;
        if matches!(response, Err(ureq::Error::Status(410, _))) {
            return Err(Failure::Expired);
        }
        Ok(decode(response)?)
    }
}

impl Source for Author<'_> {
    fn page(&self, cursor: Option<String>) -> Result<Page, Failure> {
        self.fetch(Command::History { cursor, limit: LIMIT })
    }
    fn changes(&self, cursor: String) -> Result<Changes, Failure> {
        self.fetch(Command::Changes { cursor })
    }
}

fn valid_cursor(s: &str) -> bool {
    !s.is_empty() && s.len() <= 1024 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn valid(item: &Meeting) -> bool {
    valid_segment(&item.meeting_id)
        && valid_segment(&item.server_id)
        && item
            .version
            .as_ref()
            .is_none_or(|v| v.revision != 0 && v.digest.len() == 64 && v.digest.bytes().all(|x| x.is_ascii_hexdigit()))
}

fn full(source: &impl Source) -> Result<(HashMap<String, Meeting>, String), Failure> {
    let mut after = None;
    let mut watermark = None;
    let mut last = None;
    let mut rows = HashMap::new();
    for _ in 0..MAX_PAGES {
        let page = source.page(after.take())?;
        if page.items.len() > LIMIT as usize
            || (page.items.is_empty() && page.next_cursor.is_some())
            || !valid_cursor(&page.changes_cursor)
            || watermark.as_ref().is_some_and(|w| w != &page.changes_cursor)
        {
            return Err(bad());
        }
        for item in page.items {
            let pos = (std::cmp::Reverse(item.started_at_ms), item.meeting_id.clone());
            if !valid(&item)
                || last.as_ref().is_some_and(|p| p >= &pos)
                || rows.insert(item.meeting_id.clone(), item).is_some()
            {
                return Err(bad());
            }
            last = Some(pos);
        }
        let Some(next) = page.next_cursor else {
            return Ok((rows, page.changes_cursor));
        };
        if !valid_cursor(&next) {
            return Err(bad());
        }
        after = Some(next);
        watermark = Some(page.changes_cursor);
    }
    Err(bad())
}

fn catch_up(source: &impl Source, snapshot: &mut Snapshot) -> Result<(), Failure> {
    let mut seq = 0;
    for _ in 0..MAX_PAGES {
        let changes = source.changes(snapshot.cursor.clone())?;
        if changes.items.len() > 100
            || !valid_cursor(&changes.next_cursor)
            || (changes.more && (changes.items.is_empty() || snapshot.cursor == changes.next_cursor))
        {
            return Err(bad());
        }
        for c in changes.items {
            if c.sequence <= seq || !valid_segment(&c.meeting_id) {
                return Err(bad());
            }
            seq = c.sequence;
            if let Some(item) = c.item {
                if item.meeting_id != c.meeting_id || !valid(&item) {
                    return Err(bad());
                }
                snapshot.rows.insert(c.meeting_id, item);
            } else {
                snapshot.rows.remove(&c.meeting_id);
            }
        }
        snapshot.cursor = changes.next_cursor;
        snapshot.prune();
        if !changes.more {
            return Ok(());
        }
    }
    Err(bad())
}

pub(super) fn reconcile(source: &impl Source, snapshot: &mut Snapshot, force: bool) -> Result<(), Error> {
    let refresh = |snapshot: &mut Snapshot| -> Result<(), Failure> {
        (snapshot.rows, snapshot.cursor) = full(source)?;
        snapshot.prune();
        catch_up(source, snapshot)
    };
    let attempt = if force || snapshot.cursor.is_empty() {
        refresh(snapshot)
    } else {
        catch_up(source, snapshot)
    };
    match attempt {
        Ok(()) => Ok(()),
        Err(Failure::Other(e)) => Err(e),
        Err(Failure::Expired) => {
            snapshot.cursor.clear();
            refresh(snapshot).map_err(|e| match e {
                Failure::Expired => Error::Api(ApiError::BadResponse),
                Failure::Other(e) => e,
            })
        }
    }
}
