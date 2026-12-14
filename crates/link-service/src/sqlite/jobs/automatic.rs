//! Срок предложения относится к паре «запись и исполнитель».
//! Пропуск не удерживает запись для остальных компьютеров.
use super::{Connection, Failure, Item, Mode, OFFER, Presence, params, ready};
use kiotalk_publication::job::Scope;
use rusqlite::OptionalExtension;

pub(super) fn expire(db: &Connection, now: i64) -> Result<(), Failure> {
    db.execute("DELETE FROM skipped_offers WHERE until_ms<=?1", [now])?;
    db.execute(
        "INSERT INTO skipped_offers(job_id,device_id,until_ms)
        SELECT job_id,device_id,lease_until_ms+?2 FROM jobs
        WHERE state='offered' AND lease_until_ms<=?1 AND lease_until_ms+?2>?1
        ON CONFLICT(job_id,device_id) DO UPDATE SET until_ms=excluded.until_ms",
        params![now, OFFER],
    )?;
    Ok(())
}

fn update(db: &Connection, p: &Presence, now: i64) -> Result<(), Failure> {
    let args = params![p.server_id, p.device_id];
    db.execute("DELETE FROM automatic_roles WHERE server_id=?1 AND device_id=?2", args)?;
    if p.mode == Mode::Auto && p.available {
        // Первоначальный контракт знал только записи автора.
        let scope = p.scope.unwrap_or(Scope {
            own: true,
            ..Scope::default()
        });
        for (role, enabled) in [
            ("author", scope.own),
            ("participant", scope.participant),
            ("helper", scope.helper),
        ] {
            if enabled {
                db.execute(
                    "INSERT INTO automatic_roles VALUES(?1,?2,?3)",
                    params![p.server_id, p.device_id, role],
                )?;
            }
        }
    }
    db.execute(
        "UPDATE jobs SET state='queued',device_id=NULL,lease_until_ms=NULL
        WHERE state='offered' AND device_id=?2 AND meeting_id IN (SELECT meeting_id FROM meetings WHERE server_id=?1)
        AND NOT EXISTS(SELECT 1 FROM available_jobs j JOIN automatic_roles r ON r.server_id=j.server_id
             AND r.device_id=j.worker_id AND r.role=j.role
             WHERE j.job_id=jobs.job_id AND j.worker_id=?2 AND j.available_until>?3 AND j.direct_retry<=?3)",
        params![p.server_id, p.device_id, now],
    )?;
    Ok(())
}

fn winner(db: &Connection, p: &Presence, now: i64) -> Result<Option<String>, Failure> {
    // Выбираем старейшую работу, для которой этот компьютер первый в очереди.
    // Пропустившие предложение и занятые на другом сервере не конкурируют.
    Ok(db.query_row("WITH eligible AS (
        SELECT j.job_id,j.worker_id,j.started_at_ms,
            row_number() OVER (PARTITION BY j.job_id ORDER BY
                CASE WHEN j.role='author' THEN 0
                    WHEN j.role='participant' AND EXISTS(
                        SELECT 1 FROM active_originals o JOIN original_downloads d USING(grant_id)
                        WHERE o.meeting_id=j.meeting_id AND o.recording_id=j.recording_id
                        AND d.target_device_id=j.worker_id AND d.saved_at_ms IS NOT NULL) THEN 1
                    WHEN j.role='participant' THEN 2 ELSE 3 END,
                (SELECT max(started_at_ms) FROM attempts a WHERE a.device_id=j.worker_id),
                j.worker_id) AS place
        FROM available_jobs j JOIN worker_presence p ON p.server_id=j.server_id AND p.device_id=j.worker_id
        JOIN automatic_roles r ON r.server_id=j.server_id AND r.device_id=j.worker_id AND r.role=j.role
        WHERE j.server_id=?1 AND j.state='queued' AND j.available_until>?3 AND j.direct_retry<=?3
        AND coalesce(j.retry_at_ms,0)<=?3 AND p.state='auto' AND p.available_until_ms>?3
        AND NOT EXISTS(SELECT 1 FROM skipped_offers x WHERE x.job_id=j.job_id AND x.device_id=j.worker_id AND x.until_ms>?3)
        AND NOT EXISTS(SELECT 1 FROM attempts a WHERE a.device_id=j.worker_id AND a.ended_at_ms IS NULL)
        AND NOT EXISTS(SELECT 1 FROM jobs o WHERE o.device_id=j.worker_id AND o.state='offered'))
        SELECT job_id FROM eligible WHERE worker_id=?2 AND place=1 ORDER BY started_at_ms,job_id LIMIT 1",
        params![p.server_id,p.device_id,now],|r|r.get(0)).optional()?)
}

pub(super) fn offer(db: &Connection, account: &str, p: &Presence, now: i64) -> Result<Option<(Item, i64)>, Failure> {
    update(db, p, now)?;
    if !p.available || p.mode != Mode::Auto {
        return Ok(None);
    }
    let previous: Option<(String, i64)> = db
        .query_row(
            "SELECT j.job_id,j.lease_until_ms FROM jobs j JOIN meetings m USING(meeting_id)
        WHERE j.state='offered' AND j.device_id=?1 AND m.server_id=?2 AND j.lease_until_ms>?3",
            params![p.device_id, p.server_id, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (job, until) = if let Some(previous) = previous {
        previous
    } else {
        let Some(job) = winner(db, p, now)? else {
            return Ok(None);
        };
        let until = now + OFFER;
        if db.execute(
            "UPDATE jobs SET state='offered',device_id=?1,lease_until_ms=?2 WHERE job_id=?3 AND state='queued'",
            params![p.device_id, until, job],
        )? != 1
        {
            return Err(Failure::Conflict);
        }
        (job, until)
    };
    let mut item = ready(db, account, &p.device_id, Some(&p.server_id), Some(&job), now)?
        .pop()
        .ok_or(Failure::Conflict)?;
    if p.scope.is_none() {
        item.details = None;
    }
    Ok(Some((item, until)))
}
