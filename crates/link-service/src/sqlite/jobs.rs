//! Решение о назначении и запись попытки идут в одной транзакции IMMEDIATE.
//! Для передачи проверяем пригодность обеих сторон на одном сервере.

mod attempt;
mod audio;
mod automatic;
mod availability;
mod downloads;
mod publication;
mod read;
mod rollout;
#[cfg(test)]
mod tests;
mod transfer;

use super::SqliteStore;
use crate::{
    devices::{Failure, Session},
    jobs::JobStore,
};
use kiotalk_publication::{
    job::{Details, Item, Mode, Presence, Reply, Role},
    registration::{Command, Signed},
};
use rusqlite::{Connection, TransactionBehavior, params};

const LEASE: i64 = 60_000;
const OFFER: i64 = 15_000;

fn time(session: &Session<'_>) -> Result<i64, Failure> {
    let now = i64::try_from((session.now_ms)()).map_err(|_| Failure::Rejected)?;
    now.checked_add(120_000).ok_or(Failure::Rejected)?;
    Ok(now)
}

fn expire(db: &Connection, now: i64) -> Result<(), Failure> {
    automatic::expire(db, now)?;
    db.execute("DELETE FROM direct_failures WHERE retry_at_ms<=?1", [now])?;
    db.execute("DELETE FROM direct_availability WHERE until_ms<=?1", [now])?;
    db.execute(
        "UPDATE attempts SET ended_at_ms=?1,reason='expired'
        WHERE ended_at_ms IS NULL AND lease_until_ms<=?1",
        [now],
    )?;
    db.execute(
        "UPDATE jobs SET retry_at_ms=NULL,
        reason='expired',state='queued',device_id=NULL,lease_until_ms=NULL
        WHERE lease_until_ms<=?1 AND state IN ('assigned','transferring','recognizing','publishing','paused','offered')",
        [now],
    )?;
    db.execute(
        "UPDATE jobs SET state='waiting_source' WHERE state IN ('queued','offered') AND NOT EXISTS(
        SELECT 1 FROM source_options s WHERE s.meeting_id=jobs.meeting_id AND s.input_hash=jobs.input_hash
        AND s.available_until_ms>?1)",
        [now],
    )?;
    db.execute(
        "UPDATE jobs SET device_id=NULL,lease_until_ms=NULL WHERE state='waiting_source' AND device_id IS NOT NULL",
        [],
    )?;
    db.execute(
        "UPDATE meetings SET state=j.state FROM jobs j
        WHERE j.meeting_id=meetings.meeting_id AND j.revision=coalesce(meetings.visible_revision,0)+1 AND j.state IN ('queued','waiting_source')
        AND meetings.state IN ('queued','waiting_source') AND j.state<>meetings.state",
        [],
    )?;
    Ok(())
}

fn ready(
    db: &Connection,
    account: &str,
    device: &str,
    server: Option<&str>,
    job: Option<&str>,
    now: i64,
) -> Result<Vec<Item>, Failure> {
    let mut stmt = db.prepare(
        "SELECT DISTINCT j.job_id,CASE WHEN j.source_id=?2 THEN j.meeting_id ELSE '' END,j.server_id,
        CASE WHEN j.source_id=?2 THEN j.recording_id ELSE '' END,j.revision,j.input_hash,j.fence,j.bytes,
        j.role,j.started_at_ms,m.duration_ms,CASE WHEN j.role<>'helper' THEN r.name END,
        CASE WHEN j.role<>'helper' THEN a.display_name END
        FROM available_jobs j JOIN meetings m USING(meeting_id) JOIN accounts a ON a.id=j.author_id
        JOIN rooms r ON r.server_id=j.server_id AND r.id=m.room_id
        WHERE j.performer_id=?1 AND j.worker_id=?2 AND (?3 IS NULL OR j.server_id=?3)
        AND (j.state='queued' OR (j.state='offered' AND j.device_id=?2 AND j.lease_until_ms>?4))
        AND (j.retry_at_ms IS NULL OR j.retry_at_ms<=?4)
        AND j.available_until>?4 AND j.direct_retry<=?4 AND (?5 IS NULL OR j.job_id=?5)
        ORDER BY j.state='offered' DESC,j.started_at_ms,j.job_id",
    )?;
    Ok(stmt
        .query_map(params![account, device, server, now, job], |r| {
            Ok(Item {
                job_id: r.get(0)?,
                meeting_id: r.get(1)?,
                server_id: r.get(2)?,
                recording_id: r.get(3)?,
                revision: r.get(4)?,
                input_hash: r.get(5)?,
                fence: r.get(6)?,
                bytes: r.get(7)?,
                details: Some(Details {
                    role: match r.get::<_, String>(8)?.as_str() {
                        "author" => Role::Author,
                        "participant" => Role::Participant,
                        _ => Role::Helper,
                    },
                    started_at_ms: r.get(9)?,
                    duration_ms: r
                        .get::<_, i64>(10)?
                        .try_into()
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    room: r.get(11)?,
                    author: r.get(12)?,
                }),
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn presence(db: &Connection, account: &str, device: &str, p: &Presence, now: i64) -> Result<Reply, Failure> {
    if device != p.device_id || p.input_version != 1 || p.source_recording_ids.len() > 256 {
        return Err(Failure::Rejected);
    }
    let member: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM members WHERE server_id=?1 AND account_id=?2)",
        params![p.server_id, account],
        |r| r.get(0),
    )?;
    if !member {
        return Err(Failure::NotFound);
    }
    let until = now + LEASE;
    let auto = p.available && p.mode == Mode::Auto;
    let state = if auto {
        "auto"
    } else if p.available {
        "manual"
    } else {
        "paused"
    };
    db.execute("INSERT INTO worker_presence(server_id,device_id,state,available_until_ms) VALUES(?1,?2,?3,?4)
        ON CONFLICT(server_id,device_id) DO UPDATE SET state=excluded.state,available_until_ms=excluded.available_until_ms",
        params![p.server_id,device,state,until])?;
    if p.self_test_passed {
        db.execute("DELETE FROM worker_failures WHERE device_id=?1", [device])?;
    }
    for recording in &p.source_recording_ids {
        if db.execute("UPDATE sources SET available_until_ms=?1 WHERE device_id=?2 AND recording_id=?3 AND is_primary=1
            AND meeting_id IN (SELECT meeting_id FROM author_jobs WHERE author_id=?4 AND source_id=?2 AND server_id=?5)",
            params![until,device,recording,account,p.server_id])?!=1 {return Err(Failure::Rejected);}
        db.execute(
            "UPDATE jobs SET state='queued' WHERE recording_id=?1 AND state='waiting_source'",
            [recording],
        )?;
        db.execute(
            "UPDATE meetings SET state='queued' WHERE state='waiting_source'
            AND meeting_id IN (SELECT meeting_id FROM jobs WHERE recording_id=?1 AND state='queued')",
            [recording],
        )?;
    }
    availability::replace(db, p, until)?;
    let (offer, offer_until_ms) = automatic::offer(db, account, p, now)?.unzip();
    Ok(Reply::Presence {
        available_until_ms: until,
        offer,
        offer_until_ms,
        transfers: availability::pending(db, &p.server_id, &p.device_id, None, now)?,
    })
}

fn apply(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Reply, Failure> {
    let now = time(session)?;
    expire(db, now)?;
    let device = &request.device_id;
    match &request.command {
        Command::Presence(p) => presence(db, session.account, device, p, now),
        Command::Claim(c) => attempt::claim(db, session.account, device, c, now),
        Command::Heartbeat(h) => attempt::heartbeat(db, session.account, device, h, now),
        Command::Release(r) => attempt::release(db, session.account, device, r, now),
        _ => Err(Failure::Rejected),
    }
}

impl JobStore for SqliteStore {
    fn download(
        &self,
        session: &Session<'_>,
        request: &Signed,
    ) -> Result<Vec<kiotalk_publication::transfer::Request>, Failure> {
        self.signed_operation(session, request, downloads::apply)
    }
    fn audio_grants(
        &self,
        session: &Session<'_>,
        request: &Signed,
    ) -> Result<Vec<kiotalk_publication::meeting::AudioPermit>, Failure> {
        self.signed_operation(session, request, audio::apply)
    }
    fn status(
        &self,
        session: &Session<'_>,
        device: &str,
        job: &str,
    ) -> Result<kiotalk_publication::job::Status, Failure> {
        use kiotalk_publication::job::Status;
        use rusqlite::OptionalExtension;
        let now = time(session)?;
        self.lock().query_row("SELECT j.state,j.lease_until_ms,
            EXISTS(SELECT 1 FROM sources s WHERE s.recording_id=j.recording_id AND s.device_id=j.source_id
                AND s.input_hash=j.input_hash AND s.available_until_ms>?4),
            EXISTS(SELECT 1 FROM direct_availability x WHERE x.device_id=j.source_id AND x.recording_id=j.recording_id AND x.until_ms>?4),
            j.source_id<>?2,EXISTS(SELECT 1 FROM direct_failures f WHERE f.source_id=j.source_id AND f.target_id=?2 AND f.retry_at_ms>?4)
            FROM job_candidates j WHERE j.job_id=?1 AND j.worker_id=?2 AND j.performer_id=?3",
            params![job,device,session.account,now],|r|{
                Ok(if r.get::<_,Option<i64>>(1)?.is_some_and(|v|v>now) {Status::Busy}
                    else if r.get::<_,String>(0)?=="waiting_source" || !r.get::<_,bool>(2)? || (r.get::<_,bool>(4)? && !r.get::<_,bool>(3)?){Status::WaitingSource}
                    else if r.get::<_,bool>(5)?{Status::WaitingDirect}
                    else{Status::Changed})
            }).optional()?.ok_or(Failure::NotFound)
    }
    fn transfer(&self, session: &Session<'_>, request: &Signed) -> Result<crate::jobs::Grant, Failure> {
        self.signed_operation(session, request, transfer::authorize)
    }
    fn history(&self, session: &Session<'_>, request: &Signed) -> Result<kiotalk_publication::history::Reply, Failure> {
        self.signed_operation(session, request, super::history::read)
    }
    fn recent(&self, session: &Session<'_>, request: &Signed) -> Result<Vec<kiotalk_publication::Recent>, Failure> {
        self.signed_operation(session, request, read::recent)
    }
    fn delivery(&self, session: &Session<'_>, request: &Signed) -> Result<kiotalk_publication::Delivery, Failure> {
        self.signed_operation(session, request, read::delivery)
    }
    fn recipients(&self, session: &Session<'_>, request: &Signed) -> Result<kiotalk_publication::Recipients, Failure> {
        self.signed_operation(session, request, publication::recipients)
    }

    fn publish(
        &self,
        session: &Session<'_>,
        request: &Signed,
        body: &[u8],
    ) -> Result<kiotalk_publication::Receipt, Failure> {
        let parsed = publication::parse(request, body)?;
        self.signed_operation(session, request, |db, session, request| {
            publication::save(db, session, request, &parsed)
        })
    }

    fn jobs(&self, session: &Session<'_>, device: &str) -> Result<Vec<Item>, Failure> {
        let now = time(session)?;
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        expire(&tx, now)?;
        let result = ready(&tx, session.account, device, None, None, now)?;
        tx.commit()?;
        Ok(result)
    }

    fn job(&self, session: &Session<'_>, request: &Signed) -> Result<Reply, Failure> {
        self.signed_operation(session, request, apply)
    }

    fn expire_jobs(&self, now: i64) -> Result<(), Failure> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        expire(&tx, now)?;
        tx.commit()?;
        Ok(())
    }
}
