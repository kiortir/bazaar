//! Только автор выдаёт право получить оригинал. Назначение помощника
//! не участвует в проверке. Отзыв удаляет идентификатор конкретной выдачи.
use super::{Command, Connection, Failure, Session, Signed, params, time};
use kiotalk_publication::meeting::{AudioGrant, AudioPermit, Original};
use rusqlite::OptionalExtension;

fn issue(db: &Connection, grant: &AudioGrant, original: &Original, device: &str, now: i64) -> Result<(), Failure> {
    let hash = &original.wav_sha256;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')) {
        return Err(Failure::Rejected);
    }
    let size = i64::try_from(original.bytes).map_err(|_| Failure::Rejected)?;
    let allowed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM meeting_inputs i
            JOIN recordings r USING(meeting_id,recording_id,input_hash)
            JOIN meeting_checks c USING(meeting_id)
            JOIN meeting_readers u USING(meeting_id)
            WHERE i.meeting_id=?1 AND u.account_id=?2 AND r.device_id=?3 AND i.recording_id=?4
            AND c.reason IS NULL AND r.state='sealed' AND i.input_hash<>?5
            AND ?6 BETWEEN i.tracks*46 AND i.tracks*4294967302 AND ?6%2=0)",
        params![
            grant.meeting_id,
            grant.account_id,
            device,
            original.recording_id,
            hash,
            size
        ],
        |r| r.get(0),
    )?;
    if !allowed {
        return Err(Failure::Rejected);
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM active_originals WHERE meeting_id=?1 AND
        (wav_sha256<>?2 OR bytes<>?3 OR recording_id<>?4 OR source_device_id<>?5))",
        params![grant.meeting_id, hash, size, original.recording_id, device],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(Failure::Conflict);
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM active_originals WHERE meeting_id=?1 AND account_id=?2)",
        params![grant.meeting_id, grant.account_id],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    db.execute(
        "INSERT INTO audio_grants(meeting_id,account_id,kind,granted_at_ms,revoked_at_ms)
        VALUES(?1,?2,'original',?3,NULL) ON CONFLICT(meeting_id,account_id,kind)
        DO UPDATE SET granted_at_ms=excluded.granted_at_ms,revoked_at_ms=NULL",
        params![grant.meeting_id, grant.account_id, now],
    )?;
    db.execute("INSERT INTO original_permits(grant_id,meeting_id,account_id,source_device_id,recording_id,wav_sha256,bytes)
        VALUES(lower(hex(randomblob(32))),?1,?2,?3,?4,?5,?6)
        ON CONFLICT(meeting_id,account_id) DO UPDATE SET grant_id=excluded.grant_id,source_device_id=excluded.source_device_id,
        recording_id=excluded.recording_id,wav_sha256=excluded.wav_sha256,bytes=excluded.bytes",
        params![grant.meeting_id,grant.account_id,device,original.recording_id,hash,size])?;
    Ok(())
}

fn change(db: &Connection, author: &str, device: &str, grant: &AudioGrant, now: i64) -> Result<(), Failure> {
    if grant.account_id == author {
        return Err(Failure::Rejected);
    }
    if let Some(original) = &grant.original {
        return issue(db, grant, original, device, now);
    }
    db.execute(
        "UPDATE audio_grants SET revoked_at_ms=?3 WHERE meeting_id=?1 AND account_id=?2
        AND kind='original' AND revoked_at_ms IS NULL",
        params![grant.meeting_id, grant.account_id, now],
    )?;
    db.execute(
        "DELETE FROM original_permits WHERE meeting_id=?1 AND account_id=?2",
        params![grant.meeting_id, grant.account_id],
    )?;
    Ok(())
}

pub(super) fn apply(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Vec<AudioPermit>, Failure> {
    let meeting = match &request.command {
        Command::AudioGrant(grant) => &grant.meeting_id,
        Command::AudioGrants { meeting_id } => meeting_id,
        _ => return Err(Failure::Rejected),
    };
    let author: String = db
        .query_row(
            "SELECT m.author_id FROM meeting_readers u JOIN meetings m USING(meeting_id)
            WHERE u.meeting_id=?1 AND u.account_id=?2",
            params![meeting, session.account],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    if let Command::AudioGrant(grant) = &request.command {
        if author != session.account {
            return Err(Failure::Rejected);
        }
        change(db, &author, &request.device_id, grant, time(session)?)?;
    }
    let mut stmt = db.prepare(
        "SELECT grant_id,account_id,source_device_id,recording_id,wav_sha256,bytes,
        EXISTS(SELECT 1 FROM original_downloads d WHERE d.grant_id=active_originals.grant_id AND d.saved_at_ms IS NOT NULL),
        (SELECT permission_id FROM original_sources x WHERE x.grant_id=active_originals.grant_id)
        FROM active_originals WHERE meeting_id=?1 AND (author_id=?2 OR account_id=?2) ORDER BY account_id",
    )?;
    Ok(stmt
        .query_map(params![meeting, session.account], |r| {
            Ok(AudioPermit {
                source_permission: r.get(7)?,
                saved: r.get(6)?,
                grant_id: r.get(0)?,
                meeting_id: meeting.clone(),
                account_id: r.get(1)?,
                source_device_id: r.get(2)?,
                original: Original {
                    recording_id: r.get(3)?,
                    wav_sha256: r.get(4)?,
                    bytes: {
                        let n = r.get::<_, i64>(5)?;
                        u64::try_from(n).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(5, n))?
                    },
                },
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
