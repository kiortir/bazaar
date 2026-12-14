//! Журнал и его проекция изменяются одной транзакцией. Порядок доставки
//! входа и выхода не важен. Идентификаторы подключений ограничены экземпляром комнаты.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::SqliteStore;
use crate::presence::{Attendance, Event, Evidence, Failure, Participant, PresenceStore, Room, Snapshot, valid};

fn resolve(db: &Connection, name: &str, sid: &str) -> Result<Room, Failure> {
    if !valid(name) || !valid(sid) {
        return Err(Failure::Invalid);
    }
    // Обе части могут содержать дефис. Не угадываем границу по строке.
    let mut stmt = db.prepare("SELECT server_id,id FROM rooms WHERE server_id || '-' || id=?1 LIMIT 2")?;
    let mut rows = stmt.query([name])?;
    let row = rows.next()?.ok_or(Failure::Invalid)?;
    let room = Room {
        server: row.get(0)?,
        room: row.get(1)?,
        sid: sid.into(),
    };
    if rows.next()?.is_some() {
        return Err(Failure::Conflict);
    }
    Ok(room)
}

fn check_identity(db: &Connection, room: &Room, p: &Participant) -> Result<(), Failure> {
    if !valid(&p.connection) || !valid(&p.account) {
        return Err(Failure::Invalid);
    }
    // Состав сервера проверяется при выдаче. Запоздалый выход может прийти после исключения.
    let ok: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?5)
        AND NOT EXISTS(SELECT 1 FROM room_events WHERE server_id=?1 AND room_id=?2 AND room_sid=?3 AND connection_id=?4 AND account_id<>?5)
        AND NOT EXISTS(SELECT 1 FROM room_samples WHERE server_id=?1 AND room_id=?2 AND room_sid=?3 AND connection_id=?4 AND account_id<>?5)",
        params![room.server,room.room,room.sid,p.connection,p.account],|r|r.get(0))?;
    if !ok {
        return Err(Failure::Conflict);
    }
    Ok(())
}

fn project(db: &Connection, room: &Room, p: &Participant) -> Result<(), Failure> {
    let args = params![room.server, room.room, room.sid, p.connection];
    let mut stmt = db.prepare(
        "SELECT kind,happened_at_ms,evidence FROM room_events
        WHERE server_id=?1 AND room_id=?2 AND room_sid=?3 AND connection_id=?4",
    )?;
    let mut rows = stmt.query(args)?;
    let mut join = None;
    let mut leave = None;
    while let Some(row) = rows.next()? {
        let time: i64 = row.get(1)?;
        let seconds = row.get::<_, String>(2)? == "seconds";
        let slot = match row.get::<_, String>(0)?.as_str() {
            "joined" => &mut join,
            "left" => &mut leave,
            _ => return Err(Failure::Invalid),
        };
        if slot.replace((time, seconds)).is_some() {
            return Err(Failure::Conflict);
        }
    }
    let Some((first, coarse)) = join else {
        return Ok(());
    };
    // Храним внешние границы. Внутренние восстанавливаются по точности двух меток.
    let last = leave.map(|(at, s)| at + if s { 999 } else { 0 });
    if last.is_some_and(|at| at < first) {
        return Err(Failure::Conflict);
    }
    let precision = match (coarse, leave.is_some_and(|(_, s)| s)) {
        (true, true) => "s/s",
        (true, false) => "s/ms",
        (false, true) => "ms/s",
        (false, false) => "ms/ms",
    };
    db.execute("INSERT INTO presence_intervals(server_id,room_id,room_sid,connection_id,account_id,joined_at_ms,left_at_ms,evidence)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(server_id,room_id,room_sid,connection_id,joined_at_ms)
        DO UPDATE SET left_at_ms=excluded.left_at_ms,evidence=excluded.evidence",
        params![room.server,room.room,room.sid,p.connection,p.account,first,last,precision])?;
    Ok(())
}

impl PresenceStore for SqliteStore {
    fn record_event(&self, event: &Event) -> Result<(), Failure> {
        if !valid(&event.id) || !(1..=i64::MAX - 999).contains(&event.at_ms) {
            return Err(Failure::Invalid);
        }
        let mut db = self.lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let room = resolve(&tx, &event.name, &event.sid)?;
        let (kind, person) = event.kind.parts();
        if let Some(p) = person {
            check_identity(&tx, &room, p)?;
        }
        let precision = if event.seconds { "seconds" } else { "ms" };
        let args = params![
            event.id,
            room.server,
            room.room,
            room.sid,
            person.map(|p| &p.connection),
            person.map(|p| &p.account),
            kind,
            precision,
            event.at_ms
        ];
        let added = tx.execute("INSERT INTO room_events(event_id,server_id,room_id,room_sid,connection_id,account_id,kind,evidence,happened_at_ms)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(event_id) DO NOTHING", args)?;
        if added == 0 {
            let same: bool = tx.query_row(
                "SELECT server_id=?2 AND room_id=?3 AND room_sid=?4 AND connection_id IS ?5 AND account_id IS ?6
                AND kind=?7 AND evidence=?8 AND happened_at_ms=?9 FROM room_events WHERE event_id=?1",
                args,
                |r| r.get(0),
            )?;
            if !same {
                return Err(Failure::Conflict);
            }
        } else if let Some(p) = person {
            project(&tx, &room, p)?;
        }
        if added != 0 {
            if kind == "finished" {
                // Устойчивый конец экземпляра закрывает осиротевший слот. Если
                // автор пришлёт итог позднее, тот же recording_id всё ещё действителен.
                tx.execute(
                    "UPDATE meetings SET state='incomplete' WHERE server_id=?1 AND room_id=?2
                    AND room_sid=?3 AND state='recording'",
                    params![room.server, room.room, room.sid],
                )?;
                tx.execute(
                    "UPDATE recordings SET state='incomplete' WHERE state='recording'
                    AND meeting_id IN (SELECT meeting_id FROM meetings WHERE server_id=?1 AND room_id=?2
                    AND room_sid=?3 AND state='incomplete')",
                    params![room.server, room.room, room.sid],
                )?;
            }
            super::meetings::refresh(&tx, &room, None).map_err(|_| Failure::Storage)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn record_snapshot(&self, snapshot: &Snapshot) -> Result<(), Failure> {
        if snapshot.requested_ms <= 0 || snapshot.received_ms < snapshot.requested_ms {
            return Err(Failure::Invalid);
        }
        let mut db = self.lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let room = resolve(&tx, &snapshot.name, &snapshot.sid)?;
        for p in &snapshot.present {
            check_identity(&tx, &room, p)?;
            tx.execute(
                "INSERT INTO room_samples(server_id,room_id,room_sid,connection_id,account_id,requested_ms,received_ms)
                VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT DO NOTHING",
                params![
                    room.server,
                    room.room,
                    room.sid,
                    p.connection,
                    p.account,
                    snapshot.requested_ms,
                    snapshot.received_ms
                ],
            )?;
        }
        super::meetings::refresh(&tx, &room, Some(snapshot.requested_ms)).map_err(|_| Failure::Storage)?;
        tx.commit()?;
        Ok(())
    }

    fn attendance(&self, room: &Room, start: i64, end: i64, observed: &[String]) -> Result<Attendance, Failure> {
        let mut db = self.lock();
        let tx = db.transaction()?;
        let result = attendance(&tx, room, start, end, observed)?;
        tx.commit()?;
        Ok(result)
    }
}

pub(super) fn attendance(
    db: &Connection,
    room: &Room,
    start: i64,
    end: i64,
    observed: &[String],
) -> Result<Attendance, Failure> {
    if start <= 0 || end <= start {
        return Err(Failure::Invalid);
    }
    let args = params![room.server, room.room, room.sid];
    let mut proof = Evidence::default();
    let finished = db.query_row("SELECT happened_at_ms FROM room_events WHERE server_id=?1 AND room_id=?2 AND room_sid=?3 AND kind='finished'
        ORDER BY happened_at_ms LIMIT 1",args,|r|r.get::<_,i64>(0)).optional()?;
    if finished.is_some_and(|t| t + 999 < start) {
        return Ok(proof.conclude(observed));
    }
    let mut stmt = db.prepare(
        "SELECT account_id,joined_at_ms,left_at_ms,evidence FROM presence_intervals
        WHERE server_id=?1 AND room_id=?2 AND room_sid=?3",
    )?;
    let mut rows = stmt.query(args)?;
    while let Some(row) = rows.next()? {
        let first: i64 = row.get(1)?;
        let last: Option<i64> = row.get(2)?;
        let precision: String = row.get(3)?;
        let join = (
            first,
            if precision.starts_with("s/") {
                first + 999
            } else {
                first
            },
        );
        let leave = last.map(|t| (if precision.ends_with("/s") { t - 999 } else { t }, t));
        proof.connection(row.get(0)?, (start, end), Some(join), leave);
    }
    let mut stmt = db.prepare("SELECT e.account_id,e.happened_at_ms,e.evidence FROM room_events e
        WHERE e.server_id=?1 AND e.room_id=?2 AND e.room_sid=?3 AND e.kind='left' AND NOT EXISTS(
        SELECT 1 FROM presence_intervals p WHERE p.server_id=?1 AND p.room_id=?2 AND p.room_sid=?3 AND p.connection_id=e.connection_id)")?;
    let mut rows = stmt.query(args)?;
    while let Some(row) = rows.next()? {
        let at: i64 = row.get(1)?;
        let last = if row.get::<_, String>(2)? == "seconds" {
            at + 999
        } else {
            at
        };
        proof.connection(row.get(0)?, (start, end), None, Some((at, last)));
    }
    let mut stmt = db.prepare(
        "SELECT account_id,requested_ms,received_ms FROM room_samples WHERE server_id=?1 AND room_id=?2 AND room_sid=?3
        AND received_ms>=?4 AND requested_ms<?5",
    )?;
    let mut rows = stmt.query(params![room.server, room.room, room.sid, start, end])?;
    while let Some(row) = rows.next()? {
        proof.sample(row.get(0)?, (start, end), row.get(1)?, row.get(2)?);
    }
    Ok(proof.conclude(observed))
}
