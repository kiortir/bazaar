//! Белый список параметров. Для продолжения выдачи реплик держим ссылку
//! на проверенную версию, но на каждой странице заново сверяем права.
use super::{Arc, Duration, Error, Grant, Instant, Rights, Snapshot, random};
use kiotalk_core::transcript::{
    Transcript,
    export::{Format, render},
};
use kiotalk_publication::history::Meeting;
use serde_json::{Value, json};
use std::{cmp::Reverse, collections::HashMap};

const PAGE: usize = 200;
const RESULTS: usize = 50;
pub(super) const MAX_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Clone)]
enum Position {
    List(Option<String>, i64, String),
    Text(Arc<Transcript>, usize),
}

pub(super) struct Page {
    key: String,
    expires: Instant,
    position: Position,
}

impl Page {
    pub(super) fn valid(&self, data: &Snapshot) -> bool {
        self.expires > Instant::now()
            && match &self.position {
                Position::List(..) => true,
                Position::Text(text, _) => data
                    .rows
                    .get(&text.revision.meeting_id)
                    .is_some_and(|m| status(m) == "ready"),
            }
    }
}

enum Action {
    List(Option<String>),
    Search(Option<String>, String),
    Read(String, Option<u32>),
    Export(String, Format),
}

pub(super) struct Query {
    action: Action,
    position: Option<Position>,
}

pub(super) struct Output {
    pub bytes: Vec<u8>,
    pub page: Option<Page>,
}

fn response(mut value: Value, next: Option<Position>) -> Result<Output, Error> {
    let page = next.map(|position| Page {
        position,
        key: random(),
        expires: Instant::now() + Duration::from_secs(600),
    });
    if let Some(p) = &page {
        value["next_cursor"] = json!(p.key);
    }
    let bytes = serde_json::to_vec(&value).map_err(|_| Error::TooLarge)?;
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    Ok(Output { bytes, page })
}

fn params(raw: &str) -> Result<HashMap<String, String>, Error> {
    let mut out = HashMap::new();
    if !raw.is_empty() {
        for (name, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            if value.is_empty()
                || value.chars().any(char::is_control)
                || out.insert(name.into_owned(), value.into_owned()).is_some()
            {
                return Err(Error::BadRequest);
            }
        }
    }
    Ok(out)
}

impl Query {
    pub fn parse(uri: &axum::http::Uri, grant: &Grant) -> Result<Self, Error> {
        let mut args = params(uri.query().unwrap_or_default())?;
        let Rights {
            list,
            read,
            search,
            export,
        } = grant.info.scope.rights;
        let mut server = || -> Result<Option<String>, Error> {
            let id = args.remove("server_id");
            if id.as_ref().is_some_and(|s| !grant.info.scope.servers.contains(s)) {
                return Err(Error::Forbidden);
            }
            Ok(id)
        };
        let parts = uri.path().split('/').collect::<Vec<_>>();
        let action = match parts.as_slice() {
            ["", "v1", "meetings"] if list => Action::List(server()?),
            ["", "v1", "search"] if search => {
                let team = server()?;
                let q = args
                    .remove("q")
                    .filter(|s| !s.trim().is_empty() && s.len() <= 512)
                    .ok_or(Error::BadRequest)?;
                Action::Search(team, q.trim().to_lowercase())
            }
            ["", "v1", "meetings", id, "transcript"] if read && valid_id(id) => {
                let version = args
                    .remove("revision")
                    .map(|s| s.parse::<u32>().map_err(|_| Error::BadRequest))
                    .transpose()?;
                if version == Some(0) {
                    return Err(Error::BadRequest);
                }
                Action::Read((*id).into(), version)
            }
            ["", "v1", "meetings", id, "export"] if export && read && valid_id(id) => {
                let fmt = args.remove("format").unwrap_or_else(|| "txt".into());
                let format = Format::ALL
                    .into_iter()
                    .find(|f| f.extension() == fmt)
                    .ok_or(Error::BadRequest)?;
                Action::Export((*id).into(), format)
            }
            ["", "v1", "meetings" | "search"] | ["", "v1", "meetings", _, "transcript" | "export"] => {
                return Err(Error::Forbidden);
            }
            _ => return Err(Error::NotFound),
        };
        let position = if matches!(action, Action::Read(..) | Action::List(_)) {
            args.remove("cursor")
                .map(|key| {
                    grant
                        .pages
                        .iter()
                        .find(|p| p.key == key && p.expires > Instant::now())
                        .map(|p| p.position.clone())
                        .ok_or(Error::Expired)
                })
                .transpose()?
        } else {
            None
        };
        if !args.is_empty() {
            return Err(Error::BadRequest);
        }
        Ok(Self { action, position })
    }

    pub fn open(&self) -> Option<&str> {
        match &self.action {
            Action::Read(id, _) if self.position.is_none() => Some(id),
            Action::Export(id, _) => Some(id),
            _ => None,
        }
    }

    pub fn run(self, data: &Snapshot) -> Result<Output, Error> {
        match self.action {
            Action::List(team) => list(data, team, self.position),
            Action::Search(team, q) => search(data, team.as_deref(), &q),
            Action::Read(id, expected) => text(data, &id, self.position, expected, None),
            Action::Export(id, format) => text(data, &id, None, None, Some(format)),
        }
    }
}

fn rows<'a>(data: &'a Snapshot, team: Option<&str>) -> Vec<&'a Meeting> {
    let mut rows = data
        .rows
        .values()
        .filter(|m| team.is_none_or(|s| s == m.server_id))
        .collect::<Vec<_>>();
    rows.sort_by_key(|m| (Reverse(m.started_at_ms), &m.meeting_id));
    rows
}

fn status(m: &Meeting) -> &'static str {
    match &m.version {
        None => "pending",
        Some(v) if !v.has_key => "key_pending",
        Some(_) => "ready",
    }
}

fn list(data: &Snapshot, team: Option<String>, position: Option<Position>) -> Result<Output, Error> {
    let mut meetings = rows(data, team.as_deref());
    if let Some(pos) = position {
        let Position::List(filter, at, id) = pos else {
            return Err(Error::BadRequest);
        };
        if team != filter {
            return Err(Error::BadRequest);
        }
        meetings.retain(|m| (Reverse(m.started_at_ms), &m.meeting_id) > (Reverse(at), &id));
    }
    let next = (meetings.len() > RESULTS).then(|| {
        let last = meetings[RESULTS - 1];
        Position::List(team, last.started_at_ms, last.meeting_id.clone())
    });
    let items = meetings
        .into_iter()
        .take(RESULTS)
        .map(|m| {
            json!({
                "server_id":m.server_id,"meeting_id":m.meeting_id,"server":m.server,"room":m.room,
                "started_at_ms":m.started_at_ms,"duration_ms":m.duration_ms,"state":m.state,
                "status":status(m),"revision":m.version.as_ref().map(|v|v.revision),
                "author":m.author,"participants":m.participants,"performer":m.performer
            })
        })
        .collect::<Vec<_>>();
    response(json!({"api_version":1,"items":items,"next_cursor":null}), next)
}

fn search(data: &Snapshot, team: Option<&str>, query: &str) -> Result<Output, Error> {
    let mut items = Vec::new();
    for m in rows(data, team) {
        if !data.contains(&m.meeting_id, query) {
            continue;
        }
        let Some(t) = data.text(&m.meeting_id) else { continue };
        for s in &t.segments {
            let lower = s.text.to_lowercase();
            let Some(index) = lower.find(query) else { continue };
            if items.len() == RESULTS {
                return response(json!({"api_version":1,"items":items,"truncated":true}), None);
            }
            let from = lower[..index].chars().count().saturating_sub(80);
            items.push(json!({"meeting_id":m.meeting_id,"server_id":m.server_id,"revision":t.revision.revision,
                "start_ms":s.start_ms,"end_ms":s.end_ms,"fragment":s.text.chars().skip(from).take(256).collect::<String>()}));
        }
    }
    response(json!({"api_version":1,"items":items,"truncated":false}), None)
}

fn text(
    data: &Snapshot,
    id: &str,
    position: Option<Position>,
    expected: Option<u32>,
    export: Option<Format>,
) -> Result<Output, Error> {
    let m = data.rows.get(id).ok_or(Error::NotFound)?;
    if status(m) != "ready" {
        return response(
            json!({"api_version":1,"meeting_id":id,"server_id":m.server_id,"status":status(m)}),
            None,
        );
    }
    let (t, offset) = match position {
        Some(Position::Text(t, offset))
            if t.revision.meeting_id == id
                && t.revision.server_id == m.server_id
                && t.revision.author_id == m.author.account_id =>
        {
            (t, offset)
        }
        Some(_) => return Err(Error::BadRequest),
        None => (data.shared_text(id).ok_or(Error::Unverified)?, 0),
    };
    let revision = t.revision.revision;
    if expected.is_some_and(|v| u64::from(v) != revision) {
        return Err(Error::Revision);
    }
    if let Some(format) = export {
        let content = render(&t, format).map_err(|_| Error::Unverified)?;
        if content.len() > MAX_BYTES {
            return Err(Error::TooLarge);
        }
        return response(
            json!({"api_version":1,"meeting_id":id,"server_id":m.server_id,"revision":revision,
            "status":t.status,"format":format.extension(),"content":content}),
            None,
        );
    }
    let mut end = (offset + PAGE).min(t.segments.len());
    loop {
        let next = (end < t.segments.len()).then(|| Position::Text(Arc::clone(&t), end));
        let page = response(
            json!({"api_version":1,"meeting_id":id,"server_id":m.server_id,"revision":revision,
            "status":t.status,"segments":&t.segments[offset..end],"next_cursor":null}),
            next,
        );
        if matches!(page, Err(Error::TooLarge)) && end > offset + 1 {
            end = offset + (end - offset) / 2;
        } else {
            return page;
        }
    }
}
