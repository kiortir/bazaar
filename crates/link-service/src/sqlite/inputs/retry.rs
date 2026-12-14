//! Задание создаётся в той же транзакции, что и квитанция запроса.
//! Указатель на прежнюю версию меняется лишь при успешной публикации.
use super::{Connection, Failure, OptionalExtension, Queued, Session, Signed, params, random_account_id, refresh};
use kiotalk_publication::meeting::{Retry, RetryMode};
use sha2::{Digest, Sha256};

fn queued(db: &Connection, id: &str) -> Result<Queued, Failure> {
    Ok(db.query_row(
        "SELECT meeting_id,recording_id,input_hash,revision FROM jobs WHERE job_id=?1",
        [id],
        |r| {
            Ok(Queued {
                job_id: id.into(),
                meeting_id: r.get(0)?,
                recording_id: r.get(1)?,
                input_hash: r.get(2)?,
                revision: r.get(3)?,
            })
        },
    )?)
}

pub(super) fn apply(
    db: &Connection,
    session: &Session<'_>,
    request: &Signed,
    r: &Retry,
    now: i64,
) -> Result<Queued, Failure> {
    if r.expected_revision == 0 || r.command_id.len() != 64 || !r.command_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Failure::Rejected);
    }
    let visible: u32 = db
        .query_row(
            "SELECT coalesce(m.visible_revision,0) FROM meetings m
        JOIN meeting_readers z ON z.meeting_id=m.meeting_id AND z.account_id=m.author_id
        JOIN meeting_checks c ON c.meeting_id=m.meeting_id
        JOIN meeting_inputs i ON i.meeting_id=m.meeting_id
        JOIN recordings a ON a.meeting_id=m.meeting_id AND a.recording_id=i.recording_id AND a.input_hash=i.input_hash
        WHERE m.meeting_id=?1 AND m.author_id=?2 AND c.reason IS NULL AND a.state='sealed'",
            params![r.meeting_id, session.account],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    let path = request.command.route().1;
    let key = params![session.account, request.device_id, path, r.command_id];
    let hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(r).map_err(|_| Failure::Rejected)?)
    );
    let receipt: Option<(String, String)> = db
        .query_row(
            "SELECT request_hash,receipt_id FROM idempotency
        WHERE account_id=?1 AND device_id=?2 AND path=?3 AND command_id=?4",
            key,
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((prior, job)) = receipt {
        if prior != hash {
            return Err(Failure::Conflict);
        }
        return queued(db, &job);
    }
    let next = visible.checked_add(1).ok_or(Failure::Conflict)?;
    let job = match r.action {
        RetryMode::Rerun if r.expected_revision == visible => {
            let job = random_account_id();
            if db.execute(
                "INSERT INTO jobs(job_id,meeting_id,recording_id,revision,input_hash,state)
                SELECT ?1,meeting_id,recording_id,?2,input_hash,'queued' FROM jobs
                WHERE meeting_id=?3 AND revision=?4 AND state='ready'
                AND NOT EXISTS(SELECT 1 FROM jobs WHERE meeting_id=?3 AND revision>?4)",
                params![job, next, r.meeting_id, visible],
            )? != 1
            {
                return Err(Failure::Conflict);
            }
            job
        }
        RetryMode::Resume { fence } if r.expected_revision == next && fence > 0 => db
            .query_row(
                "UPDATE jobs SET state='queued',reason=NULL,retry_at_ms=NULL
                WHERE meeting_id=?1 AND revision=?2 AND state='failed' AND fence=?3 RETURNING job_id",
                params![r.meeting_id, next, fence],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Failure::Conflict)?,
        _ => return Err(Failure::Conflict),
    };
    refresh(db, &r.meeting_id, now)?;
    db.execute(
        "INSERT INTO idempotency(account_id,device_id,path,command_id,request_hash,receipt_id,created_at_ms)
        VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![session.account, request.device_id, path, r.command_id, hash, job, now],
    )?;
    queued(db, &job)
}
