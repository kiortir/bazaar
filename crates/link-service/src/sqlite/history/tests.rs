use super::*;
use crate::sqlite::SqliteStore;

fn setup() -> SqliteStore {
    let s = SqliteStore::open_in_memory().unwrap();
    s.lock()
        .execute_batch(
            "
    INSERT INTO accounts VALUES ('a','anna','Анна','',0,0),('b','boris','Борис','',0,0),('c','vera','Вера','',0,0);
    INSERT INTO servers VALUES('s','Штаб',zeroblob(32),'a',0);
    INSERT INTO rooms VALUES('s','r','Комната');
    INSERT INTO members VALUES('s','b',0),('s','a',0),('s','c',0);
    ",
        )
        .unwrap();
    s
}

fn insert(db: &Connection, id: &str, at: i64) {
    db.execute(
        "INSERT INTO meetings(meeting_id,server_id,room_id,room_sid,author_id,started_at_ms,duration_ms,state)
        VALUES(?1,'s','r','sid','a',?2,100,'verifying')",
        params![id, at],
    )
    .unwrap();
    db.execute("INSERT INTO attendees VALUES(?1,'b','livekit',10)", [id])
        .unwrap();
    db.execute("UPDATE meetings SET state='queued' WHERE meeting_id=?1", [id])
        .unwrap();
}

#[test]
fn pages_with_tied_times_catch_up_and_reject_foreign_cursors() {
    let store = setup();
    let db = store.lock();
    insert(&db, "x", 10);
    insert(&db, "y", 10);
    let read = || Reader::new(&db, "b", "pc").unwrap();
    let first = read().page(None, 1).unwrap();
    assert_eq!(first.items[0].meeting_id, "x");
    insert(&db, "new", 11);
    let next = read().page(first.next_cursor.as_deref(), 1).unwrap();
    assert_eq!(next.items[0].meeting_id, "y");
    assert!(next.next_cursor.is_none());
    assert_eq!(next.changes_cursor, first.changes_cursor);
    let cursor = &first.changes_cursor;
    assert_eq!(read().changes(cursor).unwrap().items[0].meeting_id, "new");
    for other in [
        Reader::new(&db, "a", "pc").unwrap(),
        Reader::new(&db, "b", "other").unwrap(),
    ] {
        assert!(matches!(other.changes(cursor), Err(Failure::CursorExpired)));
    }
    assert!(matches!(
        read().changes(&format!("{cursor}X")),
        Err(Failure::CursorExpired)
    ));
    assert!(matches!(read().page(Some(cursor), 1), Err(Failure::CursorExpired)));
    db.execute("DELETE FROM changes WHERE object_id='new'", []).unwrap();
    assert!(matches!(read().changes(cursor), Err(Failure::CursorExpired)));
}

#[test]
fn rejoining_immediately_does_not_restore_history() {
    let store = setup();
    let db = store.lock();
    let now = db
        .query_row("SELECT unixepoch()*1000", [], |r| r.get::<_, i64>(0))
        .unwrap();
    insert(&db, "old", now);
    let read = || Reader::new(&db, "b", "pc").unwrap();
    let before = read().page(None, 50).unwrap();
    assert_eq!(before.items.len(), 1);
    assert!(Reader::new(&db, "c", "pc").unwrap().detail("old").unwrap().is_none());
    db.execute_batch(
        "DELETE FROM members WHERE account_id='b';
        INSERT INTO members VALUES('s','b',unixepoch());",
    )
    .unwrap();
    let revoked = read().changes(&before.changes_cursor).unwrap();
    assert_eq!(revoked.items.len(), 1);
    assert!(revoked.items[0].item.is_none());
    assert!(read().detail("old").unwrap().is_none());
    insert(&db, "new", now + 3000);
    assert_eq!(read().page(None, 50).unwrap().items[0].meeting_id, "new");
}
