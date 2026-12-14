//! У каждого устройства одна пара ключей. При отзыве идентификаторы остаются заняты.
//! Повторная регистрация того же профиля возвращает прежний статус.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use kiotalk_publication::meeting::Receipt;
use kiotalk_publication::registration::{Challenge, Command, LIFETIME_MS, PublicKeys, Registered, Signed, Status};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::SqliteStore;
use crate::{
    devices::{DeviceStore, Failure, Session},
    ident::random_session_token,
};

const LIST: &str = "SELECT d.device_id,d.version,d.confirmed_at_ms,d.revoked_at_ms,s.public_key,b.public_key
    FROM devices d
    JOIN device_keys s ON s.device_id=d.device_id AND s.purpose='sign'
    JOIN device_keys b ON b.device_id=d.device_id AND b.purpose='box'
    WHERE d.account_id=?1";

fn row(r: &Row<'_>) -> rusqlite::Result<Registered> {
    let status = match (r.get::<_, Option<i64>>(2)?, r.get::<_, Option<i64>>(3)?) {
        (_, Some(_)) => Status::Revoked,
        (Some(_), None) => Status::Active,
        _ => Status::Pending,
    };
    Ok(Registered {
        device_id: r.get(0)?,
        version: u64::from(r.get::<_, u32>(1)?),
        status,
        keys: PublicKeys {
            signing_key: STANDARD.encode(r.get::<_, Vec<u8>>(4)?),
            encryption_key: STANDARD.encode(r.get::<_, Vec<u8>>(5)?),
        },
    })
}

fn find(db: &Connection, account: &str, id: &str) -> Result<Option<Registered>, Failure> {
    Ok(db
        .query_row(&format!("{LIST} AND d.device_id=?2"), params![account, id], row)
        .optional()?)
}

fn timestamp(value: u64) -> Result<i64, Failure> {
    i64::try_from(value).map_err(|_| Failure::Rejected)
}

fn register(db: &Connection, session: &Session<'_>, keys: &PublicKeys, now: i64) -> Result<Registered, Failure> {
    let account = session.account;
    let id = keys.device_id();
    if let Some(saved) = find(db, account, &id)? {
        return if saved.keys == *keys {
            Ok(saved)
        } else {
            Err(Failure::Conflict)
        };
    }
    let checked = keys.checked(session.service, account).map_err(|_| Failure::Rejected)?;
    // Утрата всех устройств не превращает следующий вход по паролю в первый вход.
    let count: i64 = db.query_row("SELECT COUNT(*) FROM devices WHERE account_id=?1", [account], |r| {
        r.get(0)
    })?;
    let active = (count == 0).then_some(now);
    if db.execute(
        "INSERT OR IGNORE INTO devices(device_id,account_id,confirmed_at_ms,version) VALUES (?1,?2,?3,1)",
        params![id, account, active],
    )? != 1
    {
        return Err(Failure::Conflict);
    }
    for (purpose, key_id, bytes) in [
        ("sign", checked.signing_key_id(), checked.signing),
        ("box", checked.key_id(), checked.encryption),
    ] {
        if db.execute(
            "INSERT OR IGNORE INTO device_keys
            (key_id,account_id,device_id,purpose,public_key,version,confirmed_at_ms)
            VALUES (?1,?2,?3,?4,?5,1,?6)",
            params![key_id, account, id, purpose, bytes.as_slice(), active],
        )? != 1
        {
            return Err(Failure::Conflict);
        }
    }
    find(db, account, &id)?.ok_or(Failure::Storage)
}

fn revoke(db: &Connection, id: &str, now: i64) -> Result<(), Failure> {
    db.execute(
        "UPDATE devices SET revoked_at_ms=?2,version=version+1 WHERE device_id=?1",
        params![id, now],
    )?;
    db.execute(
        "UPDATE device_keys SET revoked_at_ms=?2 WHERE device_id=?1 AND revoked_at_ms IS NULL",
        params![id, now],
    )?;
    db.execute(
        "UPDATE team_workers SET revoked_at_ms=?2 WHERE device_id=?1 AND revoked_at_ms IS NULL",
        params![id, now],
    )?;
    db.execute(
        "UPDATE worker_consent SET revoked_at_ms=?2 WHERE device_id=?1 AND revoked_at_ms IS NULL",
        params![id, now],
    )?;
    db.execute(
        "UPDATE sources SET available_until_ms=?2 WHERE device_id=?1 AND available_until_ms>?2",
        params![id, now],
    )?;
    db.execute("DELETE FROM worker_presence WHERE device_id=?1", [id])?;
    db.execute(
        "UPDATE jobs SET state='queued',device_id=NULL,lease_until_ms=NULL,reason='device_revoked'
        WHERE device_id=?1 AND (state='offered' OR EXISTS(SELECT 1 FROM attempts a WHERE a.job_id=jobs.job_id
            AND a.fence=jobs.fence AND a.device_id=?1 AND a.ended_at_ms IS NULL))",
        [id],
    )?;
    db.execute(
        "UPDATE attempts SET ended_at_ms=?2,reason='device_revoked'
        WHERE device_id=?1 AND ended_at_ms IS NULL",
        params![id, now],
    )?;
    Ok(())
}

fn apply(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Registered, Failure> {
    let now = (session.now_ms)();
    let account = session.account;
    let target = match &request.command {
        Command::Register { keys } => return register(db, session, keys, timestamp(now)?),
        Command::Approve { target, .. } | Command::Revoke { target, .. } => target,
        _ => return Err(Failure::Rejected),
    };
    let now = timestamp(now)?;
    let other = find(db, account, target)?.ok_or(Failure::NotFound)?;
    match &request.command {
        Command::Approve {
            version, fingerprint, ..
        } if *version == other.version
            && other.status == Status::Pending
            && *fingerprint == other.keys.fingerprint()
            && other.device_id != request.device_id =>
        {
            db.execute(
                "UPDATE devices SET confirmed_at_ms=?2,version=version+1 WHERE device_id=?1",
                params![target, now],
            )?;
            db.execute(
                "UPDATE device_keys SET confirmed_at_ms=?2 WHERE device_id=?1 AND revoked_at_ms IS NULL",
                params![target, now],
            )?;
        }
        Command::Revoke { version, .. } if *version == other.version && other.status != Status::Revoked => {
            revoke(db, target, now)?;
        }
        _ => return Err(Failure::Conflict),
    }
    find(db, account, target)?.ok_or(Failure::Storage)
}

impl DeviceStore for SqliteStore {
    fn issue_challenge(&self, session: &Session<'_>) -> Result<Challenge, Failure> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = (session.now_ms)();
        tx.execute(
            "DELETE FROM device_challenges WHERE issued_at_ms<=?1",
            [timestamp(now.saturating_sub(LIFETIME_MS))?],
        )?;
        let count: u32 = tx.query_row(
            "SELECT COUNT(*) FROM device_challenges WHERE session_hash=?1",
            [session.token_hash.as_slice()],
            |r| r.get(0),
        )?;
        if count >= 16 {
            return Err(Failure::Limit);
        }
        let challenge = Challenge {
            id: random_session_token(),
            account_id: session.account.into(),
            service_url: session.service.into(),
            issued_at_ms: now,
        };
        if tx.execute(
            "INSERT INTO device_challenges(id,account_id,session_hash,issued_at_ms)
            SELECT ?1,account_id,token_hash,?4 FROM sessions WHERE account_id=?2 AND token_hash=?3",
            params![
                challenge.id,
                session.account,
                session.token_hash.as_slice(),
                timestamp(now)?
            ],
        )? != 1
        {
            return Err(Failure::Rejected);
        }
        tx.commit()?;
        Ok(challenge)
    }

    fn change_device(&self, session: &Session<'_>, request: &Signed) -> Result<Registered, Failure> {
        self.signed_operation(session, request, apply)
    }

    fn needs_snapshot(&self, session: &Session<'_>, request: &Signed) -> Result<bool, Failure> {
        let Command::Start(cmd) = &request.command else {
            return Ok(false);
        };
        let db = self.lock();
        // Сетевой вызов не держит транзакцию. Проверяем сессию и подпись ещё
        // раз под блокировкой перед применением самой команды.
        let allowed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM device_challenges c
            JOIN members m ON m.account_id=c.account_id JOIN rooms r ON r.server_id=m.server_id
            WHERE c.id=?1 AND c.account_id=?2 AND c.session_hash=?3 AND c.issued_at_ms=?4
            AND m.server_id=?5 AND r.id=?6)
            AND NOT EXISTS(SELECT 1 FROM recordings WHERE recording_id=?7)",
            params![
                request.challenge.id,
                session.account,
                session.token_hash.as_slice(),
                timestamp(request.challenge.issued_at_ms)?,
                cmd.server_id,
                cmd.room_id,
                cmd.recording_id
            ],
            |r| r.get(0),
        )?;
        Ok(allowed && verify(&db, session, request).is_ok())
    }

    fn meeting(&self, session: &Session<'_>, request: &Signed) -> Result<Receipt, Failure> {
        self.signed_operation(session, request, super::meetings::apply)
    }

    fn devices(&self, account: &str) -> Result<Vec<Registered>, Failure> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!("{LIST} ORDER BY d.device_id"))?;
        Ok(stmt.query_map([account], row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

fn verify(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<(), Failure> {
    let keys = match &request.command {
        Command::Register { keys } => keys.clone(),
        _ => {
            find(db, session.account, &request.device_id)?
                .filter(|d| d.status == Status::Active)
                .ok_or(Failure::Rejected)?
                .keys
        }
    };
    request
        .verify(&keys, session.service, session.account, (session.now_ms)())
        .map_err(|_| Failure::Rejected)
}

impl SqliteStore {
    pub(super) fn signed_operation<T>(
        &self,
        session: &Session<'_>,
        request: &Signed,
        operation: impl FnOnce(&Connection, &Session<'_>, &Signed) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut conn = self.lock();
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let c = &request.challenge;
        if tx.execute(
            "DELETE FROM device_challenges WHERE id=?1 AND account_id=?2 AND session_hash=?3 AND issued_at_ms=?4",
            params![
                c.id,
                session.account,
                session.token_hash.as_slice(),
                timestamp(c.issued_at_ms)?
            ],
        )? != 1
        {
            return Err(Failure::Rejected);
        }
        // Неверная подпись расходует вызов этой сессии, но не оставляет части устройства.
        let save = tx.savepoint()?;
        let result = verify(&save, session, request).and_then(|()| operation(&save, session, request));
        let valid_time = (session.now_ms)()
            .checked_sub(c.issued_at_ms)
            .is_some_and(|age| age < LIFETIME_MS);
        if valid_time && result.is_ok() {
            save.commit()?;
        } else {
            save.finish()?;
        }
        tx.commit()?;
        if !valid_time {
            return Err(Failure::Rejected);
        }
        result
    }
}
