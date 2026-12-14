use super::{Connection, Error, create, inspect};
use crate::sqlite::{ACCOUNTS_SCHEMA, MEMBERS_SCHEMA, SERVERS_SCHEMA, SqliteStore};

#[test]
fn migration_runs_only_on_the_restored_copy_and_includes_committed_wal_pages() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("до обновления.db");
    let copy = dir.path().join("проверка.db");
    let live = Connection::open(&source).unwrap();
    live.execute_batch("PRAGMA journal_mode=WAL; PRAGMA user_version=3")
        .unwrap();
    for sql in [SERVERS_SCHEMA, ACCOUNTS_SCHEMA, MEMBERS_SCHEMA] {
        live.execute_batch(sql).unwrap();
    }
    live.execute_batch(
        "INSERT INTO servers VALUES ('s','server',zeroblob(32),NULL,1);
        INSERT INTO accounts VALUES ('a','anna','Анна','hash',0,1);
        INSERT INTO members VALUES ('s','a',1);
        BEGIN; DELETE FROM members",
    )
    .unwrap();
    let report = create(&source, &copy).unwrap();
    assert_eq!(report.version, 3);
    assert_eq!(report.rows["members"], 1);
    live.execute_batch("COMMIT").unwrap();
    assert_eq!(inspect(&live).unwrap().rows["members"], 0);
    assert_eq!(inspect(&Connection::open(&copy).unwrap()).unwrap(), report);
    let restored = SqliteStore::open(&copy).unwrap();
    let after = inspect(&restored.lock()).unwrap();
    assert_eq!(after.version, 5);
    for (table, count) in report.rows {
        assert_eq!(after.rows[&table], count);
    }
    assert_eq!(inspect(&live).unwrap().version, 3);
}

#[test]
fn invalid_sources_never_publish_a_partial_backup_or_create_a_missing_database() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let copy = dir.path().join("copy");
    assert!(create(&source, &copy).is_err());
    assert!(!source.exists());
    let db = Connection::open(&source).unwrap();
    for version in [0, 6, 5, 4] {
        db.pragma_update(None, "user_version", version).unwrap();
        assert!(matches!(create(&source, &copy), Err(Error::Schema)));
    }
    assert!(!copy.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn orphan_members_or_a_preexisting_journal_prevent_publication() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let copy = dir.path().join("copy");
    drop(SqliteStore::open(&source).unwrap());
    let db = Connection::open(&source).unwrap();
    db.execute_batch("PRAGMA foreign_keys=OFF; INSERT INTO members VALUES ('orphan','unknown',0)")
        .unwrap();
    assert!(matches!(create(&source, &copy), Err(Error::Verification)));
    assert!(!copy.exists());
    std::fs::write(dir.path().join("copy-wal"), b"existing").unwrap();
    assert!(matches!(create(&source, &copy), Err(Error::Occupied)));
    assert!(!copy.exists());
}
