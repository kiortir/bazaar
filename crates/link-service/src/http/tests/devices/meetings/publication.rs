//! Подлинные подписанные HTTP-запросы и сбой в последней операции `SQLite`.
use super::*;
pub(super) mod audio;
mod body;
pub(super) mod transfer;
use kiotalk_publication::{
    Publication, Recipients,
    job::{Heartbeat, Stage},
};
use sha2::{Digest, Sha256};

#[tokio::test]
async fn history_only_rejects_renewal_recipients_and_upload_before_applying_signed_commands() {
    use crate::config::Rollout;
    let (app, _, store, _) = test_app_with_mode(Rollout {
        history: true,
        ..Rollout::default()
    });
    seeded_session(&store, "login", now_unix());
    let keys = Keys::generate();
    register(&app, &keys).await;
    let read = deliver(&app, &keys, "login", Command::Recent, Vec::new()).await;
    assert_eq!(read, (StatusCode::OK, json!([])));
    let pulse = Command::Heartbeat(Heartbeat {
        job_id: "job".into(),
        revision: 1,
        input_hash: "f".repeat(64),
        fence: 2,
        stage: Stage::Publishing,
        done: 0,
        total: 1,
    });
    assert_eq!(submit(&app, "login", &keys, pulse).await.0, StatusCode::NOT_FOUND);
    assert_eq!(request(&app, &keys, "job", None).await.0, StatusCode::NOT_FOUND);
    let body = b"{}".to_vec();
    let upload = Command::Publish {
        job_id: "job".into(),
        command_id: "publication-1".into(),
        body_sha256: format!("{:x}", Sha256::digest(&body)),
    };
    assert_eq!(
        deliver(&app, &keys, "login", upload, body).await.0,
        StatusCode::NOT_FOUND
    );
}

async fn request(app: &Router, keys: &Keys, job: &str, body: Option<&Publication>) -> (StatusCode, Value) {
    let body = body.map(|p| serde_json::to_vec(p).unwrap()).unwrap_or_default();
    let cmd = if body.is_empty() {
        Command::Recipients {
            job_id: job.into(),
            fence: 2,
        }
    } else {
        Command::Publish {
            job_id: job.into(),
            command_id: "publication-1".into(),
            body_sha256: format!("{:x}", Sha256::digest(&body)),
        }
    };
    deliver(app, keys, "login", cmd, body).await
}

async fn deliver(app: &Router, keys: &Keys, token: &str, cmd: Command, body: Vec<u8>) -> (StatusCode, Value) {
    let (method, path) = cmd.route();
    let proof = signed(keys, challenge(app, token).await, cmd);
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("idempotency-key", "publication-1")
        .header("x-kiotalk-command", B64.encode(serde_json::to_vec(&proof).unwrap()))
        .body(Body::from(body))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

pub(super) async fn check_reader(app: &Router, author: &Keys, keys: &Keys, db: &SqliteStore) {
    let read = |command| deliver(app, keys, "b", command, Vec::new());
    let (status, recent) = read(Command::Recent).await;
    assert_eq!(status, StatusCode::OK, "{recent}");
    assert_eq!(recent.as_array().unwrap().len(), 1);
    assert_eq!(recent[0]["has_key"], true);
    let (status, page) = read(Command::History {
        cursor: None,
        limit: 50,
    })
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let item = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["meeting_id"] == recent[0]["meeting_id"])
        .unwrap();
    assert_eq!(item["version"]["has_key"], true, "{page}");
    let detail = Command::Detail {
        meeting_id: recent[0]["meeting_id"].as_str().unwrap().into(),
    };
    assert_eq!(&read(detail.clone()).await.1, item);
    let cursor = page["changes_cursor"].as_str().unwrap().to_owned();
    assert_eq!(
        read(Command::Changes {
            cursor: "invalid".into()
        })
        .await
        .0,
        StatusCode::GONE
    );
    let cmd = Command::ReadVersion {
        meeting_id: recent[0]["meeting_id"].as_str().unwrap().into(),
        revision: 1,
    };
    let (status, body) = read(cmd.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let delivery: kiotalk_publication::Delivery = serde_json::from_value(body).unwrap();
    assert_eq!(delivery.publication.boxes.len(), 1);
    let device = keys.for_team("team".into(), "boris".into());
    let text = device.open(&delivery.assignment, &delivery.publication).unwrap();
    assert_eq!(text.segments[0].text, "Начинаем?");
    let grants =
        audio::permit_after_publication(app, author, keys, &text.revision.meeting_id, &text.recording_id).await;
    assert!(db.remove_member("team", "boris").unwrap());
    assert_eq!(read(grants.clone()).await.0, StatusCode::NOT_FOUND);
    let (status, changes) = read(Command::Changes { cursor }).await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    let items = changes["items"].as_array().unwrap();
    assert!(items.iter().any(|c| c["meeting_id"] == recent[0]["meeting_id"]));
    assert!(items.iter().all(|c| c["item"].is_null()));
    assert_eq!(read(detail).await.0, StatusCode::NOT_FOUND);
    assert_eq!(read(Command::Recent).await.1, json!([]));
    assert_eq!(read(cmd).await.0, StatusCode::NOT_FOUND);
    db.add_member("team", "boris", 0).unwrap();
    assert_eq!(read(grants.clone()).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        deliver(app, author, "login", grants, vec![]).await,
        (StatusCode::OK, json!([]))
    );
}

fn publish(keys: &Keys, allowed: &Recipients) -> Publication {
    let h = &allowed.assignment.header;
    let mut text: Value = serde_json::from_slice(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../core/tests/fixtures/transcription/examples/transcript.json"
    )))
    .unwrap();
    text["server_id"] = json!(h.server_id);
    text["meeting_id"] = json!(h.meeting_id);
    text["recording_id"] = json!(h.recording_id);
    text["author_id"] = json!(allowed.assignment.author_id);
    text["performer_id"] = json!(h.performer_id);
    text["input_hash"] = json!(h.input_hash);
    keys.for_team(h.server_id.clone(), h.performer_id.clone())
        .publish(
            &allowed.assignment,
            &allowed.roster,
            &serde_json::from_value(text).unwrap(),
        )
        .unwrap()
}

fn counts(db: &SqliteStore) -> [u32; 6] {
    db.test_connection()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM transcript_versions),
        (SELECT COUNT(*) FROM key_boxes),(SELECT COUNT(*) FROM idempotency),
        (SELECT COUNT(*) FROM meetings WHERE visible_revision=1 AND state='ready'),
        (SELECT COUNT(*) FROM changes WHERE kind='published'),
        (SELECT COUNT(*) FROM attempts WHERE ended_at_ms IS NULL)",
            [],
            |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?]),
        )
        .unwrap()
}

fn verify_private_fields(db: &SqliteStore, keys: &Keys) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("database");
    let copy = dir.path().join("backup");
    db.test_connection()
        .backup("main", &path, None::<fn(rusqlite::backup::Progress)>)
        .unwrap();
    let report = crate::sqlite::backup::create(&path, &copy).unwrap();
    assert_eq!(report.rows["transcript_versions"], 1);
    assert_eq!(report.rows["key_boxes"], 2);
    let (signing, encryption) = keys.for_local_protection().split_at(32);
    for file in [path, copy] {
        let raw = std::fs::read(file).unwrap();
        for marker in ["Начинаем?".as_bytes(), signing, encryption] {
            assert!(!raw.windows(marker.len()).any(|w| w == marker));
            let encoded = B64.encode(marker);
            assert!(!raw.windows(encoded.len()).any(|w| w == encoded.as_bytes()));
        }
    }
}

pub(super) async fn check(app: &Router, keys: &Keys, job: &Value, db: &SqliteStore) {
    let id = job["job_id"].as_str().unwrap();
    assert_eq!(request(app, keys, id, None).await.1["code"], "stale_fence");
    for stage in [Stage::Recognizing, Stage::Publishing] {
        let beat = Heartbeat {
            job_id: id.into(),
            revision: 1,
            input_hash: job["input_hash"].as_str().unwrap().into(),
            fence: 2,
            stage,
            done: 1,
            total: 1,
        };
        assert_eq!(
            submit(app, "login", keys, Command::Heartbeat(beat)).await.0,
            StatusCode::OK
        );
    }
    let (status, value) = request(app, keys, id, None).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let allowed: Recipients = serde_json::from_value(value).unwrap();
    let p = publish(keys, &allowed);
    assert_eq!(p.boxes.len(), 2);
    // Между получением списка и записью в БД один из ключей отозван.
    db.test_connection()
        .execute("UPDATE devices SET revoked_at_ms=1 WHERE account_id='boris'", [])
        .unwrap();
    assert_eq!(request(app, keys, id, Some(&p)).await.1["code"], "recipients_changed");
    db.test_connection()
        .execute("UPDATE devices SET revoked_at_ms=NULL WHERE account_id='boris'", [])
        .unwrap();
    let mut bad = p.clone();
    bad.header.fence = 1;
    assert_eq!(request(app, keys, id, Some(&bad)).await.1["code"], "stale_fence");
    let mut bad = p.clone();
    bad.boxes.pop();
    assert_eq!(request(app, keys, id, Some(&bad)).await.1["code"], "recipients_changed");
    let mut bad = p.clone();
    bad.signature = "corrupt".into();
    assert_eq!(request(app, keys, id, Some(&bad)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(counts(db), [0, 0, 0, 0, 0, 1]);
    db.test_connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_last BEFORE UPDATE OF visible_revision ON meetings
        BEGIN SELECT RAISE(ABORT,'interrupt'); END;",
        )
        .unwrap();
    assert_eq!(
        request(app, keys, id, Some(&p)).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(counts(db), [0, 0, 0, 0, 0, 1]);
    db.test_connection().execute_batch("DROP TRIGGER fail_last").unwrap();
    let receipt = request(app, keys, id, Some(&p)).await;
    assert_eq!(receipt.0, StatusCode::OK, "{receipt:?}");
    assert_eq!(receipt.1["digest"], p.digest);
    assert_eq!(counts(db), [1, 2, 1, 1, 3, 0]);
    assert_eq!(request(app, keys, id, Some(&p)).await, receipt);
    assert_eq!(request(app, keys, id, Some(&bad)).await.0, StatusCode::CONFLICT);
    assert_eq!(counts(db), [1, 2, 1, 1, 3, 0]);
    verify_private_fields(db, keys);
}
