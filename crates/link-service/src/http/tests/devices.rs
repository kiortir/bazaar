//! Привязка выполняется через настоящий HTTP-маршрут и `SQLite` в памяти.

use super::*;
use crate::devices::{DeviceStore, Failure, Session};
use kiotalk_publication::registration::{Challenge, Command, Keys, LIFETIME_MS, Registered, Signed, Status};

const SERVICE: &str = "https://talk.example.com";
const PATH: &str = "/api/v1/devices";

mod meetings;
mod workers;

async fn challenge(app: &Router, token: &str) -> Challenge {
    let (status, body) = call(app, "POST", "/api/v1/devices/challenges", None, Some(token)).await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_value(body).unwrap()
}

fn signed(keys: &Keys, challenge: Challenge, cmd: Command) -> Signed {
    let account = challenge.account_id.clone();
    keys.sign(SERVICE, &account, challenge, cmd).unwrap()
}

fn registration(keys: &Keys, challenge: Challenge) -> Signed {
    signed(keys, challenge, Command::Register { keys: keys.public() })
}

async fn send(app: &Router, token: &str, request: &Signed) -> (StatusCode, Value) {
    let (method, path) = request.command.route();
    call(
        app,
        method,
        &path,
        Some(serde_json::to_value(request).unwrap()),
        Some(token),
    )
    .await
}

async fn register(app: &Router, keys: &Keys) -> Registered {
    let request = registration(keys, challenge(app, "login").await);
    let (status, body) = send(app, "login", &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_value(body).unwrap()
}

#[tokio::test]
async fn nonce_belongs_to_one_session_and_is_consumed_exactly_once() {
    let (app, _, db, _) = test_app();
    seeded_session(&db, "login", now_unix());
    let id = account_id_of(&app, "login").await;
    db.create_session(&StoredSession {
        token_hash: session_token_hash("other"),
        account_id: id,
        created_at: now_unix(),
        last_used: now_unix(),
    })
    .unwrap();
    let keys = Keys::generate();
    let request = registration(&keys, challenge(&app, "login").await);
    assert_eq!(send(&app, "other", &request).await.0, StatusCode::FORBIDDEN);
    assert_eq!(send(&app, "login", &request).await.0, StatusCode::OK);
    assert_eq!(send(&app, "login", &request).await.0, StatusCode::FORBIDDEN);
    let mut changed = registration(&Keys::generate(), challenge(&app, "login").await);
    changed.signature = request.signature;
    assert_eq!(send(&app, "login", &changed).await.0, StatusCode::FORBIDDEN);
    let (status, items) = call(&app, "GET", PATH, None, Some("login")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(call(&app, "GET", PATH, None, None).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn second_pc_needs_fingerprint_approval_and_revocation_is_final() {
    let (app, _, db, _) = test_app();
    seeded_session(&db, "login", now_unix());
    let (a, b) = (Keys::generate(), Keys::generate());
    let active = register(&app, &a).await;
    assert_eq!(active.status, Status::Active);
    let pending = register(&app, &b).await;
    assert_eq!(pending.status, Status::Pending);
    let approve = Command::Approve {
        target: pending.device_id.clone(),
        version: 1,
        fingerprint: b.public().fingerprint(),
    };
    let self_signed = signed(&b, challenge(&app, "login").await, approve.clone());
    assert_eq!(send(&app, "login", &self_signed).await.0, StatusCode::FORBIDDEN);
    let bad = signed(
        &a,
        challenge(&app, "login").await,
        Command::Approve {
            target: pending.device_id.clone(),
            version: 1,
            fingerprint: a.public().fingerprint(),
        },
    );
    assert_eq!(send(&app, "login", &bad).await.0, StatusCode::CONFLICT);
    let request = signed(&a, challenge(&app, "login").await, approve);
    let (method, path) = request.command.route();
    assert_eq!(
        call(&app, method, &format!("{path}?x"), Some(json!(request)), Some("login"))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, result) = send(&app, "login", &request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["status"], "active");
    let revoke = signed(
        &a,
        challenge(&app, "login").await,
        Command::Revoke {
            target: pending.device_id,
            version: 2,
        },
    );
    assert_eq!(send(&app, "login", &revoke).await.1["status"], "revoked");
    assert_eq!(register(&app, &b).await.status, Status::Revoked);
    let remove_a = Command::Revoke {
        target: active.device_id,
        version: 1,
    };
    let revoked = signed(&b, challenge(&app, "login").await, remove_a.clone());
    assert_eq!(send(&app, "login", &revoked).await.0, StatusCode::FORBIDDEN);
    let last = signed(&a, challenge(&app, "login").await, remove_a);
    assert_eq!(send(&app, "login", &last).await.0, StatusCode::OK);
    assert_eq!(register(&app, &Keys::generate()).await.status, Status::Pending);
}

#[test]
fn expiry_is_exclusive_and_logout_invalidates_outstanding_challenges() {
    let (_, _, db, _) = test_app();
    seeded_session(&db, "login", now_unix());
    let id = account("anna", "").id;
    let mut session = Session {
        account: &id,
        service: SERVICE,
        token_hash: session_token_hash("login"),
        now_ms: || 1_000_000,
    };
    let a = Keys::generate();
    let req = registration(&a, db.issue_challenge(&session).unwrap());
    session.now_ms = || 1_000_000 + LIFETIME_MS;
    assert_eq!(db.change_device(&session, &req), Err(Failure::Rejected));
    let req = registration(&a, db.issue_challenge(&session).unwrap());
    session.now_ms = || 1_000_000 + LIFETIME_MS * 2 - 1;
    assert_eq!(db.change_device(&session, &req).unwrap().status, Status::Active);
    let req = registration(&Keys::generate(), db.issue_challenge(&session).unwrap());
    db.revoke_session(&session.token_hash).unwrap();
    assert_eq!(db.change_device(&session, &req), Err(Failure::Rejected));
    assert_eq!(db.devices(&id).unwrap().len(), 1);
}

#[test]
fn expiry_during_commit_rolls_back_keys_and_spends_the_nonce() {
    static STEP: AtomicUsize = AtomicUsize::new(0);
    let (_, _, db, _) = test_app();
    seeded_session(&db, "login", now_unix());
    let id = account("anna", "").id;
    let mut session = Session {
        account: &id,
        service: SERVICE,
        token_hash: session_token_hash("login"),
        now_ms: || 1_000_000,
    };
    let keys = Keys::generate();
    let request = registration(&keys, db.issue_challenge(&session).unwrap());
    session.now_ms = || {
        if STEP.fetch_add(1, Ordering::Relaxed) < 2 {
            1_000_000
        } else {
            1_000_000 + LIFETIME_MS
        }
    };
    assert_eq!(db.change_device(&session, &request), Err(Failure::Rejected));
    assert_eq!(db.devices(&id).unwrap().len(), 0);
    session.now_ms = || 1_000_000;
    assert_eq!(db.change_device(&session, &request), Err(Failure::Rejected));
    let next = registration(&keys, db.issue_challenge(&session).unwrap());
    assert_eq!(db.change_device(&session, &next).unwrap().status, Status::Active);
}

#[test]
fn simultaneous_first_registrations_never_activate_two_devices() {
    let (_, _, db, _) = test_app();
    seeded_session(&db, "login", now_unix());
    let id = account("anna", "").id;
    let session = Session {
        account: &id,
        service: SERVICE,
        token_hash: session_token_hash("login"),
        now_ms: || 1_000_000,
    };
    let requests =
        [Keys::generate(), Keys::generate()].map(|keys| registration(&keys, db.issue_challenge(&session).unwrap()));
    std::thread::scope(|scope| {
        for req in &requests {
            scope.spawn(|| db.change_device(&session, req).unwrap());
        }
    });
    let devices = db.devices(&id).unwrap();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices.iter().filter(|d| d.status == Status::Active).count(), 1);
}
