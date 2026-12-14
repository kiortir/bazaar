//! Атомарная регистрация общей записи. Повтор подписывается свежим вызовом,
//! а ключом операции остаётся локальный идентификатор записи.

use kiotalk_publication::{
    meeting::{Finish, Receipt, Start, State, Status},
    registration::{Command, Signed},
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

use super::presence::attendance;
use crate::{
    devices::{Failure, Session},
    ident::random_account_id,
    presence::{Attendance, Reason, Room, valid},
};

const LIVE_MS: i64 = 10_000;

fn receipt(db: &Connection, id: &str) -> Result<Receipt, Failure> {
    let (author, state, policy) = db.query_row(
        "SELECT m.author_id,m.state,c.policy_version FROM meetings m
        JOIN meeting_checks c USING(meeting_id) WHERE m.meeting_id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?)),
    )?;
    let state = match state.as_str() {
        "recording" => State::Recording,
        "verifying" => State::Verifying,
        "preparing" => State::Preparing,
        "queued" | "waiting_source" | "ready" => State::Queued,
        "incomplete" => State::Incomplete,
        _ => return Err(Failure::Storage),
    };
    Ok(Receipt {
        meeting_id: id.into(),
        author_id: author,
        policy_version: policy.into(),
        state,
    })
}

fn start(db: &Connection, account: &str, device: &str, cmd: &Start, now: i64) -> Result<Receipt, Failure> {
    let at = i64::try_from(cmd.started_at_ms).map_err(|_| Failure::Rejected)?;
    if !valid(&cmd.recording_id) || !valid(&cmd.room_sid) || at <= 0 || at > now {
        return Err(Failure::Rejected);
    }
    let member: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM members m JOIN rooms r USING(server_id)
        WHERE m.server_id=?1 AND m.account_id=?2 AND r.id=?3)",
        params![cmd.server_id, account, cmd.room_id],
        |r| r.get(0),
    )?;
    if !member {
        return Err(Failure::NotFound);
    }
    let args = params![
        cmd.server_id,
        cmd.room_id,
        cmd.room_sid,
        account,
        at,
        device,
        cmd.recording_id
    ];
    let prior = db
        .query_row(
            "SELECT m.meeting_id, m.server_id=?1 AND m.room_id=?2 AND m.room_sid=?3 AND m.author_id=?4
        AND m.started_at_ms=?5 AND r.device_id=?6 FROM meetings m JOIN recordings r USING(meeting_id)
        WHERE r.recording_id=?7",
            args,
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()?;
    if let Some((id, same)) = prior {
        return if same { receipt(db, &id) } else { Err(Failure::Conflict) };
    }
    // Токен и лобби не бронируют слот. Для отложенной пары требуем хотя бы
    // свидетельство подключения автора именно к этому экземпляру комнаты.
    let known: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM presence_intervals WHERE server_id=?1 AND room_id=?2 AND room_sid=?3
        AND account_id=?4 AND joined_at_ms<=?5 AND (left_at_ms IS NULL OR left_at_ms>?5))
        OR EXISTS(SELECT 1 FROM room_samples WHERE server_id=?1 AND room_id=?2 AND room_sid=?3 AND account_id=?4
        AND received_ms>=?5 AND requested_ms<=?6)",
        params![cmd.server_id, cmd.room_id, cmd.room_sid, account, at, now],
        |r| r.get(0),
    )?;
    if !known {
        return Err(Failure::Rejected);
    }
    let live = now - at <= LIVE_MS
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_samples WHERE server_id=?1 AND room_id=?2
        AND room_sid=?3 AND account_id=?4 AND requested_ms>=?5 AND received_ms<=?6)",
            params![cmd.server_id, cmd.room_id, cmd.room_sid, account, at, now],
            |r| r.get::<_, bool>(0),
        )?;
    let occupied = db
        .query_row(
            "SELECT meeting_id,state FROM meetings WHERE server_id=?1 AND room_id=?2 AND room_sid=?3
         AND (state='recording' OR (started_at_ms<=?4 AND started_at_ms+duration_ms>?4))
         ORDER BY started_at_ms DESC LIMIT 1",
            params![cmd.server_id, cmd.room_id, cmd.room_sid, at],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((id, state)) = occupied {
        // Ссылку видит только участник, которого подтвердил свежий снимок звонка.
        return Err(if live && state == "recording" {
            Failure::Recording(id)
        } else {
            Failure::Conflict
        });
    }
    let id = random_account_id();
    let state = if live { "recording" } else { "verifying" };
    db.execute("INSERT INTO meetings(meeting_id,server_id,room_id,room_sid,author_id,started_at_ms,state) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![id,cmd.server_id,cmd.room_id,cmd.room_sid,account,at,state])?;
    db.execute(
        "INSERT INTO recordings(recording_id,meeting_id,device_id,started_at_ms,state) VALUES(?1,?2,?3,?4,'recording')",
        params![cmd.recording_id, id, device, at],
    )?;
    db.execute(
        "INSERT INTO meeting_checks(meeting_id,policy_version,registered_at_ms,reason) VALUES(?1,1,?2,?3)",
        params![id, now, (!live).then_some("clock_unverified")],
    )?;
    if live {
        super::workers::snapshot(db, &id, &cmd.server_id, cmd.policy_hash.as_deref(), at)?;
    }
    receipt(db, &id)
}

fn finish(db: &Connection, account: &str, device: &str, cmd: &Finish, now: i64) -> Result<Receipt, Failure> {
    let prior = db
        .query_row(
            "SELECT m.started_at_ms,c.finish_hash,c.registered_at_ms FROM meetings m
        JOIN recordings r USING(meeting_id) JOIN meeting_checks c USING(meeting_id)
        JOIN members s ON s.server_id=m.server_id AND s.account_id=m.author_id
        WHERE m.meeting_id=?1 AND m.author_id=?2 AND r.recording_id=?3 AND r.device_id=?4",
            params![cmd.meeting_id, account, cmd.recording_id, device],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?)),
        )
        .optional()?;
    let (at, existing, registered) = prior.ok_or(Failure::NotFound)?;
    let hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(cmd).map_err(|_| Failure::Rejected)?)
    );
    if let Some(old) = existing {
        return if hash == old {
            receipt(db, &cmd.meeting_id)
        } else {
            Err(Failure::Conflict)
        };
    }
    let complete = cmd.status == Status::Complete;
    if complete == cmd.error_code.is_some()
        || cmd.observed_account_ids.iter().any(|id| !valid(id))
        || (complete && (cmd.duration_ms == 0 || !cmd.observed_account_ids.iter().any(|id| id == account)))
    {
        return Err(Failure::Rejected);
    }
    let duration = i64::try_from(cmd.duration_ms).map_err(|_| Failure::Rejected)?;
    let end = at.checked_add(duration).ok_or(Failure::Rejected)?;
    let obs = serde_json::to_string(&cmd.observed_account_ids).map_err(|_| Failure::Rejected)?;
    let overlaps: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM meetings m JOIN meetings n
        ON m.server_id=n.server_id AND m.room_id=n.room_id AND m.room_sid=n.room_sid
        WHERE m.meeting_id=?1 AND n.meeting_id<>m.meeting_id AND n.started_at_ms<?2
        AND (n.state='recording' OR n.started_at_ms+n.duration_ms>m.started_at_ms))",
        params![cmd.meeting_id, end],
        |r| r.get(0),
    )?;
    let reason = if !complete {
        Some("not_sealed")
    } else if overlaps {
        Some("overlap")
    } else if end > now || registered - at > LIVE_MS {
        Some("clock_unverified")
    } else {
        None
    };
    let state = if complete { "verifying" } else { "incomplete" };
    let duration = (duration > 0).then_some(duration);
    db.execute("UPDATE meeting_checks SET finished_at_ms=?2,finish_hash=?3,observed=?4,reason=COALESCE(?5,reason) WHERE meeting_id=?1",
        params![cmd.meeting_id,now,hash,obs,reason])?;
    db.execute(
        "UPDATE meetings SET duration_ms=?2,state=?3 WHERE meeting_id=?1",
        params![cmd.meeting_id, duration, state],
    )?;
    db.execute(
        "UPDATE recordings SET duration_ms=?2,state=?3 WHERE recording_id=?1",
        params![
            cmd.recording_id,
            duration,
            if complete { "sealed" } else { "incomplete" }
        ],
    )?;
    if complete {
        reconcile(db, &cmd.meeting_id)?;
    }
    receipt(db, &cmd.meeting_id)
}

fn restore(db: &Connection, account: &str, device: &str, cmd: &Finish, now: i64) -> Result<Receipt, Failure> {
    if cmd.status != Status::Complete {
        return Err(Failure::Rejected);
    }
    // Если это не первый запрос после сбоя, возвращаем только уже принятый
    // идентичный итог. Нельзя пересобрать состав завершённой встречи.
    let old: String = db
        .query_row(
            "SELECT m.state FROM meetings m JOIN recordings r USING(meeting_id)
        JOIN meeting_readers u ON u.meeting_id=m.meeting_id AND u.account_id=m.author_id
        WHERE m.meeting_id=?1 AND m.author_id=?2 AND r.recording_id=?3 AND r.device_id=?4",
            params![cmd.meeting_id, account, cmd.recording_id, device],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    if old == "incomplete" {
        if db.execute(
            "UPDATE meeting_checks SET reason=NULL,finish_hash=NULL
            WHERE meeting_id=?1 AND ((reason='not_sealed' AND finish_hash IS NOT NULL)
                OR (reason IS NULL AND finish_hash IS NULL))
            AND NOT EXISTS(SELECT 1 FROM meeting_inputs WHERE meeting_id=?1)",
            [&cmd.meeting_id],
        )? != 1
        {
            return Err(Failure::Conflict);
        }
    } else if !db.query_row(
        "SELECT finish_hash IS NOT NULL FROM meeting_checks WHERE meeting_id=?1",
        [&cmd.meeting_id],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(Failure::Conflict);
    }
    finish(db, account, device, cmd, now)
}

pub(super) fn apply(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Receipt, Failure> {
    let now = i64::try_from((session.now_ms)()).map_err(|_| Failure::Rejected)?;
    match &request.command {
        Command::Start(cmd) => start(db, session.account, &request.device_id, cmd, now),
        Command::Finish(cmd) => finish(db, session.account, &request.device_id, cmd, now),
        Command::Restore(cmd) => restore(db, session.account, &request.device_id, cmd, now),
        _ => Err(Failure::Rejected),
    }
}

fn reconcile(db: &Connection, id: &str) -> Result<(), Failure> {
    let (room, at, end, author, observed, finished, reason) = db.query_row(
        "SELECT m.server_id,m.room_id,m.room_sid,m.started_at_ms,m.started_at_ms+m.duration_ms,
            m.author_id,c.observed,c.finished_at_ms,c.reason
         FROM meetings m JOIN meeting_checks c USING(meeting_id) WHERE m.meeting_id=?1",
        [id],
        |r| {
            let room = Room {
                server: r.get(0)?,
                room: r.get(1)?,
                sid: r.get(2)?,
            };
            Ok((
                room,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        },
    )?;
    if matches!(reason.as_deref(), Some("clock_unverified" | "overlap")) {
        return Ok(());
    }
    let observed: Vec<String> = serde_json::from_str(&observed).map_err(|_| Failure::Storage)?;
    let proof = attendance(db, &room, at, end, &observed).map_err(|_| Failure::Storage)?;
    let mut stmt = db.prepare("SELECT account_id FROM attendees WHERE meeting_id=?1")?;
    let previous = stmt
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let reason = match proof {
        Attendance::Confirmed(ref ids) if !previous.is_subset(ids) => Some("inconsistent"),
        Attendance::Confirmed(ids) if ids.contains(&author) => {
            for account in ids.difference(&previous) {
                db.execute(
                    "INSERT INTO attendees(meeting_id,account_id,evidence,confirmed_at_ms)
                    VALUES(?1,?2,'livekit',?3) ON CONFLICT DO NOTHING",
                    params![id, account, finished],
                )?;
            }
            if !previous.is_empty() && previous.len() != ids.len() {
                db.execute(
                    "UPDATE meetings SET roster_version=roster_version+1 WHERE meeting_id=?1",
                    [id],
                )?;
            }
            None
        }
        Attendance::Verifying(Reason::UncertainTime) => Some("uncertain_time"),
        Attendance::Verifying(Reason::Inconsistent) => Some("inconsistent"),
        Attendance::Verifying(Reason::NoEvidence) => Some("no_evidence"),
        _ => Some("missing_participant"),
    };
    db.execute(
        "UPDATE meetings SET state=?2 WHERE meeting_id=?1",
        params![id, if reason.is_none() { "preparing" } else { "verifying" }],
    )?;
    db.execute(
        "UPDATE meeting_checks SET reason=?2 WHERE meeting_id=?1",
        params![id, reason],
    )?;
    let now = i64::try_from(crate::store::now_ms()).map_err(|_| Failure::Storage)?;
    super::inputs::refresh(db, id, now)
}

pub(super) fn refresh(db: &Connection, room: &Room, sample_from: Option<i64>) -> Result<(), Failure> {
    let mut stmt = db.prepare(
        "SELECT m.meeting_id FROM meetings m JOIN meeting_checks c USING(meeting_id)
         WHERE server_id=?1 AND room_id=?2 AND room_sid=?3 AND state IN ('verifying','preparing','queued','waiting_source')
         AND c.finished_at_ms IS NOT NULL AND (?4 IS NULL OR m.started_at_ms+m.duration_ms>?4)",
    )?;
    let ids = stmt
        .query_map(params![room.server, room.room, room.sid, sample_from], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        reconcile(db, &id)?;
    }
    Ok(())
}
