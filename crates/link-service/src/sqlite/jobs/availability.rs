//! Возможность получать задания отделена от возможности отдавать свой
//! вход. Список источников относится только к этому серверу и устройству.
use super::{Connection, Failure, Presence, params};
use kiotalk_publication::transfer::Request;

pub(super) fn replace(db: &Connection, p: &Presence, until: i64) -> Result<(), Failure> {
    let args = params![p.server_id, p.device_id];
    db.execute(
        "DELETE FROM direct_availability WHERE server_id=?1 AND device_id=?2",
        args,
    )?;
    if !p.direct {
        return Ok(());
    }
    let mut add = db.prepare(
        "INSERT INTO direct_availability(server_id,device_id,recording_id,until_ms)
        VALUES(?1,?2,?3,?4)",
    )?;
    if p.available {
        add.execute(params![p.server_id, p.device_id, "", until])?;
    }
    for id in &p.source_recording_ids {
        if id.is_empty() {
            return Err(Failure::Rejected);
        }
        add.execute(params![p.server_id, p.device_id, id, until])?;
    }
    Ok(())
}

pub(super) fn pending(
    db: &Connection,
    server: &str,
    device: &str,
    permission: Option<&str>,
    now: i64,
) -> Result<Vec<Request>, Failure> {
    let mut stmt = db.prepare(
        "SELECT meeting_id,job_id,fence,revision,input_hash,sender_id,worker_id
        FROM active_routes WHERE server_id=?1 AND sender_id=?2 AND permission_id IS ?3 AND send_until>?4
        AND lease_until_ms>?4 ORDER BY job_id LIMIT 16",
    )?;
    Ok(stmt
        .query_map(params![server, device, permission, now], |r| {
            let fence = r.get::<_, i64>(2)?;
            Ok(Request {
                purpose: kiotalk_publication::transfer::Purpose::Processing,
                meeting_id: r.get(0)?,
                job_id: r.get(1)?,
                fence: fence
                    .try_into()
                    .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(2, fence))?,
                revision: u64::from(r.get::<_, u32>(3)?),
                input_hash: r.get(4)?,
                source_device_id: r.get(5)?,
                target_device_id: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
