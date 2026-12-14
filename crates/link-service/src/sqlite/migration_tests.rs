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
            5
        );
        assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM meetings", [], |row| row.get::<_, i64>(0))?,
            0
        );
    }
    Ok(())
}

fn seed_v4(path: &Path) -> Result {
    seed(path)?;
    let db = Connection::open(path)?;
    db.execute_batch(super::MEETINGS_SCHEMA)?;
    db.execute_batch("PRAGMA user_version = 4")?;
    Ok(())
}

#[test]
fn partial_v4_snapshot_preserves_rows_and_updates_views_once() -> Result {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("v4.db");
    let copy = dir.path().join("copy.db");
    seed_v4(&source)?;
    let db = Connection::open(&source)?;
    db.execute_batch(include_str!("challenges.sql"))?;
    db.execute_batch(
        "INSERT INTO device_challenges VALUES ('saved','account',zeroblob(32),123);
         CREATE VIEW available_jobs AS SELECT 0 AS obsolete",
    )?;
    assert_eq!(super::backup::create(&source, &copy)?.version, 4);
    let open = || -> rusqlite::Result<i64> {
        let store = SqliteStore::open(&copy)?;
        let conn = store.lock();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?, 5);
        assert_eq!(
            conn.query_row("SELECT issued_at_ms FROM device_challenges WHERE id='saved'", [], |r| r
                .get::<_, i64>(0))?,
            123
        );
        conn.prepare("SELECT role, direct_retry FROM available_jobs")?;
        assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
        conn.query_row("PRAGMA schema_version", [], |r| r.get(0))
    };
    let migrated = open()?;
    assert_eq!(open()?, migrated, "повторный запуск не должен менять схему");
    assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?, 4);
    db.prepare("SELECT obsolete FROM available_jobs")?;
    Ok(())
}

#[test]
fn failed_view_upgrade_rolls_back_early_v4_and_can_be_retried() -> Result {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("v4.db");
    seed_v4(&path)?;
    let db = Connection::open(&path)?;
    // Ошибка при замене представлений, уже после создания новых таблиц.
    db.execute_batch("CREATE VIEW available_jobs AS SELECT 1 AS old; CREATE TABLE author_jobs (conflict TEXT)")?;
    assert!(SqliteStore::open(&path).is_err());
    assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?, 4);
    assert_eq!(
        db.query_row("SELECT old FROM available_jobs", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert!(
        !db.prepare("SELECT 1 FROM sqlite_schema WHERE name='device_challenges'")?
            .exists([])?
    );
    db.execute_batch("DROP TABLE author_jobs")?;
    let store = SqliteStore::open(&path)?;
    assert!(store.session_by_token(&[0; 32])?.is_some());
    db.prepare("SELECT role FROM available_jobs")?;
    db.prepare("SELECT id FROM device_challenges")?;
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
