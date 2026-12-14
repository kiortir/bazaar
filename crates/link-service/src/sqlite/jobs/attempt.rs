//! Время определяет служба. Прежний номер попытки не даёт права продлить,
//! завершить или вернуть чужое назначение даже на том же компьютере.

use super::{Failure, LEASE, ready};
use kiotalk_publication::job::{Assignment, Claim, Heartbeat, Mode, Reason, Release, Reply, Stage};
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn claim(db: &Connection, account: &str, device: &str, c: &Claim, now: i64) -> Result<Reply, Failure> {
    if c.device_id != device {
        return Err(Failure::Rejected);
    }
    let item = ready(db, account, device, None, Some(&c.job_id), now)?
        .into_iter()
        .next()
        .ok_or(Failure::Conflict)?;
    if c.expected_fence != item.fence || c.expected_revision != item.revision || c.input_hash != item.input_hash {
        return Err(Failure::Conflict);
    }
    let (key, source, meeting_id, recording_id, permission): (String, String, String, String,Option<String>) = db
        .query_row(
            "SELECT j.worker_key,j.sender_id,j.meeting_id,j.recording_id,j.permission_id FROM available_jobs j JOIN worker_presence p
        ON p.server_id=j.server_id AND p.device_id=j.worker_id
        WHERE j.job_id=?1 AND p.device_id=?2 AND p.available_until_ms>?3 AND p.state IN ('manual','auto')
        AND (?4 OR (p.state='auto' AND j.state='offered' AND j.device_id=?2 AND j.lease_until_ms>?3
            AND EXISTS(SELECT 1 FROM automatic_roles ar WHERE ar.server_id=j.server_id AND ar.device_id=?2 AND ar.role=j.role)))
        AND j.available_until>?3 AND j.direct_retry<=?3 AND (?5 OR j.permission_id IS NULL)
        AND NOT EXISTS(SELECT 1 FROM attempts WHERE device_id=?2 AND ended_at_ms IS NULL)
        ORDER BY j.permission_id IS NOT NULL,j.available_until DESC,j.sender_id LIMIT 1",
            params![item.job_id, device, now, c.mode == Mode::Manual,c.secondary_sources],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?,r.get(4)?)),
        )
        .optional()?
        .ok_or(Failure::Conflict)?;
    let fence = item.fence.checked_add(1).ok_or(Failure::Conflict)?;
    let until = now + LEASE;
    db.execute(
        "UPDATE jobs SET state='queued',device_id=NULL,lease_until_ms=NULL
        WHERE device_id=?1 AND state='offered' AND job_id<>?2",
        params![device, item.job_id],
    )?;
    if db.execute(
        "UPDATE jobs SET state='assigned',device_id=?1,lease_until_ms=?2,fence=?3,reason=NULL,retry_at_ms=NULL
        WHERE job_id=?4 AND fence=?5 AND state IN ('queued','offered')",
        params![device, until, fence, item.job_id, item.fence],
    )? != 1
    {
        return Err(Failure::Conflict);
    }
    db.execute(
        "INSERT INTO attempts(job_id,fence,device_id,signing_key_id,stage,started_at_ms,lease_until_ms)
        VALUES(?1,?2,?3,?4,'assigned',?5,?6)",
        params![item.job_id, fence, device, key, now, until],
    )?;
    db.execute(
        "INSERT INTO attempt_progress(job_id,fence) VALUES(?1,?2)",
        params![item.job_id, fence],
    )?;
    let author_id = if let Some(ticket) = permission {
        db.execute(
            "INSERT INTO secondary_routes VALUES(?1,?2,?3,?4)",
            params![item.job_id, fence, source, ticket],
        )?;
        Some(db.query_row(
            "SELECT author_id FROM meetings WHERE meeting_id=?1",
            [&meeting_id],
            |r| r.get(0),
        )?)
    } else {
        None
    };
    let speakers = if device == source {
        std::collections::BTreeMap::new()
    } else {
        db.prepare(
            "SELECT a.id,a.display_name FROM attendees t JOIN accounts a ON a.id=t.account_id
            WHERE t.meeting_id=?1",
        )?
        .query_map([&meeting_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?
    };
    Ok(Reply::Assignment(Assignment {
        author_id,
        job_id: item.job_id,
        meeting_id,
        server_id: item.server_id,
        recording_id,
        revision: item.revision,
        input_hash: item.input_hash,
        fence,
        bytes: item.bytes,
        device_id: device.into(),
        state: "assigned".into(),
        lease_until_ms: until,
        source_device_ids: vec![source],
        speakers,
    }))
}

struct Progress {
    source: String,
    stage: String,
    done: u32,
    total: u32,
    paused: Option<i64>,
}

pub(in crate::sqlite) struct Attempt<'a> {
    pub account: &'a str,
    pub device: &'a str,
    pub job: &'a str,
    pub hash: &'a str,
    pub revision: u32,
    pub fence: i64,
}

impl Attempt<'_> {
    fn current(&self, db: &Connection, now: i64) -> Result<Progress, Failure> {
        db.query_row(
            "SELECT a.stage,p.done,p.total,p.paused_at_ms,coalesce(r.device_id,j.source_id) FROM job_candidates j
            JOIN attempts a USING(job_id,fence) JOIN attempt_progress p USING(job_id,fence)
            LEFT JOIN secondary_routes r USING(job_id,fence)
            WHERE j.job_id=?1 AND j.performer_id=?2 AND j.worker_id=?3 AND j.device_id=?3
            AND j.input_hash=?4 AND j.revision=?5 AND j.fence=?6 AND a.device_id=?3 AND a.signing_key_id=j.worker_key
            AND j.lease_until_ms>?7 AND a.lease_until_ms>?7 AND a.ended_at_ms IS NULL
            AND j.state IN ('assigned','transferring','recognizing','publishing','paused')",
            params![
                self.job,
                self.account,
                self.device,
                self.hash,
                self.revision,
                self.fence,
                now
            ],
            |r| {
                Ok(Progress {
                    stage: r.get(0)?,
                    done: r.get(1)?,
                    total: r.get(2)?,
                    paused: r.get(3)?,
                    source: r.get(4)?,
                })
            },
        )
        .optional()?
        .ok_or(Failure::Conflict)
    }
}

pub(super) fn heartbeat(
    db: &Connection,
    account: &str,
    device: &str,
    h: &Heartbeat,
    now: i64,
) -> Result<Reply, Failure> {
    let current = Attempt {
        account,
        device,
        job: &h.job_id,
        hash: &h.input_hash,
        revision: h.revision,
        fence: h.fence,
    }
    .current(db, now)?;
    let stage = match h.stage {
        Stage::Transferring => "transferring",
        Stage::Recognizing => "recognizing",
        Stage::Publishing => "publishing",
        Stage::Paused => "paused",
    };
    let (until, paused) = if h.stage == Stage::Paused {
        let start = current.paused.unwrap_or(now);
        (start + LEASE, Some(start))
    } else {
        if h.done > h.total
            || h.total == 0
            || (h.stage == Stage::Transferring
                && (current.source == device || !matches!(current.stage.as_str(), "assigned" | "transferring")))
            || (h.stage == Stage::Recognizing
                && current.source != device
                && current.stage != "recognizing"
                && (current.stage != "transferring" || current.done != current.total))
            || (stage == current.stage && (h.total != current.total || h.done < current.done))
            || (h.stage == Stage::Recognizing && current.stage == "publishing")
            || (h.stage == Stage::Publishing
                && current.stage != "publishing"
                && (current.stage != "recognizing" || current.done != current.total))
        {
            return Err(Failure::Conflict);
        }
        db.execute(
            "UPDATE attempts SET stage=?1 WHERE job_id=?2 AND fence=?3",
            params![stage, h.job_id, h.fence],
        )?;
        db.execute(
            "UPDATE attempt_progress SET done=?1,total=?2 WHERE job_id=?3 AND fence=?4",
            params![h.done, h.total, h.job_id, h.fence],
        )?;
        (now + LEASE, None)
    };
    db.execute(
        "UPDATE attempt_progress SET paused_at_ms=?1 WHERE job_id=?2 AND fence=?3",
        params![paused, h.job_id, h.fence],
    )?;
    db.execute(
        "UPDATE attempts SET lease_until_ms=?1 WHERE job_id=?2 AND fence=?3",
        params![until, h.job_id, h.fence],
    )?;
    db.execute(
        "UPDATE jobs SET state=?1,lease_until_ms=?2 WHERE job_id=?3 AND fence=?4",
        params![stage, until, h.job_id, h.fence],
    )?;
    Ok(Reply::Progress {
        fence: h.fence,
        lease_until_ms: until,
    })
}

pub(super) fn release(db: &Connection, account: &str, device: &str, r: &Release, now: i64) -> Result<Reply, Failure> {
    let current = Attempt {
        account,
        device,
        job: &r.job_id,
        hash: &r.input_hash,
        revision: r.revision,
        fence: r.fence,
    }
    .current(db, now)?;
    let (reason, retry) = match r.reason {
        Reason::Returned => {
            db.execute(
                "INSERT INTO skipped_offers(job_id,device_id,until_ms) VALUES(?1,?2,?3)
                ON CONFLICT(job_id,device_id) DO UPDATE SET until_ms=excluded.until_ms",
                params![r.job_id, device, now + super::OFFER],
            )?;
            ("returned", None)
        }
        Reason::NoDirect => {
            if current.source == device || !matches!(current.stage.as_str(), "assigned" | "transferring") {
                return Err(Failure::Conflict);
            }
            db.execute(
                "INSERT INTO direct_failures(source_id,target_id,retry_at_ms) VALUES(?1,?2,?3)
                ON CONFLICT(source_id,target_id) DO UPDATE SET retry_at_ms=excluded.retry_at_ms",
                params![
                    current.source,
                    device,
                    now.checked_add(300_000).ok_or(Failure::Rejected)?
                ],
            )?;
            ("waiting_direct", None)
        }
        Reason::Network => {
            let previous: i64 = db.query_row(
                "SELECT COUNT(*) FROM attempts WHERE job_id=?1 AND reason='network'
                AND fence>COALESCE((SELECT MAX(fence) FROM attempts WHERE job_id=?1 AND reason<>'network'),0)",
                [&r.job_id],
                |row| row.get(0),
            )?;
            let delay = match previous {
                0 => 5_000,
                1 => 30_000,
                _ => 120_000,
            };
            ("network", Some(now + delay))
        }
        Reason::Model | Reason::Memory => {
            let reason = if r.reason == Reason::Model { "model" } else { "memory" };
            db.execute(
                "INSERT INTO worker_failures(device_id,reason,failed_at_ms) VALUES(?1,?2,?3)
                ON CONFLICT(device_id) DO UPDATE SET reason=excluded.reason,failed_at_ms=excluded.failed_at_ms",
                params![device, reason, now],
            )?;
            (reason, None)
        }
        Reason::InvalidInput => ("invalid_input", None),
    };
    // Классификация службы приоритетнее подсказки клиента.
    let state = if r.reason == Reason::InvalidInput && current.source == device {
        "failed"
    } else {
        "queued"
    };
    db.execute(
        "UPDATE attempts SET ended_at_ms=?1,reason=?2 WHERE job_id=?3 AND fence=?4",
        params![now, reason, r.job_id, r.fence],
    )?;
    db.execute(
        "UPDATE jobs SET state=?1,reason=?2,retry_at_ms=?3,device_id=NULL,lease_until_ms=NULL
        WHERE job_id=?4 AND fence=?5",
        params![state, reason, retry, r.job_id, r.fence],
    )?;
    Ok(Reply::Released {
        fence: r.fence,
        retry_at_ms: retry,
    })
}
