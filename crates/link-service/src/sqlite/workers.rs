//! Помощь другим участникам требует двух решений в пределах одного назначения.

use kiotalk_publication::{
    registration::{Command, Signed},
    worker::{Decision, Notice, Offer, Status},
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::SqliteStore;
use crate::{
    devices::{Failure, Session},
    store::now_ms,
    workers::{Assignment, Candidate, WorkerStore},
};

mod access;
#[cfg(test)]
mod tests;
pub(super) use access::{remove_member, snapshot};

fn status(row: &Row<'_>) -> rusqlite::Result<Status> {
    match row.get::<_, String>("status")?.as_str() {
        "pending" => Ok(Status::Pending),
        "active" => Ok(Status::Active),
        "paused" => Ok(Status::Paused),
        "unassigned" => Ok(Status::Unassigned),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn candidate(row: &Row<'_>) -> rusqlite::Result<Candidate> {
    Ok(Candidate {
        account_id: row.get("account_id")?,
        username: row.get("username")?,
        display_name: row.get("display_name")?,
        device_id: row.get("device_id")?,
        generation: row.get("generation")?,
        status: status(row)?,
    })
}

fn offer(row: &Row<'_>) -> rusqlite::Result<Offer> {
    Ok(Offer {
        server_id: row.get("server_id")?,
        server_name: row.get("name")?,
        generation: row.get("generation")?,
        revision: row.get("revision")?,
        status: status(row)?,
    })
}

fn apply(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Offer, Failure> {
    let Command::Consent(cmd) = &request.command else {
        return Err(Failure::Rejected);
    };
    if cmd.device_id != request.device_id || cmd.generation == 0 {
        return Err(Failure::Rejected);
    }
    let key = params![cmd.server_id, session.account, cmd.device_id];
    let read = || {
        db.query_row(
            "SELECT w.*,s.name FROM worker_candidates w JOIN servers s ON s.id=w.server_id
        WHERE w.server_id=?1 AND w.account_id=?2 AND w.device_id=?3",
            key,
            offer,
        )
        .optional()?
        .ok_or(Failure::NotFound)
    };
    let current = read()?;
    if current.generation != cmd.generation {
        return Err(Failure::Conflict);
    }
    let (before, after) = match cmd.decision {
        Decision::Accept => (Status::Pending, Status::Active),
        Decision::Pause => (Status::Active, Status::Paused),
        Decision::Resume => (Status::Paused, Status::Active),
        Decision::Withdraw => (current.status, Status::Unassigned),
    };
    let repeat = match cmd.decision {
        Decision::Withdraw => current.revision == cmd.revision,
        Decision::Accept => cmd.revision == 0 && current.revision == 1,
        Decision::Resume => cmd.revision > 0 && cmd.revision.checked_add(1) == Some(current.revision),
        Decision::Pause => cmd.revision.checked_add(1) == Some(current.revision),
    };
    if current.status == after && repeat {
        return Ok(current);
    }
    if current.revision != cmd.revision || current.status != before {
        return Err(Failure::Conflict);
    }
    let now = i64::try_from((session.now_ms)()).map_err(|_| Failure::Storage)?;
    let values = params![cmd.server_id, session.account, cmd.device_id, cmd.generation, now];
    match cmd.decision {
        Decision::Accept => {
            db.execute(
                "INSERT INTO worker_consent(server_id,account_id,device_id,generation,accepted_at_ms)
                VALUES(?1,?2,?3,?4,?5)",
                values,
            )?;
            db.execute(
                "INSERT INTO worker_controls(server_id,account_id,device_id,generation,revision,paused,changed_at_ms)
                VALUES(?1,?2,?3,?4,1,0,?5)",
                values,
            )?;
        }
        Decision::Pause | Decision::Resume => {
            db.execute(
                "UPDATE worker_controls SET revision=revision+1,paused=?6,changed_at_ms=?5
                WHERE server_id=?1 AND account_id=?2 AND device_id=?3 AND generation=?4",
                params![
                    cmd.server_id,
                    session.account,
                    cmd.device_id,
                    cmd.generation,
                    now,
                    after == Status::Paused
                ],
            )?;
            if after == Status::Paused {
                access::stop(db, &cmd.server_id, session.account, Some(&cmd.device_id), now)?;
            }
        }
        Decision::Withdraw => access::retire(db, &cmd.server_id, session.account, Some(&cmd.device_id), now)?,
    }
    read()
}

impl WorkerStore for SqliteStore {
    fn candidates(&self, server: &str, account: Option<&str>, after: &str) -> Result<Vec<Candidate>, Failure> {
        let db = self.lock();
        let mut stmt = db.prepare(
            "SELECT * FROM worker_candidates WHERE server_id=?1
            AND (?2 IS NULL OR account_id=?2) AND device_id>?3 ORDER BY device_id LIMIT 51",
        )?;
        Ok(stmt
            .query_map(params![server, account, after], candidate)?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn assign(&self, server: &str, account: &str, request: &Assignment, enable: bool) -> Result<Candidate, Failure> {
        let mut conn = self.lock();
        let db = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let read = || {
            db.query_row(
                "SELECT * FROM worker_candidates WHERE server_id=?1 AND account_id=?2 AND device_id=?3",
                params![server, account, request.device_id],
                candidate,
            )
            .optional()?
            .ok_or(Failure::NotFound)
        };
        let current = read()?;
        let now = i64::try_from(now_ms()).map_err(|_| Failure::Storage)?;
        let assigned = current.status != Status::Unassigned;
        let expected = request
            .generation
            .checked_add(u32::from(enable && assigned))
            .ok_or(Failure::Conflict)?;
        if current.generation != expected {
            return Err(Failure::Conflict);
        }
        if enable && !assigned {
            db.execute(
                "INSERT INTO team_workers(server_id,account_id,device_id,generation,assigned_at_ms)
                VALUES(?1,?2,?3,?4,?5)",
                params![
                    server,
                    account,
                    request.device_id,
                    current.generation.checked_add(1).ok_or(Failure::Conflict)?,
                    now
                ],
            )?;
        } else if !enable && assigned {
            access::retire(&db, server, account, Some(&request.device_id), now)?;
        }
        let result = read()?;
        db.commit()?;
        Ok(result)
    }

    fn offers(&self, account: &str, device: &str, after: &str) -> Result<Vec<Offer>, Failure> {
        let db = self.lock();
        let mut stmt=db.prepare("SELECT w.*,s.name FROM worker_candidates w JOIN servers s ON s.id=w.server_id
            WHERE w.account_id=?1 AND w.device_id=?2 AND w.status<>'unassigned' AND w.server_id>?3 ORDER BY w.server_id LIMIT 51")?;
        Ok(stmt
            .query_map(params![account, device, after], offer)?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn consent(&self, session: &Session<'_>, request: &Signed) -> Result<Offer, Failure> {
        self.signed_operation(session, request, apply)
    }

    fn notice(&self, server: &str, account: &str, room: Option<&str>) -> Result<Notice, Failure> {
        let mut conn = self.lock();
        let db = conn.transaction()?;
        let member: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM members WHERE server_id=?1 AND account_id=?2)",
            params![server, account],
            |r| r.get(0),
        )?;
        if !member {
            return Err(Failure::Rejected);
        }
        let meeting: Option<String> = db
            .query_row(
                "SELECT meeting_id FROM meetings WHERE server_id=?1 AND room_id=?2
            AND state='recording' ORDER BY started_at_ms DESC LIMIT 1",
                params![server, room],
                |r| r.get(0),
            )
            .optional()?;
        let result = access::notice(&db, server, meeting.as_deref())?;
        db.commit()?;
        Ok(result)
    }

    fn can_help(&self, meeting: &str, device: &str) -> Result<bool, Failure> {
        Ok(self.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM eligible_workers e
            JOIN active_workers w USING(server_id,account_id,device_id,generation)
            JOIN meetings m USING(server_id,meeting_id)
            WHERE e.meeting_id=?1 AND e.device_id=?2 AND m.state IN ('preparing','queued','waiting_source'))",
            params![meeting, device],
            |r| r.get(0),
        )?)
    }
}
