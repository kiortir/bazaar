//! Проверка границы времени и открытой попытки на детерминированных часах.
use super::*;
use crate::store::Store;

fn setup() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .lock()
        .execute_batch(
            "
        INSERT INTO accounts VALUES ('a','anna','Анна','',0,0),('h','helper','Вера','',0,0);
        INSERT INTO servers VALUES('s','Штаб',zeroblob(32),'a',0),('other','Другой',zeroblob(32),'a',0);
        INSERT INTO rooms VALUES('s','r','Комната'),('other','r','Комната');
        INSERT INTO members VALUES('s','h',0),('s','a',0),('other','h',0),('other','a',0);
        INSERT INTO devices VALUES('pc','h',10,NULL,1),('author','a',10,NULL,1);
        INSERT INTO device_keys VALUES('sign','h','pc','sign',zeroblob(32),1,10,NULL);
        INSERT INTO team_workers VALUES('s','h','pc',1,20,NULL);
        INSERT INTO worker_consent VALUES('s','h','pc',1,30,NULL);
        INSERT INTO worker_controls VALUES('s','h','pc',1,1,0,30);
    ",
        )
        .unwrap();
    store
}

fn meeting(db: &Connection, id: &str, at: i64, policy: Option<&str>) {
    db.execute(
        "INSERT INTO meetings(meeting_id,server_id,room_id,room_sid,author_id,started_at_ms,state)
        VALUES(?1,'s','r','RM','a',?2,'preparing')",
        params![id, at],
    )
    .unwrap();
    snapshot(db, id, "s", policy, at).unwrap();
}

#[test]
fn late_pause_renewal_and_stale_disclosure_never_expand_the_snapshot() {
    let store = setup();
    let hash = store.notice("s", "a", None).unwrap().fingerprint;
    {
        let db = store.lock();
        meeting(&db, "old", 29, Some(&hash));
        meeting(&db, "simultaneous", 30, Some(&hash));
        meeting(&db, "local", 31, None);
        meeting(&db, "yes", 31, Some(&hash));
        db.execute_batch("UPDATE worker_controls SET paused=1,revision=2,changed_at_ms=32")
            .unwrap();
        meeting(&db, "paused", 33, Some(&hash));
    }
    assert!(!store.can_help("yes", "pc").unwrap());
    {
        let db = store.lock();
        db.execute_batch("UPDATE worker_controls SET paused=0,revision=3,changed_at_ms=34")
            .unwrap();
        meeting(&db, "stale", 35, Some(&hash));
        db.execute_batch("UPDATE meetings SET state='recording' WHERE meeting_id='stale'")
            .unwrap();
    }
    for id in ["old", "simultaneous", "local", "paused"] {
        assert!(!store.can_help(id, "pc").unwrap(), "{id}");
    }
    assert!(store.can_help("yes", "pc").unwrap());
    let late = store.notice("s", "a", Some("r")).unwrap();
    assert!(late.recording && late.items.is_empty());
    let req = Assignment {
        device_id: "pc".into(),
        generation: 1,
    };
    store.assign("s", "h", &req, false).unwrap();
    assert_eq!(store.assign("s", "h", &req, true).unwrap().generation, 2);
    store
        .lock()
        .execute_batch(
            "INSERT INTO worker_consent VALUES('s','h','pc',2,40,NULL);
        INSERT INTO worker_controls VALUES('s','h','pc',2,1,0,40)",
        )
        .unwrap();
    assert!(!store.can_help("yes", "pc").unwrap());
    assert_ne!(store.notice("s", "a", None).unwrap().fingerprint, hash);
}

#[test]
fn revocation_ends_the_external_attempt_and_preserves_participant_and_other_server_jobs() {
    let store = setup();
    let hash = store.notice("s", "a", None).unwrap().fingerprint;
    {
        let db = store.lock();
        meeting(&db, "external", 31, Some(&hash));
        meeting(&db, "own", 32, Some(&hash));
        db.execute_batch("
            INSERT INTO meetings(meeting_id,server_id,room_id,room_sid,author_id,started_at_ms,state)
                VALUES('another','other','r','RM','a',32,'preparing');
            INSERT INTO attendees VALUES('own','h','livekit',32);
            INSERT INTO audio_grants VALUES('own','h','original',32,NULL);
            INSERT INTO recordings SELECT meeting_id,meeting_id,'author',started_at_ms,5,'complete',hex(zeroblob(32)) FROM meetings;
            INSERT INTO jobs(job_id,meeting_id,recording_id,revision,input_hash,state,fence,device_id,lease_until_ms)
                SELECT meeting_id,meeting_id,recording_id,1,input_hash,'offered',1,'pc',80 FROM recordings;
            UPDATE jobs SET state='running' WHERE job_id='external';
            INSERT INTO attempts VALUES('external',1,'pc','sign','transfer',40,80,NULL,NULL);
        ").unwrap();
    }
    store
        .assign(
            "s",
            "h",
            &Assignment {
                device_id: "pc".into(),
                generation: 1,
            },
            false,
        )
        .unwrap();
    let state = |id: &str| {
        store
            .lock()
            .query_row("SELECT state FROM jobs WHERE job_id=?1", [id], |r| {
                r.get::<_, String>(0)
            })
            .unwrap()
    };
    assert_eq!(state("external"), "queued");
    assert_eq!(state("own"), "offered");
    assert_eq!(state("another"), "offered");
    assert!(
        store
            .lock()
            .query_row("SELECT ended_at_ms IS NOT NULL FROM attempts", [], |r| r
                .get::<_, bool>(0))
            .unwrap()
    );
    store.remove_member("s", "h").unwrap();
    store.add_member("s", "h", 50).unwrap();
    assert_eq!(state("own"), "queued");
    assert_eq!(state("another"), "offered");
    assert!(
        store
            .lock()
            .query_row("SELECT revoked_at_ms IS NOT NULL FROM audio_grants", [], |r| r
                .get::<_, bool>(0))
            .unwrap()
    );
}
