//! Одинаковый протокол для участника и назначенного помощника.
use super::*;

fn source() -> Presence {
    Presence {
        direct: true,
        available: false,
        mode: Mode::Manual,
        ..availability()
    }
}

fn target() -> Presence {
    Presence {
        direct: true,
        device_id: "other".into(),
        source_recording_ids: Vec::new(),
        mode: Mode::Manual,
        ..availability()
    }
}

fn setup_peer(db: &Connection, helper: bool) {
    db.execute_batch(
        "INSERT INTO accounts VALUES('b','boris','Борис','',0,0);
        INSERT INTO members VALUES('s','b',0);
        INSERT INTO devices VALUES('other','b',1,NULL,1);
        INSERT INTO device_keys VALUES('sign','b','other','sign',randomblob(32),1,1,NULL);
        INSERT INTO device_keys VALUES('box','b','other','box',randomblob(32),1,1,NULL);",
    )
    .unwrap();
    if helper {
        db.execute_batch(
            "INSERT INTO team_workers VALUES('s','b','other',1,1,NULL);
            INSERT INTO worker_consent VALUES('s','b','other',1,1,NULL);
            INSERT INTO worker_controls VALUES('s','b','other',1,1,0,1);
            INSERT INTO eligible_workers VALUES('m','s','b','other',1);",
        )
        .unwrap();
    } else {
        db.execute("INSERT INTO attendees VALUES('m','b','livekit',110)", [])
            .unwrap();
    }
    presence(db, "b", "other", &target(), 200).unwrap();
    assert!(ready(db, "b", "other", None, None, 201).unwrap().is_empty());
    presence(db, "a", "pc", &source(), 202).unwrap();
    let list = ready(db, "b", "other", None, None, 203).unwrap();
    assert_eq!(list.len(), 1);
    let json = serde_json::to_value(&list[0]).unwrap();
    assert!(json.get("meeting_id").is_none() && json.get("recording_id").is_none());
}

fn assigned_peer(db: &Connection, helper: bool) {
    setup_peer(db, helper);
    let command = Claim {
        device_id: "other".into(),
        ..claim(0)
    };
    assert!(
        matches!(attempt::claim(db,"b","other",&command,204),Ok(Reply::Assignment(v))
        if v.source_device_ids==["pc"] && v.meeting_id=="m" && v.recording_id=="rec")
    );
    assert!(
        matches!(presence(db,"a","pc",&source(),205),Ok(Reply::Presence{transfers,..})
        if transfers.len()==1 && transfers[0].target_device_id=="other" && transfers[0].fence==1)
    );
}

#[test]
fn stop_during_transfer_survives_restart_and_never_reactivates_the_old_lease() {
    use crate::config::Rollout;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("stack.db");
    let mode = Rollout {
        history: true,
        registration: true,
        claims: true,
        direct: true,
        workers: true,
        agents: false,
    };
    let stopped = Rollout {
        history: true,
        ..Rollout::default()
    };
    let pulse = beat(Stage::Transferring, 1);
    {
        let store = SqliteStore::open(&file).unwrap();
        seed(&store);
        assigned_peer(&store.lock(), true);
        attempt::heartbeat(&store.lock(), "b", "other", &pulse, 210).unwrap();
        store.configure_processing(stopped, 211).unwrap();
    }
    let store = SqliteStore::open(&file).unwrap();
    store.configure_processing(stopped, 212).unwrap();
    store.configure_processing(mode, 213).unwrap();
    let db = store.lock();
    assert!(ready(&db, "b", "other", None, None, 214).unwrap().is_empty());
    assert_eq!(
        attempt::heartbeat(&db, "b", "other", &beat(Stage::Transferring, 2), 215),
        Err(Failure::Conflict)
    );
    assert_eq!(
        db.query_row("SELECT ended_at_ms FROM attempts WHERE fence=1", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        211
    );
    presence(&db, "b", "other", &target(), 216).unwrap();
    presence(&db, "a", "pc", &source(), 217).unwrap();
    let claim = Claim {
        device_id: "other".into(),
        ..claim(1)
    };
    assert!(matches!(attempt::claim(&db,"b","other",&claim,218),Ok(Reply::Assignment(a)) if a.fence==2));
    assert_eq!(attempt::claim(&db, "b", "other", &claim, 219), Err(Failure::Conflict));
    assert_eq!(
        attempt::heartbeat(&db, "b", "other", &pulse, 220),
        Err(Failure::Conflict)
    );
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM jobs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn disabling_helpers_preserves_participants_and_blocks_previous_worker_consent() {
    use crate::config::Rollout;
    for helper in [true, false] {
        let store = setup();
        assigned_peer(&store.lock(), helper);
        let mode = Rollout {
            history: true,
            claims: true,
            direct: true,
            ..Rollout::default()
        };
        store.configure_processing(mode, 210).unwrap();
        let db = store.lock();
        let result = attempt::heartbeat(&db, "b", "other", &beat(Stage::Transferring, 1), 211);
        if helper {
            assert_eq!(result, Err(Failure::Conflict));
            presence(&db, "b", "other", &target(), 212).unwrap();
            assert!(ready(&db, "b", "other", None, None, 213).unwrap().is_empty());
            assert!(
                attempt::claim(
                    &db,
                    "b",
                    "other",
                    &Claim {
                        device_id: "other".into(),
                        ..claim(1)
                    },
                    214
                )
                .is_err()
            );
        } else {
            assert!(result.is_ok());
        }
    }
}

#[test]
fn verified_complete_transfer_outlives_source_but_not_revocation() {
    for helper in [false, true] {
        let store = setup();
        let db = store.lock();
        assigned_peer(&db, helper);
        let history: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM meeting_readers WHERE account_id='b')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(history, !helper);
        let pulse = |stage, n| attempt::heartbeat(&db, "b", "other", &beat(stage, n), 220);
        assert_eq!(pulse(Stage::Recognizing, 0), Err(Failure::Conflict));
        pulse(Stage::Transferring, 1).unwrap();
        assert_eq!(pulse(Stage::Recognizing, 0), Err(Failure::Conflict));
        pulse(Stage::Transferring, 2).unwrap();
        db.execute("UPDATE sources SET available_until_ms=0", []).unwrap();
        expire(&db, 219).unwrap();
        pulse(Stage::Recognizing, 0).unwrap();
        assert_eq!(pulse(Stage::Transferring, 2), Err(Failure::Conflict));
        pulse(Stage::Recognizing, 2).unwrap();
        pulse(Stage::Publishing, 0).unwrap();
        if helper {
            db.execute("UPDATE worker_controls SET paused=1", []).unwrap();
        } else {
            db.execute("DELETE FROM members WHERE account_id='b'", []).unwrap();
        }
        assert_eq!(pulse(Stage::Publishing, 1), Err(Failure::Conflict));
    }
}

#[test]
fn failed_pair_does_not_block_author_and_timeout_is_five_minutes() {
    let store = setup();
    let db = store.lock();
    assigned_peer(&db, false);
    attempt::release(&db, "b", "other", &release(Reason::NoDirect), 210).unwrap();
    assert_eq!(ready(&db, "a", "pc", None, None, 211).unwrap().len(), 1);
    presence(&db, "b", "other", &target(), 300_000).unwrap();
    presence(&db, "a", "pc", &source(), 300_000).unwrap();
    assert!(ready(&db, "b", "other", None, None, 300_209).unwrap().is_empty());
    assert_eq!(ready(&db, "b", "other", None, None, 300_210).unwrap().len(), 1);
}

fn poll(db: &Connection, account: &str, p: &Presence, now: i64) -> Option<Item> {
    match presence(db, account, &p.device_id, p, now).unwrap() {
        Reply::Presence { offer, .. } => offer,
        _ => None,
    }
}

#[test]
fn author_skipping_an_offer_immediately_yields_to_participant() {
    use kiotalk_publication::job::Scope;
    let store = setup();
    let db = store.lock();
    setup_peer(&db, false);
    let owner = Presence {
        direct: true,
        ..availability()
    };
    let other = Presence {
        mode: Mode::Auto,
        scope: Some(Scope {
            participant: true,
            ..Scope::default()
        }),
        ..target()
    };
    assert!(poll(&db, "a", &owner, 210).is_some());
    assert!(poll(&db, "b", &other, 15_209).is_none());
    expire(&db, 15_210).unwrap();
    assert!(poll(&db, "a", &owner, 15_210).is_none());
    assert!(poll(&db, "b", &other, 15_210).is_some());
    let take = Claim {
        device_id: "other".into(),
        mode: Mode::Auto,
        ..claim(0)
    };
    assert!(attempt::claim(&db, "b", "other", &take, 15_211).is_ok());
    assert!(attempt::claim(&db, "a", "pc", &claim(0), 15_211).is_err());
}

#[test]
fn equally_eligible_participants_rotate_by_last_assignment_then_device_id() {
    use kiotalk_publication::job::Scope;
    let store = setup();
    let db = store.lock();
    setup_peer(&db, false);
    db.execute_batch(
        "INSERT INTO devices VALUES('aa','b',1,NULL,1);
        INSERT INTO device_keys VALUES('s-aa','b','aa','sign',randomblob(32),1,1,NULL);
        INSERT INTO device_keys VALUES('b-aa','b','aa','box',randomblob(32),1,1,NULL);",
    )
    .unwrap();
    let other = Presence {
        mode: Mode::Auto,
        scope: Some(Scope {
            participant: true,
            ..Scope::default()
        }),
        ..target()
    };
    let first = Presence {
        device_id: "aa".into(),
        ..other.clone()
    };
    // Оба готовы до появления прямого пути к автору.
    poll(
        &db,
        "a",
        &Presence {
            direct: false,
            ..source()
        },
        205,
    );
    assert!(poll(&db, "b", &other, 206).is_none());
    assert!(poll(&db, "b", &first, 207).is_none());
    poll(&db, "a", &source(), 208);
    assert!(poll(&db, "b", &other, 209).is_none());
    assert!(poll(&db, "b", &first, 210).is_some());
    let take = Claim {
        device_id: "aa".into(),
        mode: Mode::Auto,
        ..claim(0)
    };
    attempt::claim(&db, "b", "aa", &take, 211).unwrap();
    attempt::release(&db, "b", "aa", &release(Reason::Returned), 212).unwrap();
    expire(&db, 15_213).unwrap();
    assert!(poll(&db, "b", &first, 15_214).is_none());
    assert!(poll(&db, "b", &other, 15_215).is_some());
}

#[test]
fn grants_are_independent_and_outside_helper_has_no_names() {
    use kiotalk_publication::job::{Role, Scope};
    let store = setup();
    let db = store.lock();
    setup_peer(&db, true);
    let mut p = Presence {
        mode: Mode::Auto,
        scope: Some(Scope {
            participant: true,
            ..Scope::default()
        }),
        ..target()
    };
    assert!(poll(&db, "b", &p, 210).is_none());
    p.scope = Some(Scope {
        helper: true,
        ..Scope::default()
    });
    let item = poll(&db, "b", &p, 211).unwrap();
    let details = item.details.unwrap();
    assert_eq!(details.role, Role::Helper);
    assert!(details.author.is_none() && details.room.is_none());
    assert_eq!((details.started_at_ms, details.duration_ms), (10, 100));
    p.scope = Some(Scope::default());
    assert!(poll(&db, "b", &p, 212).is_none());
    let take = Claim {
        device_id: "other".into(),
        mode: Mode::Auto,
        ..claim(0)
    };
    assert_eq!(attempt::claim(&db, "b", "other", &take, 213), Err(Failure::Conflict));
    p.scope = Some(Scope {
        helper: true,
        ..Scope::default()
    });
    assert!(poll(&db, "b", &p, 214).is_some());
    db.execute("UPDATE worker_controls SET paused=1", []).unwrap();
    assert_eq!(attempt::claim(&db, "b", "other", &take, 215), Err(Failure::Conflict));
}

#[test]
fn confirmed_copy_has_priority_over_another_participant_device_but_never_announces_itself() {
    use kiotalk_publication::job::Scope;
    let store = setup();
    let db = store.lock();
    setup_peer(&db, false);
    db.execute_batch(
        "INSERT INTO devices VALUES('aa','b',1,NULL,1);
        INSERT INTO device_keys VALUES('s-aa','b','aa','sign',randomblob(32),1,1,NULL);
        INSERT INTO device_keys VALUES('b-aa','b','aa','box',randomblob(32),1,1,NULL);
        INSERT INTO audio_grants VALUES('m','b','original',200,NULL);
        INSERT INTO original_permits VALUES('g','m','b','original','pc','rec',hex(randomblob(32)),1004);
        INSERT INTO original_downloads VALUES('g','d','other',60300,204);",
    )
    .unwrap();
    let holder = Presence {
        mode: Mode::Auto,
        scope: Some(Scope {
            participant: true,
            ..Scope::default()
        }),
        ..target()
    };
    let first = Presence {
        device_id: "aa".into(),
        ..holder.clone()
    };
    poll(
        &db,
        "a",
        &Presence {
            direct: false,
            ..source()
        },
        205,
    );
    assert!(poll(&db, "b", &holder, 206).is_none());
    assert!(poll(&db, "b", &first, 207).is_none());
    poll(&db, "a", &source(), 208);
    assert!(poll(&db, "b", &first, 209).is_none());
    assert!(poll(&db, "b", &holder, 210).is_some());
    assert_eq!(
        db.query_row("SELECT count(*) FROM saved_sources", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn secondary_source_is_bound_to_one_consent_and_keeps_the_meeting_author() {
    let store = setup();
    let db = store.lock();
    setup_peer(&db, true);
    db.execute_batch(
        "INSERT INTO accounts VALUES('c','clara','Клара','',0,0);
        INSERT INTO members VALUES('s','c',0);
        INSERT INTO attendees VALUES('m','c','livekit',110);
        INSERT INTO devices VALUES('copy','c',1,NULL,1);
        INSERT INTO device_keys VALUES('cs','c','copy','sign',randomblob(32),1,1,NULL);
        INSERT INTO device_keys VALUES('cb','c','copy','box',randomblob(32),1,1,NULL);
        INSERT INTO audio_grants VALUES('m','c','original',200,NULL);
        INSERT INTO original_permits VALUES('g','m','c','original','pc','rec',hex(randomblob(32)),1004);
        INSERT INTO original_downloads VALUES('g','d','copy',60300,220);
        INSERT INTO original_sources VALUES('g','permission',0);
        UPDATE sources SET available_until_ms=0;",
    )
    .unwrap();
    let list = || ready(&db, "b", "other", None, None, 300).unwrap();
    assert!(list().is_empty());
    db.execute("UPDATE original_sources SET until_ms=60100", []).unwrap();
    assert_eq!(list().len(), 1);
    db.execute("UPDATE sources SET available_until_ms=60100", []).unwrap();
    assert_eq!(list().len(), 1);
    db.execute("UPDATE sources SET available_until_ms=0", []).unwrap();
    let mut command = Claim {
        device_id: "other".into(),
        ..claim(0)
    };
    assert_eq!(attempt::claim(&db, "b", "other", &command, 301), Err(Failure::Conflict));
    command.secondary_sources = true;
    let assignment = attempt::claim(&db, "b", "other", &command, 302).unwrap();
    assert!(
        matches!(assignment,Reply::Assignment(a) if a.author_id.as_deref()==Some("a") && a.source_device_ids==["copy"])
    );
    let pending = || availability::pending(&db, "s", "copy", Some("permission"), 303).unwrap();
    assert_eq!(pending().len(), 1);
    assert!(availability::pending(&db, "s", "pc", None, 303).unwrap().is_empty());
    db.execute("DELETE FROM original_sources", []).unwrap();
    assert!(pending().is_empty());
    db.execute("INSERT INTO original_sources VALUES('g','new',60100)", [])
        .unwrap();
    assert!(
        availability::pending(&db, "s", "copy", Some("new"), 304)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM active_routes", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}
