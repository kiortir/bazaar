//! Снимок ограничивает выдачу сверху. Отзыв прав действует и для старых встреч.

use kiotalk_publication::worker::{Helper, Notice};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

pub(super) fn notice(db: &Connection, server: &str, meeting: Option<&str>) -> rusqlite::Result<Notice> {
    let mut stmt = db.prepare(
        "SELECT display_name,device_id,generation,revision FROM active_workers w
        WHERE server_id=?1 AND (?2 IS NULL OR EXISTS(SELECT 1 FROM eligible_workers e
        WHERE e.meeting_id=?2 AND e.server_id=w.server_id AND e.device_id=w.device_id AND e.generation=w.generation))
        ORDER BY device_id",
    )?;
    let mut rows = stmt.query(params![server, meeting])?;
    let mut digest = Sha256::new();
    digest.update(server);
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let display_name: String = row.get(0)?;
        let device: String = row.get(1)?;
        // Код не позволяет сопоставлять компьютеры в списках разных команд.
        let computer = format!("{:x}", Sha256::digest(format!("{server}\0{device}")));
        digest.update(&computer);
        digest.update(row.get::<_, i64>(2)?.to_be_bytes());
        digest.update(row.get::<_, i64>(3)?.to_be_bytes());
        digest.update(Sha256::digest(&display_name));
        items.push(Helper {
            display_name,
            computer: computer[..12].to_owned(),
        });
    }
    Ok(Notice {
        items,
        fingerprint: format!("{:x}", digest.finalize()),
        recording: meeting.is_some(),
    })
}

pub(in crate::sqlite) fn snapshot(
    db: &Connection,
    id: &str,
    server: &str,
    policy: Option<&str>,
    at: i64,
) -> rusqlite::Result<()> {
    let Some(policy) = policy else { return Ok(()) };
    if notice(db, server, None)?.fingerprint == policy {
        db.execute(
            "INSERT INTO eligible_workers(meeting_id,server_id,account_id,device_id,generation)
            SELECT ?1,server_id,account_id,device_id,generation FROM active_workers
            WHERE server_id=?2 AND active_since<?3
                AND NOT EXISTS(SELECT 1 FROM processing_policy WHERE workers=0)",
            params![id, server, at],
        )?;
    }
    Ok(())
}

// При отзыве помощи участник сохраняет собственные права. При выходе из
// команды прекращаем все его попытки только на этом сервере.
pub(super) fn stop(
    db: &Connection,
    server: &str,
    account: &str,
    device: Option<&str>,
    now: i64,
) -> rusqlite::Result<()> {
    let mut stmt = db.prepare(
        "SELECT j.job_id,j.fence FROM jobs j JOIN meetings m USING(meeting_id)
        JOIN devices d ON j.device_id=d.device_id
        WHERE m.server_id=?1 AND d.account_id=?2 AND (?3 IS NULL OR (d.device_id=?3
        AND EXISTS(SELECT 1 FROM eligible_workers w JOIN team_workers t USING(server_id,account_id,device_id,generation)
            WHERE w.meeting_id=m.meeting_id AND w.device_id=?3 AND t.revoked_at_ms IS NULL)
        AND NOT EXISTS(SELECT 1 FROM attendees a WHERE a.meeting_id=m.meeting_id AND a.account_id=?2)))
        AND (j.state='offered' OR EXISTS(SELECT 1 FROM attempts a WHERE a.job_id=j.job_id
            AND a.fence=j.fence AND a.ended_at_ms IS NULL AND a.device_id=j.device_id))",
    )?;
    let jobs = stmt
        .query_map(params![server, account, device], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (job, fence) in jobs {
        db.execute(
            "UPDATE attempts SET ended_at_ms=?3,reason='worker_revoked'
            WHERE job_id=?1 AND fence=?2 AND ended_at_ms IS NULL",
            params![job, fence, now],
        )?;
        db.execute(
            "UPDATE jobs SET state='queued',device_id=NULL,lease_until_ms=NULL,reason='worker_revoked'
            WHERE job_id=?1 AND fence=?2",
            params![job, fence],
        )?;
    }
    Ok(())
}

pub(super) fn retire(
    db: &Connection,
    server: &str,
    account: &str,
    device: Option<&str>,
    now: i64,
) -> rusqlite::Result<()> {
    stop(db, server, account, device, now)?;
    let key = params![server, account, device, now];
    db.execute(
        "UPDATE worker_consent SET revoked_at_ms=?4 WHERE server_id=?1 AND account_id=?2
        AND (?3 IS NULL OR device_id=?3) AND revoked_at_ms IS NULL",
        key,
    )?;
    db.execute(
        "UPDATE team_workers SET revoked_at_ms=?4 WHERE server_id=?1 AND account_id=?2
        AND (?3 IS NULL OR device_id=?3) AND revoked_at_ms IS NULL",
        key,
    )?;
    Ok(())
}

pub(in crate::sqlite) fn remove_member(db: &Connection, server: &str, account: &str, now: i64) -> rusqlite::Result<()> {
    retire(db, server, account, None, now)?;
    db.execute(
        "DELETE FROM worker_presence WHERE server_id=?1 AND device_id IN
        (SELECT device_id FROM devices WHERE account_id=?2)",
        params![server, account],
    )?;
    db.execute(
        "DELETE FROM sources WHERE device_id IN (SELECT device_id FROM devices WHERE account_id=?2)
        AND meeting_id IN (SELECT meeting_id FROM meetings WHERE server_id=?1)",
        params![server, account],
    )?;
    db.execute(
        "UPDATE audio_grants SET revoked_at_ms=?3 WHERE account_id=?2 AND revoked_at_ms IS NULL
        AND meeting_id IN (SELECT meeting_id FROM meetings WHERE server_id=?1)",
        params![server, account, now],
    )?;
    Ok(())
}
