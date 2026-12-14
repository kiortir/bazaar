//! У выдачи оригинала собственный срок. Работа распознавателя не даёт
//! доступа к этому каналу. Подпись и обе стороны проверяются на каждом шаге.
use super::{Command, Connection, Failure, LEASE, Session, Signed, params, time, transfer::party};
use crate::{
    ident::{random_id, random_key},
    jobs::Grant,
};
use kiotalk_publication::transfer::{Binding, Download, Operation, Purpose, Request, Side};
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
mod sources;

fn pending(db: &Connection, device: &str, grant: Option<&str>, now: i64) -> Result<Vec<Request>, Failure> {
    let mut stmt = db.prepare(
        "SELECT grant_id,download_id,meeting_id,wav_sha256,source_device_id,target_device_id
        FROM live_downloads WHERE until_ms>?1 AND
        ((?3 IS NULL AND source_device_id=?2) OR (grant_id=?3 AND target_device_id=?2))
        ORDER BY until_ms,download_id LIMIT 16",
    )?;
    Ok(stmt
        .query_map(params![now, device, grant], |r| {
            Ok(Request {
                purpose: Purpose::Original {
                    grant_id: r.get(0)?,
                    download_id: r.get(1)?,
                },
                meeting_id: r.get(2)?,
                input_hash: r.get(3)?,
                source_device_id: r.get(4)?,
                target_device_id: r.get(5)?,
                job_id: String::new(),
                revision: 0,
                fence: 0,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn apply(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Vec<Request>, Failure> {
    let now = time(session)?;
    let device = &request.device_id;
    let (meeting, grant, operation) = match &request.command {
        Command::Downloads => return pending(db, device, None, now),
        Command::Download {
            meeting_id,
            grant_id,
            operation,
        } => (meeting_id, grant_id, operation),
        _ => return Err(Failure::Rejected),
    };
    if let Download::AllowSource { allowed } = operation {
        return sources::allow(db, session.account, meeting, grant, *allowed);
    }
    let allowed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM active_originals WHERE
        grant_id=?1 AND meeting_id=?2 AND account_id=?3)",
        params![grant, meeting, session.account],
        |r| r.get(0),
    )?;
    if !allowed {
        return Err(Failure::NotFound);
    }
    let changed = match operation {
        Download::AllowSource { .. } => return Err(Failure::Rejected),
        Download::OfferSource { .. } | Download::WithdrawSource { .. } => {
            return sources::offer(db, device, grant, operation, now);
        }
        Download::Begin => {
            if db.execute(
                "INSERT INTO original_downloads(grant_id,download_id,target_device_id,until_ms)
                VALUES(?1,lower(hex(randomblob(32))),?2,?3) ON CONFLICT(grant_id) DO UPDATE SET
                download_id=excluded.download_id,target_device_id=excluded.target_device_id,until_ms=excluded.until_ms
                WHERE original_downloads.until_ms<=?4 AND original_downloads.saved_at_ms IS NULL",
                params![grant, device, now + LEASE, now],
            )? != 1
            {
                return Err(Failure::Conflict);
            }
            return pending(db, device, Some(grant), now);
        }
        Download::Cancel { download_id } => db.execute(
            "DELETE FROM original_downloads WHERE grant_id=?1
            AND download_id=?2 AND target_device_id=?3 AND saved_at_ms IS NULL",
            params![grant, download_id, device],
        )?,
        Download::Saved { download_id } => db.execute(
            "UPDATE original_downloads SET saved_at_ms=coalesce(saved_at_ms,?4)
            WHERE grant_id=?1 AND download_id=?2 AND target_device_id=?3 AND (until_ms>?4 OR saved_at_ms IS NOT NULL)",
            params![grant, download_id, device, now],
        )?,
    };
    if changed != 1 {
        return Err(Failure::Conflict);
    }
    Ok(Vec::new())
}

pub(super) fn authorize(
    db: &Connection,
    session: &Session<'_>,
    device: &str,
    pair: &Request,
    operation: &Operation,
) -> Result<Grant, Failure> {
    let Purpose::Original { grant_id, download_id } = &pair.purpose else {
        return Err(Failure::Rejected);
    };
    if !pair.job_id.is_empty() || pair.revision != 0 || pair.fence != 0 {
        return Err(Failure::Rejected);
    }
    let now = time(session)?;
    let (side, source, target) = if pair.source_device_id == device {
        (Side::Source, session.account, None)
    } else if pair.target_device_id == device {
        (Side::Target, "", Some(session.account))
    } else {
        return Err(Failure::NotFound);
    };
    let mut grant = db
        .query_row(
            "SELECT server_id,recording_id,duration_ms,bytes,tracks,until_ms
        FROM live_downloads WHERE grant_id=?1 AND download_id=?2 AND meeting_id=?3
        AND wav_sha256=?4 AND source_device_id=?5 AND target_device_id=?6 AND until_ms>?7
        AND ((?9 IS NULL AND author_id=?8) OR account_id=?9)",
            params![
                grant_id,
                download_id,
                pair.meeting_id,
                pair.input_hash,
                pair.source_device_id,
                pair.target_device_id,
                now,
                source,
                target
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, u32>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    // Только получатель продлевает ожидание. После его ухода источник
    // не может самостоятельно удерживать разрешение.
    if side == Side::Target && matches!(operation, Operation::Open) {
        grant.5 = now + LEASE;
        db.execute(
            "UPDATE original_downloads SET until_ms=?1 WHERE download_id=?2",
            params![grant.5, download_id],
        )?;
    }
    let binding = Binding {
        purpose: pair.purpose.clone(),
        service: session.service.into(),
        server_id: grant.0,
        meeting_id: pair.meeting_id.clone(),
        transfer_id: random_id(),
        challenge: format!("{:x}", Sha256::digest(random_key())),
        job_id: String::new(),
        revision: 0,
        fence: 0,
        input_hash: pair.input_hash.clone(),
        recording_id: grant.1,
        duration_ms: grant.2.try_into().map_err(|_| Failure::Rejected)?,
        bytes: grant.3.try_into().map_err(|_| Failure::Rejected)?,
        tracks: grant.4,
        source: party(db, &pair.source_device_id)?,
        target: party(db, &pair.target_device_id)?,
    };
    binding.validate().map_err(|_| Failure::Rejected)?;
    Ok(Grant {
        binding,
        side,
        remaining_ms: u64::try_from(grant.5 - now).map_err(|_| Failure::Rejected)?,
    })
}
