//! Проверки срока полномочий на детерминированных часах.

use super::*;
mod remote;
use kiotalk_publication::job::{Claim, Heartbeat, Reason, Release, Stage};

fn setup() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    seed(&store);
    store
}

fn seed(store: &SqliteStore) {
    let db = store.lock();
    db.execute_batch(
        "
        INSERT INTO accounts VALUES ('a','anna','Анна','',0,0);
        INSERT INTO servers VALUES('s','Штаб',zeroblob(32),'a',0);
        INSERT INTO rooms VALUES('s','r','Комната');
        INSERT INTO members VALUES('s','a',0);
        INSERT INTO devices VALUES('pc','a',10,NULL,1);
        INSERT INTO device_keys VALUES('k','a','pc','sign',zeroblob(32),1,10,NULL);
        INSERT INTO meetings(meeting_id,server_id,room_id,room_sid,author_id,started_at_ms,duration_ms,state)
            VALUES('m','s','r','rm','a',10,100,'queued');
        INSERT INTO meeting_checks VALUES('m',1,10,110,'sealed','[]',NULL);
        INSERT INTO attendees VALUES('m','a','livekit',110);
        INSERT INTO recordings VALUES('rec','m','pc',10,100,'sealed',hex(zeroblob(32)));
        INSERT INTO meeting_inputs VALUES('m','rec',hex(zeroblob(32)),1,500,1,1,111);
        INSERT INTO jobs(job_id,meeting_id,recording_id,revision,input_hash,state)
            VALUES('j','m','rec',1,hex(zeroblob(32)),'queued');
        INSERT INTO sources VALUES('m','rec',hex(zeroblob(32)),'pc',1,60100);
        INSERT INTO worker_presence VALUES('s','pc','manual',60100);
    ",
    )
    .unwrap();
}

#[test]
fn snapshot_includes_work_beyond_the_first_hundred_without_reserving_any() {
    let store = setup();
    let db = store.lock();
    db.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<100)
        INSERT INTO meetings(meeting_id,server_id,room_id,room_sid,author_id,started_at_ms,duration_ms,state)
            SELECT 'm'||i,'s','r','room'||i,'a',10+i,100,'queued' FROM n;
        INSERT INTO meeting_checks SELECT meeting_id,1,started_at_ms,started_at_ms+100,'sealed','[]',NULL
            FROM meetings WHERE meeting_id<>'m';
        INSERT INTO attendees SELECT meeting_id,'a','livekit',started_at_ms+100 FROM meetings WHERE meeting_id<>'m';
        INSERT INTO recordings SELECT 'rec'||meeting_id,meeting_id,'pc',started_at_ms,100,'sealed',hex(zeroblob(32))
            FROM meetings WHERE meeting_id<>'m';
        INSERT INTO meeting_inputs SELECT meeting_id,recording_id,input_hash,1,500,1,1,300 FROM recordings WHERE meeting_id<>'m';
        INSERT INTO jobs(job_id,meeting_id,recording_id,revision,input_hash,state)
            SELECT 'j'||meeting_id,meeting_id,recording_id,1,input_hash,'queued' FROM recordings WHERE meeting_id<>'m';
        INSERT INTO sources SELECT meeting_id,recording_id,input_hash,'pc',1,60100 FROM recordings WHERE meeting_id<>'m';").unwrap();
    let snapshot = ready(&db, "a", "pc", None, None, 400).unwrap();
    assert_eq!(snapshot.len(), 101);
    assert_eq!(snapshot[0].job_id, "j");
    assert_eq!(snapshot[100].job_id, "jm100");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM jobs WHERE state='queued' AND device_id IS NULL",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        101
    );
}

#[test]
fn stopping_direct_connections_preserves_the_local_author_and_failure_is_atomic() {
    use crate::config::Rollout;
    let store = setup();
    attempt::claim(&store.lock(), "a", "pc", &claim(0), 200).unwrap();
    store
        .configure_processing(
            Rollout {
                history: true,
                claims: true,
                ..Rollout::default()
            },
            201,
        )
        .unwrap();
    attempt::heartbeat(&store.lock(), "a", "pc", &beat(Stage::Recognizing, 1), 202).unwrap();
    store
        .lock()
        .execute_batch(
            "CREATE TEMP TRIGGER interrupted BEFORE UPDATE OF ended_at_ms ON attempts
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    assert!(store.configure_processing(Rollout::default(), 203).is_err());
    let db = store.lock();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM worker_presence", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert!(attempt::heartbeat(&db, "a", "pc", &beat(Stage::Recognizing, 2), 204).is_ok());
}

#[test]
fn restart_preserves_a_live_lease_and_only_expired_attempt_can_be_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.db");
    {
        let store = SqliteStore::open(&path).unwrap();
        seed(&store);
        attempt::claim(&store.lock(), "a", "pc", &claim(0), 200).unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    store.expire_jobs(60_199).unwrap();
    let db = store.lock();
    presence(&db, "a", "pc", &availability(), 60_199).unwrap();
    assert_eq!(
        attempt::claim(&db, "a", "pc", &claim(1), 60_199),
        Err(Failure::Conflict)
    );
    expire(&db, 60_200).unwrap();
    assert!(matches!(attempt::claim(&db,"a","pc",&claim(1),60_200),Ok(Reply::Assignment(a)) if a.fence==2));
    let old = beat(Stage::Recognizing, 1);
    assert_eq!(attempt::heartbeat(&db, "a", "pc", &old, 60_201), Err(Failure::Conflict));
}

fn claim(fence: i64) -> Claim {
    Claim {
        secondary_sources: false,
        device_id: "pc".into(),
        job_id: "j".into(),
        expected_revision: 1,
        expected_fence: fence,
        mode: Mode::Manual,
        input_hash: "0".repeat(64),
    }
}
fn beat(stage: Stage, done: u32) -> Heartbeat {
    Heartbeat {
        job_id: "j".into(),
        revision: 1,
        input_hash: "0".repeat(64),
        fence: 1,
        stage,
        done,
        total: 2,
    }
}
fn availability() -> Presence {
    Presence {
        scope: None,
        server_id: "s".into(),
        device_id: "pc".into(),
        mode: Mode::Auto,
        available: true,
        input_version: 1,
        self_test_passed: false,
        source_recording_ids: vec!["rec".into()],
        direct: false,
    }
}
fn release(reason: Reason) -> Release {
    Release {
        job_id: "j".into(),
        revision: 1,
        input_hash: "0".repeat(64),
        fence: 1,
        reason,
        retryable: false,
    }
}

#[test]
fn offer_is_short_and_does_not_extend_itself() {
    let store = setup();
    let db = store.lock();
    let auto = Claim {
        mode: Mode::Auto,
        ..claim(0)
    };
    assert_eq!(attempt::claim(&db, "a", "pc", &auto, 200), Err(Failure::Conflict));
    for now in [200, 500] {
        let reply = presence(&db, "a", "pc", &availability(), now).unwrap();
        assert!(matches!(
            reply,
            Reply::Presence {
                offer: Some(_),
                offer_until_ms: Some(15_200),
                ..
            }
        ));
    }
    expire(&db, 15_200).unwrap();
    assert_eq!(attempt::claim(&db, "a", "pc", &auto, 15_200), Err(Failure::Conflict));
    assert!(matches!(
        presence(&db, "a", "pc", &availability(), 30_200).unwrap(),
        Reply::Presence { offer: Some(_), .. }
    ));
    assert!(matches!(
        attempt::claim(&db, "a", "pc", &auto, 30_201),
        Ok(Reply::Assignment(_))
    ));
}

#[test]
fn pause_is_bounded_and_expiration_needs_a_new_fence_and_live_copy() {
    let store = setup();
    let db = store.lock();
    attempt::claim(&db, "a", "pc", &claim(0), 200).unwrap();
    let pause = beat(Stage::Paused, 0);
    for now in [1000, 60_999] {
        assert_eq!(
            attempt::heartbeat(&db, "a", "pc", &pause, now),
            Ok(Reply::Progress {
                fence: 1,
                lease_until_ms: 61_000
            })
        );
    }
    assert_eq!(
        attempt::heartbeat(&db, "a", "pc", &pause, 61_000),
        Err(Failure::Conflict)
    );
    expire(&db, 61_000).unwrap();
    assert_eq!(
        db.query_row("SELECT state FROM jobs", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "waiting_source"
    );
    assert_eq!(
        attempt::claim(&db, "a", "pc", &claim(1), 61_001),
        Err(Failure::Conflict)
    );
    presence(&db, "a", "pc", &availability(), 61_002).unwrap();
    assert!(attempt::claim(&db, "a", "pc", &claim(1), 61_003).is_ok());
    assert_eq!(
        attempt::release(&db, "a", "pc", &release(Reason::Returned), 61_004),
        Err(Failure::Conflict)
    );
}

#[test]
fn stages_are_monotone_and_roster_dispute_ends_the_attempt() {
    let store = setup();
    let db = store.lock();
    attempt::claim(&db, "a", "pc", &claim(0), 200).unwrap();
    let pulse = |stage, n| attempt::heartbeat(&db, "a", "pc", &beat(stage, n), 210);
    assert!(pulse(Stage::Recognizing, 1).is_ok());
    assert_eq!(pulse(Stage::Recognizing, 0), Err(Failure::Conflict));
    assert_eq!(pulse(Stage::Publishing, 0), Err(Failure::Conflict));
    assert!(pulse(Stage::Recognizing, 2).is_ok());
    assert!(pulse(Stage::Publishing, 0).is_ok());
    assert_eq!(pulse(Stage::Recognizing, 2), Err(Failure::Conflict));
    db.execute("UPDATE meeting_checks SET reason='inconsistent'", [])
        .unwrap();
    super::super::inputs::refresh(&db, "m", 211).unwrap();
    assert_eq!(pulse(Stage::Publishing, 1), Err(Failure::Conflict));
    assert_eq!(
        db.query_row("SELECT ended_at_ms FROM attempts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        211
    );
}

#[test]
fn memory_failure_requires_self_test_and_network_backoff_is_enforced() {
    let store = setup();
    let db = store.lock();
    attempt::claim(&db, "a", "pc", &claim(0), 200).unwrap();
    attempt::release(&db, "a", "pc", &release(Reason::Memory), 205).unwrap();
    assert_eq!(ready(&db, "a", "pc", None, None, 206).unwrap().len(), 0);
    presence(
        &db,
        "a",
        "pc",
        &Presence {
            self_test_passed: true,
            ..availability()
        },
        207,
    )
    .unwrap();
    attempt::claim(&db, "a", "pc", &claim(1), 208).unwrap();
    let failure = Release {
        fence: 2,
        ..release(Reason::Network)
    };
    assert_eq!(
        attempt::release(&db, "a", "pc", &failure, 209),
        Ok(Reply::Released {
            fence: 2,
            retry_at_ms: Some(5209)
        })
    );
    assert_eq!(attempt::claim(&db, "a", "pc", &claim(2), 5208), Err(Failure::Conflict));
    assert!(attempt::claim(&db, "a", "pc", &claim(2), 5209).is_ok());
}

#[test]
fn another_team_cannot_reserve_a_second_job_and_pausing_it_does_not_cancel_the_first() {
    let store = setup();
    let db = store.lock();
    db.execute_batch(
        "INSERT INTO servers VALUES('s2','Вторая',randomblob(32),'a',0);
        INSERT INTO rooms VALUES('s2','r2','Зал');
        INSERT INTO members VALUES('s2','a',0);
        INSERT INTO meetings(meeting_id,server_id,room_id,room_sid,author_id,started_at_ms,duration_ms,state)
            VALUES('m2','s2','r2','rm2','a',10,100,'queued');
        INSERT INTO meeting_checks VALUES('m2',1,10,110,'sealed','[]',NULL);
        INSERT INTO attendees VALUES('m2','a','livekit',110);
        INSERT INTO recordings VALUES('rec2','m2','pc',10,100,'sealed',hex(zeroblob(32)));
        INSERT INTO meeting_inputs VALUES('m2','rec2',hex(zeroblob(32)),1,500,1,1,111);
        INSERT INTO jobs(job_id,meeting_id,recording_id,revision,input_hash,state)
            VALUES('j2','m2','rec2',1,hex(zeroblob(32)),'queued');
        INSERT INTO sources VALUES('m2','rec2',hex(zeroblob(32)),'pc',1,60100);",
    )
    .unwrap();
    let second = Presence {
        server_id: "s2".into(),
        source_recording_ids: vec!["rec2".into()],
        ..availability()
    };
    let offered = |p: &Presence, now| {
        matches!(
            presence(&db, "a", "pc", p, now).unwrap(),
            Reply::Presence { offer: Some(_), .. }
        )
    };
    assert!(offered(&availability(), 200));
    assert!(!offered(&second, 201));
    let auto = Claim {
        mode: Mode::Auto,
        ..claim(0)
    };
    attempt::claim(&db, "a", "pc", &auto, 202).unwrap();
    assert!(!offered(&second, 203));
    assert!(!offered(
        &Presence {
            available: false,
            ..second.clone()
        },
        204
    ));
    attempt::heartbeat(&db, "a", "pc", &beat(Stage::Recognizing, 1), 205).unwrap();
    attempt::release(&db, "a", "pc", &release(Reason::Returned), 206).unwrap();
    assert!(offered(&second, 207));
}
