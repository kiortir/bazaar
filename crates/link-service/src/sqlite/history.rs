//! Чтение с проверкой членства на каждой странице. До первой выборки фиксируем
//! верхнюю отметку журнала. При параллельной записи догоняем её через changes.
mod cursor;
#[cfg(test)]
mod tests;

use crate::devices::{Failure, Session};
use cursor::{Clock, Position};
use kiotalk_publication::{
    history::{Change, Changes, Meeting, Page, Person, Reply, Version},
    registration::{Command, Signed},
};
use rusqlite::{Connection, OptionalExtension, params};

struct Reader<'a> {
    db: &'a Connection,
    account: &'a str,
    device: &'a str,
    clock: Clock,
}

pub(super) fn read(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Reply, Failure> {
    let reader = Reader::new(db, session.account, &request.device_id)?;
    match &request.command {
        Command::History { cursor, limit } => reader.page(cursor.as_deref(), *limit).map(Reply::Page),
        Command::Changes { cursor } => reader.changes(cursor).map(Reply::Changes),
        Command::Detail { meeting_id } => reader
            .detail(meeting_id)?
            .map(Box::new)
            .map(Reply::Detail)
            .ok_or(Failure::NotFound),
        _ => Err(Failure::Rejected),
    }
}

impl<'a> Reader<'a> {
    fn new(db: &'a Connection, account: &'a str, device: &'a str) -> Result<Self, Failure> {
        Ok(Self {
            db,
            account,
            device,
            clock: Clock::load(db, account, device)?,
        })
    }

    fn detail(&self, id: &str) -> Result<Option<Meeting>, Failure> {
        let value=self.db.query_row(
            "SELECT m.meeting_id,m.server_id,s.name,r.name,m.started_at_ms,m.duration_ms,
             COALESCE(j.state,m.state),m.author_id,u.display_name,x.id,x.display_name,
             v.revision,v.digest,v.published_at_ms,
             EXISTS(SELECT 1 FROM key_boxes b JOIN device_keys k USING(device_id,key_id)
                WHERE b.meeting_id=m.meeting_id AND b.revision=v.revision AND b.account_id=?1 AND b.device_id=?3
                AND k.purpose='box' AND k.confirmed_at_ms IS NOT NULL AND k.revoked_at_ms IS NULL),
             CASE WHEN j.state='failed' AND m.author_id=?1 THEN j.fence END,
             CASE WHEN m.state='incomplete' AND m.author_id=?1 THEN
                (SELECT recording_id FROM recordings WHERE meeting_id=m.meeting_id AND device_id=?3) END
             FROM meeting_readers z JOIN meetings m USING(meeting_id,server_id)
             JOIN servers s ON s.id=m.server_id JOIN rooms r ON r.server_id=m.server_id AND r.id=m.room_id
             JOIN accounts u ON u.id=m.author_id
             LEFT JOIN transcript_versions v ON v.meeting_id=m.meeting_id AND v.revision=m.visible_revision
             LEFT JOIN jobs j ON j.meeting_id=m.meeting_id AND j.revision=(SELECT MAX(revision) FROM jobs WHERE meeting_id=m.meeting_id)
             LEFT JOIN devices d ON d.device_id=j.device_id AND j.state IN ('assigned','recognizing','publishing','paused')
             LEFT JOIN accounts x ON x.id=COALESCE(v.performer_id,d.account_id)
             WHERE z.account_id=?1 AND z.meeting_id=?2",params![self.account,id,self.device],|r|{
                let performer=if let Some(account_id)=r.get(9)?{Some(Person{account_id,name:r.get(10)?})}else{None};
                let version=if let Some(revision)=r.get(11)?{Some(Version{revision,digest:r.get(12)?,published_at_ms:r.get(13)?,has_key:r.get(14)?})}else{None};
                Ok(Meeting{meeting_id:r.get(0)?,server_id:r.get(1)?,server:r.get(2)?,room:r.get(3)?,started_at_ms:r.get(4)?,
                    duration_ms:r.get(5)?,state:r.get(6)?,author:Person{account_id:r.get(7)?,name:r.get(8)?},performer,version,
                    failed_fence:r.get(15)?,restore_recording_id:r.get(16)?,participants:Vec::new()})
            }).optional()?;
        let Some(mut item) = value else { return Ok(None) };
        let mut stmt = self.db.prepare_cached(
            "SELECT a.account_id,u.display_name FROM attendees a JOIN accounts u
            ON a.account_id=u.id WHERE a.meeting_id=?1 ORDER BY u.display_name,a.account_id",
        )?;
        item.participants = stmt
            .query_map([id], |r| {
                Ok(Person {
                    account_id: r.get(0)?,
                    name: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(item))
    }

    fn page(&self, token: Option<&str>, limit: u32) -> Result<Page, Failure> {
        if !(1..=100).contains(&limit) {
            return Err(Failure::Rejected);
        }
        let (at, id, watermark) = match token {
            Some(token) => match self.clock.decode(token)? {
                Position::Page { at, id, watermark } => (at, id, watermark),
                Position::Events(_) => return Err(Failure::CursorExpired),
            },
            None => (i64::MAX, String::new(), self.clock.high),
        };
        let mut stmt = self.db.prepare(
            "SELECT m.meeting_id,m.started_at_ms FROM meetings m
            JOIN meeting_readers z USING(meeting_id,server_id)
            WHERE z.account_id=?1 AND (m.started_at_ms<?2 OR (m.started_at_ms=?2 AND m.meeting_id>?3))
            ORDER BY m.started_at_ms DESC,m.meeting_id LIMIT ?4",
        )?;
        let ids = stmt
            .query_map(params![self.account, at, id, limit + 1], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut items = Vec::new();
        let mut next_cursor = None;
        for (id, at) in ids.iter().take(limit as usize) {
            items.push(self.detail(id)?.ok_or(Failure::Storage)?);
            if items.len() == limit as usize && ids.len() > items.len() {
                next_cursor = Some(self.clock.encode(&Position::Page {
                    at: *at,
                    id: id.clone(),
                    watermark,
                })?);
            }
        }
        Ok(Page {
            items,
            next_cursor,
            changes_cursor: self.clock.encode(&Position::Events(watermark))?,
        })
    }

    fn changes(&self, cursor: &str) -> Result<Changes, Failure> {
        let Position::Events(after) = self.clock.decode(cursor)? else {
            return Err(Failure::CursorExpired);
        };
        // Несколько переходов одной встречи передаём её последним состоянием.
        let mut stmt = self.db.prepare(
            "SELECT MAX(sequence),object_id,MAX(version) FROM changes
            WHERE scope=?1 AND sequence>?2 AND sequence<=?3 GROUP BY object_id ORDER BY MAX(sequence) LIMIT 101",
        )?;
        let rows = stmt
            .query_map(params![self.account, after, self.clock.high], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = rows.len() > 100;
        let mut items = Vec::new();
        let mut next = self.clock.high;
        for (sequence, meeting_id, version) in rows.into_iter().take(100) {
            let item = self.detail(&meeting_id)?;
            if more {
                next = sequence;
            }
            items.push(Change {
                sequence,
                meeting_id,
                version,
                item,
            });
        }
        Ok(Changes {
            items,
            next_cursor: self.clock.encode(&Position::Events(next))?,
            more,
        })
    }
}
