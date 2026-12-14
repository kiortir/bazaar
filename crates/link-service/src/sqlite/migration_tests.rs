//! Переход предыдущей рабочей базы и откат при ошибке DDL.

use std::{error::Error, path::Path};

use rusqlite::Connection;

use super::{ACCOUNTS_SCHEMA, MEMBERS_SCHEMA, SERVERS_SCHEMA, SqliteStore};
use crate::store::Store;

type Result = std::result::Result<(), Box<dyn Error>>;

fn seed(path: &Path) -> Result {
    let db = Connection::open(path)?;
    db.execute_batch(SERVERS_SCHEMA)?;
    db.execute_batch(ACCOUNTS_SCHEMA)?;
    db.execute_batch(MEMBERS_SCHEMA)?;
    db.execute_batch(
        "
        INSERT INTO accounts VALUES ('account','anna','Анна','hash',0,100);
        INSERT INTO sessions VALUES (zeroblob(32),'account',101,102);
        INSERT INTO servers VALUES ('team','Команда',zeroblob(32),'account',100);
        INSERT INTO rooms VALUES ('team','room','Комната');
        INSERT INTO members VALUES ('team','account',100);
        PRAGMA user_version = 3;
    ",
    )?;
    Ok(())
}

#[test]
fn v3_preserves_account_session_membership_and_seconds_on_reopen() -> Result {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("v3.db");
    seed(&path)?;
    for _ in 0..2 {
        let db = SqliteStore::open(&path)?;
        assert_eq!(
            db.session_by_token(&[0; 32])?.map(|(a, t)| (a.username, t)),
            Some(("anna".into(), 102))
        );
        assert_eq!(db.members_of("team")?[0].account_id, "account");
        assert_eq!(db.creator_account_id_of("team")?.as_deref(), Some("account"));
        let conn = db.lock();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
            4
        );
        assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM meetings", [], |row| row.get::<_, i64>(0))?,
            0
        );
    }
    Ok(())
}

#[test]
fn failure_in_last_table_rolls_back_all_changes_and_can_be_retried() -> Result {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("failure.db");
    seed(&path)?;
    Connection::open(&path)?.execute_batch("CREATE TABLE idempotency (conflict TEXT)")?;
    assert!(SqliteStore::open(&path).is_err());
    let old = Connection::open(&path)?;
    assert_eq!(old.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?, 3);
    assert!(
        !old.prepare("SELECT 1 FROM sqlite_schema WHERE name IN ('devices','meetings','jobs')")?
            .exists([])?
    );
    assert_eq!(
        old.query_row("SELECT last_used FROM sessions", [], |row| row.get::<_, i64>(0))?,
        102
    );
    old.execute_batch("DROP TABLE idempotency")?;
    drop(old);
    let db = SqliteStore::open(&path)?;
    assert!(db.session_by_token(&[0; 32])?.is_some());
    Ok(())
}

#[test]
fn only_one_active_recording_per_room_and_one_assignment_per_device() -> Result {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("leases.db");
    seed(&path)?;
    let db = SqliteStore::open(&path)?;
    let conn = db.lock();
    conn.execute_batch(
        "
        INSERT INTO devices VALUES ('pc','account',1000,NULL,1);
        INSERT INTO device_keys VALUES ('sign','account','pc','sign',zeroblob(32),1,1000,NULL);
        INSERT INTO meetings (meeting_id,server_id,room_id,room_sid,author_id,started_at_ms,state)
            VALUES ('meeting','team','room','sid','account',1000,'recording');
        INSERT INTO recordings VALUES ('rec','meeting','pc',1000,4000,'sealed',hex(zeroblob(32)));
        INSERT INTO jobs (job_id,meeting_id,recording_id,revision,input_hash,state)
            VALUES ('job','meeting','rec',1,hex(zeroblob(32)),'assigned');
        INSERT INTO attempts VALUES ('job',1,'pc','sign','processing',2000,3000,NULL,NULL);
    ",
    )?;
    let start = "INSERT INTO meetings (meeting_id,server_id,room_id,room_sid,author_id,started_at_ms,state)
        VALUES ('next','team','room','sid','account',5000,'recording')";
    assert!(conn.execute(start, []).is_err());
    conn.execute(&start.replace("'sid'", "'sid2'").replace("'next'", "'reopened'"), [])?;
    conn.execute("UPDATE meetings SET state='sealed'", [])?;
    conn.execute(start, [])?;
    assert!(
        conn.execute(
            "INSERT INTO jobs (job_id,meeting_id,recording_id,revision,input_hash,state)
        VALUES ('other','meeting','rec',1,hex(zeroblob(32)),'assigned')",
            []
        )
        .is_err()
    );
    let retry = "INSERT INTO attempts VALUES ('job',2,'pc','sign','processing',4000,5000,NULL,NULL)";
    assert!(conn.execute(retry, []).is_err());
    conn.execute("UPDATE attempts SET ended_at_ms=3000", [])?;
    conn.execute(retry, [])?;
    assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}
