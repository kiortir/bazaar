//! Право назначает автор. Объявить готовность может лишь устройство,
//! которое подтвердило сохранение. Обе проверки независимы от роли исполнителя.
use super::super::availability;
use super::{Connection, Download, Failure, LEASE, OptionalExtension, Request, params};

pub(super) fn allow(
    db: &Connection,
    account: &str,
    meeting: &str,
    grant: &str,
    allowed: bool,
) -> Result<Vec<Request>, Failure> {
    let valid: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM active_originals p JOIN original_downloads d USING(grant_id)
        WHERE p.author_id=?1 AND p.meeting_id=?2 AND p.grant_id=?3 AND d.saved_at_ms IS NOT NULL)",
        params![account, meeting, grant],
        |r| r.get(0),
    )?;
    if !valid {
        return Err(Failure::NotFound);
    }
    if allowed {
        db.execute(
            "INSERT INTO original_sources(grant_id,permission_id) VALUES(?1,lower(hex(randomblob(32))))
            ON CONFLICT(grant_id) DO NOTHING",
            [grant],
        )?;
    } else {
        db.execute("DELETE FROM original_sources WHERE grant_id=?1", [grant])?;
    }
    Ok(Vec::new())
}

pub(super) fn offer(
    db: &Connection,
    device: &str,
    grant: &str,
    operation: &Download,
    now: i64,
) -> Result<Vec<Request>, Failure> {
    let Download::OfferSource {
        permission_id,
        wav_sha256,
        input_hash,
    } = operation
    else {
        let Download::WithdrawSource { permission_id } = operation else {
            return Err(Failure::Rejected);
        };
        db.execute(
            "UPDATE original_sources SET until_ms=0 WHERE grant_id=?1 AND permission_id=?2 AND
            EXISTS(SELECT 1 FROM original_downloads WHERE grant_id=?1 AND target_device_id=?3)",
            params![grant, permission_id, device],
        )?;
        return Ok(Vec::new());
    };
    let (server, meeting): (String, String) = db
        .query_row(
            "SELECT server_id,meeting_id FROM saved_sources
        WHERE grant_id=?1 AND permission_id=?2 AND device_id=?3 AND wav_sha256=?4 AND input_hash=?5",
            params![grant, permission_id, device, wav_sha256, input_hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM author_jobs WHERE meeting_id=?1 AND input_hash=?2
        AND state IN ('queued','waiting_source','offered','assigned','transferring'))",
        params![meeting, input_hash],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(Failure::Conflict);
    }
    db.execute(
        "UPDATE original_sources SET until_ms=?1 WHERE grant_id=?2",
        params![now + LEASE, grant],
    )?;
    db.execute(
        "UPDATE jobs SET state='queued' WHERE meeting_id=?1 AND state='waiting_source'",
        [&meeting],
    )?;
    db.execute(
        "UPDATE meetings SET state='queued' WHERE meeting_id=?1 AND state='waiting_source'",
        [&meeting],
    )?;
    availability::pending(db, &server, device, Some(permission_id), now)
}
