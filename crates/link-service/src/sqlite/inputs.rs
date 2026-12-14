//! В одной транзакции проверяем автора, закрепляем вход, создаём первую
//! задачу и объявляем основной источник. Срок продлевает только его владелец.

mod retry;
use super::SqliteStore;
use crate::{
    devices::{Failure, Session},
    ident::random_account_id,
    inputs::InputStore,
};
use kiotalk_publication::{
    meeting::{Input, InputPermit, Queued},
    registration::{Command, Signed},
};
use rusqlite::{Connection, OptionalExtension, params};

const SOURCE_MS: i64 = 60_000;

fn permit(db: &Connection, account: &str, meeting: &str) -> Result<Option<InputPermit>, Failure> {
    let row = db
        .query_row(
            "SELECT r.recording_id,r.device_id,m.duration_ms,m.roster_version,
         m.state IN ('preparing','queued','waiting_source') AND c.reason IS NULL
         FROM meetings m JOIN recordings r USING(meeting_id) JOIN meeting_checks c USING(meeting_id)
         JOIN members s ON s.server_id=m.server_id AND s.account_id=m.author_id
         JOIN devices d ON d.device_id=r.device_id AND d.account_id=m.author_id
         WHERE m.meeting_id=?1 AND m.author_id=?2 AND r.state='sealed' AND c.finish_hash IS NOT NULL
         AND r.duration_ms=m.duration_ms AND d.confirmed_at_ms IS NOT NULL AND d.revoked_at_ms IS NULL
         AND m.state<>'ready' AND EXISTS(SELECT 1 FROM meeting_readers x WHERE x.meeting_id=?1 AND x.account_id=?2)",
            params![meeting, account],
            |r| {
                Ok((
                    InputPermit {
                        meeting_id: meeting.into(),
                        recording_id: r.get(0)?,
                        device_id: r.get(1)?,
                        duration_ms: u64::try_from(r.get::<_, i64>(2)?).unwrap_or_default(),
                        roster_version: r.get(3)?,
                        accounts: Vec::new(),
                    },
                    r.get::<_, bool>(4)?,
                ))
            },
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    let (mut permit, ready) = row;
    if !ready || permit.duration_ms == 0 {
        return Ok(None);
    }
    let mut stmt = db.prepare("SELECT account_id FROM attendees WHERE meeting_id=?1 ORDER BY account_id")?;
    permit.accounts = stmt
        .query_map([meeting], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !permit.accounts.iter().any(|id| id == account) {
        return Ok(None);
    }
    Ok(Some(permit))
}

fn register(db: &Connection, input: &Input, permit: &InputPermit, now: i64) -> Result<(), Failure> {
    if input.recording_id != permit.recording_id || input.roster_version != permit.roster_version {
        return Err(Failure::Conflict);
    }
    let bytes = i64::try_from(input.bytes).map_err(|_| Failure::Rejected)?;
    let observed: u32 = db.query_row(
        "SELECT COUNT(DISTINCT o.value) FROM meeting_checks c,json_each(c.observed) o
        WHERE c.meeting_id=?1",
        [&input.meeting_id],
        |r| r.get(0),
    )?;
    if input.format_version != 1
        || input.tracks < observed
        || input.tracks == 0
        || input.bytes < 42 * u64::from(input.tracks)
        || input.input_hash.len() != 64
        || !input
            .input_hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Failure::Rejected);
    }
    let same = db
        .query_row(
            "SELECT input_hash=?2 AND bytes=?3 AND tracks=?4 AND format_version=?5
         FROM meeting_inputs WHERE meeting_id=?1",
            params![
                input.meeting_id,
                input.input_hash,
                bytes,
                input.tracks,
                input.format_version
            ],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    if let Some(same) = same {
        return if same { Ok(()) } else { Err(Failure::Conflict) };
    }
    if db.execute(
        "UPDATE recordings SET input_hash=?2 WHERE recording_id=?1 AND input_hash IS NULL",
        params![input.recording_id, input.input_hash],
    )? != 1
    {
        return Err(Failure::Conflict);
    }
    db.execute("INSERT INTO meeting_inputs(meeting_id,recording_id,input_hash,format_version,bytes,tracks,roster_version,registered_at_ms)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8)", params![input.meeting_id,input.recording_id,input.input_hash,input.format_version,
         bytes,input.tracks,input.roster_version,now])?;
    db.execute(
        "INSERT INTO jobs(job_id,meeting_id,recording_id,revision,input_hash,state)
        VALUES(?1,?2,?3,1,?4,'queued')",
        params![
            random_account_id(),
            input.meeting_id,
            input.recording_id,
            input.input_hash
        ],
    )?;
    Ok(())
}

fn apply(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Queued, Failure> {
    let now = i64::try_from((session.now_ms)()).map_err(|_| Failure::Rejected)?;
    if let Command::Retry(r) = &request.command {
        return retry::apply(db, session, request, r, now);
    }
    let (meeting, hash, available) = match &request.command {
        Command::Input(i) => (&i.meeting_id, &i.input_hash, true),
        Command::Source(s) if s.device_id == request.device_id => (&s.meeting_id, &s.input_hash, s.available),
        _ => return Err(Failure::Rejected),
    };
    let permit = permit(db, session.account, meeting)?.ok_or(Failure::Conflict)?;
    if request.device_id != permit.device_id {
        return Err(Failure::NotFound);
    }
    if let Command::Input(input) = &request.command {
        register(db, input, &permit, now)?;
    }
    let (job_id,revision) = db
        .query_row(
            "SELECT job_id,revision FROM jobs WHERE meeting_id=?1 AND recording_id=?2 AND input_hash=?3 ORDER BY revision DESC LIMIT 1",
            params![meeting, permit.recording_id, hash],
            |r| Ok((r.get(0)?,r.get(1)?)),
        )
        .optional()?
        .ok_or(Failure::Conflict)?;
    let until = if available {
        now.checked_add(SOURCE_MS).ok_or(Failure::Rejected)?
    } else {
        0
    };
    db.execute(
        "INSERT INTO sources(meeting_id,recording_id,input_hash,device_id,is_primary,available_until_ms)
        VALUES(?1,?2,?3,?4,1,?5) ON CONFLICT(recording_id,input_hash,device_id)
        DO UPDATE SET available_until_ms=excluded.available_until_ms",
        params![meeting, permit.recording_id, hash, request.device_id, until],
    )?;
    refresh(db, meeting, now)?;
    Ok(Queued {
        job_id,
        meeting_id: meeting.clone(),
        recording_id: permit.recording_id,
        input_hash: hash.clone(),
        revision,
    })
}

// При утрате доказательств присутствия старый номер попытки теряет силу.
// Простая недоступность источника после назначения не отменяет обработку.
pub(super) fn refresh(db: &Connection, meeting: &str, now: i64) -> Result<(), Failure> {
    db.execute(
        "UPDATE attempts SET ended_at_ms=?2,reason='roster_changed' WHERE ended_at_ms IS NULL
        AND job_id IN (SELECT j.job_id FROM jobs j JOIN meeting_checks c USING(meeting_id)
            WHERE j.meeting_id=?1 AND c.reason IS NOT NULL)",
        params![meeting, now],
    )?;
    db.execute(
        "UPDATE jobs SET state='verifying',reason='roster_changed',device_id=NULL,lease_until_ms=NULL
        WHERE meeting_id=?1 AND state IN ('offered','assigned','transferring','recognizing','publishing','paused')
        AND EXISTS(SELECT 1 FROM meeting_checks c WHERE c.meeting_id=?1 AND c.reason IS NOT NULL)",
        [meeting],
    )?;
    db.execute(
        "UPDATE jobs SET state='waiting_source',device_id=NULL,lease_until_ms=NULL
        WHERE meeting_id=?1 AND state='offered' AND NOT EXISTS(SELECT 1 FROM source_options s
            WHERE s.meeting_id=?1 AND s.input_hash=jobs.input_hash AND s.available_until_ms>?2)",
        params![meeting, now],
    )?;
    db.execute(
        "UPDATE jobs SET state=CASE
        WHEN EXISTS(SELECT 1 FROM meeting_checks c WHERE c.meeting_id=jobs.meeting_id AND c.reason IS NOT NULL)
            THEN 'verifying'
        WHEN EXISTS(SELECT 1 FROM source_options s WHERE s.meeting_id=jobs.meeting_id AND s.input_hash=jobs.input_hash
            AND s.available_until_ms>?2) THEN 'queued'
        ELSE 'waiting_source' END
        WHERE meeting_id=?1 AND state IN ('queued','verifying','waiting_source')",
        params![meeting, now],
    )?;
    db.execute(
        "UPDATE meetings SET state=CASE WHEN j.state IN ('waiting_source','verifying') THEN j.state ELSE 'queued' END FROM jobs j
        WHERE meetings.meeting_id=?1 AND j.meeting_id=meetings.meeting_id AND j.revision=coalesce(meetings.visible_revision,0)+1
        AND j.state IN ('queued','waiting_source','verifying','offered','assigned','transferring','recognizing','publishing','paused','failed')",
        [meeting],
    )?;
    Ok(())
}

impl InputStore for SqliteStore {
    fn input_permit(&self, account: &str, meeting: &str) -> Result<Option<InputPermit>, Failure> {
        let mut guard = self.lock();
        let db = guard.transaction()?;
        let result = permit(&db, account, meeting)?;
        db.commit()?;
        Ok(result)
    }
    fn input(&self, session: &Session<'_>, request: &Signed) -> Result<Queued, Failure> {
        self.signed_operation(session, request, apply)
    }
}
