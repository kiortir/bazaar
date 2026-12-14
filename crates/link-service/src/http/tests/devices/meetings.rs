//! Входы на двух устройствах, повтор доставки и пересмотр по позднему событию.
use super::*;
mod publication;
use crate::presence::{Event, Kind, Participant, PresenceStore};
use kiotalk_publication::meeting::{Finish, Input, Source, Start, Status as Outcome};

async fn submit(app: &Router, token: &str, keys: &Keys, cmd: Command) -> (StatusCode, Value) {
    let req = signed(keys, challenge(app, token).await, cmd);
    send(app, token, &req).await
}

#[tokio::test]
async fn disabled_transfer_refuses_direct_presence_even_for_a_registered_device() {
    use kiotalk_publication::job::{Mode, Presence};
    let (app, _, db, _) = test_app();
    seeded_session(&db, "login", now_unix());
    db.create_server(
        &StoredServer {
            id: "team".into(),
            name: "Штаб".into(),
            key: [0; 32],
            rooms: vec![],
        },
        &account("anna", "").id,
        0,
    )
    .unwrap();
    let keys = Keys::generate();
    register(&app, &keys).await;
    let request = Command::Presence(Presence {
        scope: None,
        server_id: "team".into(),
        device_id: keys.public().device_id(),
        mode: Mode::Manual,
        available: true,
        input_version: 1,
        self_test_passed: false,
        source_recording_ids: Vec::new(),
        direct: true,
    });
    assert_eq!(submit(&app, "login", &keys, request).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        db.test_connection()
            .query_row("SELECT COUNT(*) FROM direct_availability", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

pub(super) async fn two_authors() -> (Router, Arc<FakeGate>, Arc<SqliteStore>, String, Keys, Keys) {
    let (app, gate, db, _) = test_app_with_direct(true);
    seeded_session(&db, "login", now_unix());
    let anna = account("anna", "").id;
    let server = StoredServer {
        id: "team".into(),
        name: "Штаб".into(),
        key: [0; 32],
        rooms: vec![StoredRoom {
            id: "room".into(),
            name: "Комната".into(),
        }],
    };
    db.create_server(&server, &anna, 0).unwrap();
    for name in ["boris", "vera"] {
        db.create_account(
            &StoredAccount {
                id: name.into(),
                ..account(name, "")
            },
            0,
        )
        .unwrap();
        db.add_member("team", name, 0).unwrap();
    }
    db.create_session(&StoredSession {
        token_hash: session_token_hash("b"),
        account_id: "boris".into(),
        created_at: now_unix(),
        last_used: now_unix(),
    })
    .unwrap();
    let a = Keys::generate();
    let b = Keys::generate();
    register(&app, &a).await;
    let r = registration(&b, challenge(&app, "b").await);
    assert_eq!(send(&app, "b", &r).await.0, StatusCode::OK);
    (app, gate, db, anna, a, b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_start_has_one_author_and_late_evidence_unblocks_a_sealed_recording() {
    let (app, gate, db, anna, a, b) = two_authors().await;
    let now = v1::now_ms();
    let mut start = Start {
        policy_hash: None,
        server_id: "team".into(),
        room_id: "room".into(),
        room_sid: "RM".into(),
        recording_id: "one".into(),
        started_at_ms: now - 500,
    };
    assert_eq!(
        submit(&app, "login", &a, Command::Start(start.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    gate.instances.lock().unwrap().push(gate::Instance {
        name: "team-room".into(),
        sid: "RM".into(),
    });
    *gate.participants.lock().unwrap() = [anna.as_str(), "boris"]
        .into_iter()
        .map(|id| proto::ParticipantInfo {
            sid: format!("PA_{id}"),
            identity: id.into(),
            state: 2,
            ..Default::default()
        })
        .collect();
    let (status, receipt) = submit(&app, "login", &a, Command::Start(start.clone())).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(receipt["state"], "recording");
    assert_eq!(
        submit(&app, "login", &a, Command::Start(start.clone())).await.1,
        receipt
    );
    start.recording_id = "two".into();
    let (status, conflict) = submit(&app, "b", &b, Command::Start(start.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["meeting_id"], receipt["meeting_id"]);
    let mut finish = Finish {
        meeting_id: receipt["meeting_id"].as_str().unwrap().into(),
        recording_id: "one".into(),
        duration_ms: v1::now_ms() - start.started_at_ms,
        status: Outcome::Complete,
        observed_account_ids: vec![anna, "vera".into()],
        error_code: None,
    };
    assert_eq!(
        submit(&app, "b", &b, Command::Finish(finish.clone())).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, res) = submit(&app, "login", &a, Command::Finish(finish.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(res["state"], "verifying");
    let input = sample_input(&finish);
    let path = Command::Input(input.clone()).route().1;
    assert_eq!(
        call(&app, "GET", &path, None, Some("login")).await,
        (StatusCode::OK, Value::Null)
    );
    assert_eq!(
        submit(&app, "login", &a, Command::Input(input.clone())).await.0,
        StatusCode::CONFLICT
    );
    db.record_event(&Event {
        id: "EV_late".into(),
        name: "team-room".into(),
        sid: "RM".into(),
        seconds: false,
        at_ms: i64::try_from(now - 300).unwrap(),
        kind: Kind::Joined(Participant {
            account: "vera".into(),
            connection: "PA_v".into(),
        }),
    })
    .unwrap();
    let (_, res) = submit(&app, "login", &a, Command::Finish(finish.clone())).await;
    assert_eq!(res["state"], "preparing");
    check_input(&app, &a, &b, input, &db).await;
    finish.duration_ms += 1;
    assert_eq!(
        submit(&app, "login", &a, Command::Finish(finish)).await.0,
        StatusCode::CONFLICT
    );
    start.started_at_ms = v1::now_ms();
    let (status, next) = submit(&app, "b", &b, Command::Start(start.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(next["meeting_id"], receipt["meeting_id"]);
    db.record_event(&Event {
        id: "EV_room_closed".into(),
        name: "team-room".into(),
        sid: "RM".into(),
        seconds: false,
        at_ms: i64::try_from(v1::now_ms()).unwrap(),
        kind: Kind::Finished,
    })
    .unwrap();
    let (_, closed) = submit(&app, "b", &b, Command::Start(start)).await;
    assert_eq!(closed["state"], "incomplete");
    check_orphan(&app, &a, &b, closed["meeting_id"].as_str().unwrap()).await;
    publication::check_reader(&app, &a, &b, &db).await;
}

async fn restore(app: &Router, token: &str, keys: &Keys, finish: &Finish) -> StatusCode {
    let req = signed(keys, challenge(app, token).await, Command::Restore(finish.clone()));
    let (_, path) = req.command.route();
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .header("idempotency-key", &finish.recording_id)
        .body(Body::from(serde_json::to_vec(&req).unwrap()))
        .unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

async fn check_orphan(app: &Router, other: &Keys, author: &Keys, id: &str) {
    let mut finish = Finish {
        meeting_id: id.to_owned(),
        recording_id: "two".into(),
        duration_ms: 1,
        status: Outcome::Complete,
        observed_account_ids: vec!["boris".into()],
        error_code: None,
    };
    assert_eq!(
        submit(app, "b", author, Command::Restore(finish.clone())).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(restore(app, "login", other, &finish).await, StatusCode::NOT_FOUND);
    assert_eq!(restore(app, "b", author, &finish).await, StatusCode::OK);
    assert_eq!(restore(app, "b", author, &finish).await, StatusCode::OK);
    finish.duration_ms += 1;
    assert_eq!(restore(app, "b", author, &finish).await, StatusCode::CONFLICT);
}

fn sample_input(finish: &Finish) -> Input {
    Input {
        meeting_id: finish.meeting_id.clone(),
        recording_id: finish.recording_id.clone(),
        input_hash: "ab".repeat(32),
        bytes: 4096,
        tracks: 2,
        format_version: 1,
        roster_version: 1,
    }
}

async fn check_input(app: &Router, a: &Keys, b: &Keys, input: Input, db: &SqliteStore) {
    let command = Command::Input(input.clone());
    let path = command.route().1;
    assert_eq!(call(app, "GET", &path, None, Some("b")).await.0, StatusCode::NOT_FOUND);
    let (status, permit) = call(app, "GET", &path, None, Some("login")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(permit["accounts"].as_array().unwrap().len(), 3);
    assert_eq!(submit(app, "b", b, command.clone()).await.0, StatusCode::NOT_FOUND);
    for bad in [
        Input {
            input_hash: "AB".repeat(32),
            ..input.clone()
        },
        Input {
            tracks: 0,
            ..input.clone()
        },
        Input {
            format_version: 2,
            ..input.clone()
        },
    ] {
        assert_eq!(
            submit(app, "login", a, Command::Input(bad)).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let (status, job) = submit(app, "login", a, command.clone()).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["revision"], 1);
    assert!(job["job_id"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(submit(app, "login", a, command).await.1, job);
    publication::audio::check(app, a, b, &input).await;
    for changed in [
        Input {
            input_hash: "cd".repeat(32),
            ..input.clone()
        },
        Input {
            bytes: 4097,
            ..input.clone()
        },
        Input {
            roster_version: 2,
            ..input.clone()
        },
    ] {
        assert_eq!(
            submit(app, "login", a, Command::Input(changed)).await.0,
            StatusCode::CONFLICT
        );
    }
    let source = Source {
        meeting_id: input.meeting_id,
        device_id: a.public().device_id(),
        input_hash: input.input_hash,
        available: false,
    };
    assert_eq!(
        submit(app, "b", b, Command::Source(source.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(submit(app, "login", a, Command::Source(source.clone())).await.1, job);
    check_job_status(app, a, &job, "waiting_source").await;
    assert_eq!(
        submit(
            app,
            "login",
            a,
            Command::Source(Source {
                available: true,
                ..source
            })
        )
        .await
        .1,
        job
    );
    check_assignment(app, a, b, &job, db).await;
}

async fn check_job_status(app: &Router, keys: &Keys, job: &Value, expected: &str) {
    let id = job["job_id"].as_str().unwrap();
    let path = format!("/api/v1/jobs?device_id={}&status_for={id}", keys.public().device_id());
    assert_eq!(call(app, "GET", &path, None, Some("b")).await.0, StatusCode::NOT_FOUND);
    let (status, result) = call(app, "GET", &path, None, Some("login")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result, expected);
}

async fn check_assignment(app: &Router, keys: &Keys, reader: &Keys, job: &Value, db: &SqliteStore) {
    use kiotalk_publication::job::{Claim, Heartbeat, Mode, Presence, Reason, Release, Stage};
    let device_id = keys.public().device_id();
    let path = format!("/api/v1/jobs?device_id={device_id}");
    assert_eq!(call(app, "GET", &path, None, Some("b")).await.1, json!([]));
    let (status, items) = call(app, "GET", &path, None, Some("login")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(items[0]["job_id"], job["job_id"]);
    assert!(items[0].get("details").is_none());
    let (_, extended) = call(app, "GET", &format!("{path}&details=true"), None, Some("login")).await;
    assert_eq!(extended[0]["details"]["role"], "author");
    let claim = Claim {
        secondary_sources: false,
        device_id: device_id.clone(),
        job_id: job["job_id"].as_str().unwrap().into(),
        expected_revision: 1,
        expected_fence: 0,
        mode: Mode::Manual,
        input_hash: job["input_hash"].as_str().unwrap().into(),
    };
    let cmd = Command::Claim(claim.clone());
    assert_eq!(submit(app, "login", keys, cmd.clone()).await.0, StatusCode::CONFLICT);
    let presence = Presence {
        scope: None,
        server_id: "team".into(),
        device_id,
        mode: Mode::Manual,
        available: true,
        input_version: 1,
        self_test_passed: false,
        source_recording_ids: vec!["one".into()],
        direct: true,
    };
    assert_eq!(
        submit(app, "login", keys, Command::Presence(presence)).await.0,
        StatusCode::OK
    );
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let request = signed(keys, challenge(app, "login").await, cmd.clone());
        let gate = barrier.clone();
        let app = app.clone();
        tasks.push(tokio::spawn(async move {
            gate.wait().await;
            send(&app, "login", &request).await
        }));
    }
    let mut results = Vec::new();
    for task in tasks {
        results.push(task.await.unwrap());
    }
    results.sort_by_key(|r| r.0);
    assert_eq!(results[0].0, StatusCode::OK, "{results:?}");
    assert_eq!(results[1].0, StatusCode::CONFLICT);
    assert_eq!(results[0].1["fence"], 1);
    check_job_status(app, keys, job, "busy").await;
    let beat = Command::Heartbeat(Heartbeat {
        job_id: claim.job_id.clone(),
        revision: 1,
        input_hash: claim.input_hash.clone(),
        fence: 1,
        stage: Stage::Recognizing,
        done: 0,
        total: 2,
    });
    assert_eq!(submit(app, "login", keys, beat.clone()).await.0, StatusCode::OK);
    let release = Command::Release(Release {
        job_id: claim.job_id.clone(),
        revision: 1,
        input_hash: claim.input_hash.clone(),
        fence: 1,
        reason: Reason::Returned,
        retryable: true,
    });
    assert_eq!(submit(app, "login", keys, release.clone()).await.0, StatusCode::OK);
    let next = Command::Claim(Claim {
        expected_fence: 1,
        ..claim
    });
    assert_eq!(submit(app, "login", keys, next).await.1["fence"], 2);
    for stale in [beat, release, cmd] {
        assert_eq!(submit(app, "login", keys, stale).await.0, StatusCode::CONFLICT);
    }
    publication::transfer::check(app, keys, reader, job, db).await;
    publication::check(app, keys, job, db).await;
}
