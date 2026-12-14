//! Одна и та же пара ключей на двух серверах, разные решения и версии.
use super::*;
use crate::workers::{Assignment, WorkerStore};
use kiotalk_publication::worker::{Consent, Decision};
use serde_json::json;

const ROOT: &str = "/api/v1/servers/team/workers";

async fn decide(app: &Router, keys: &Keys, choice: Decision, generation: u32, revision: u32) -> (StatusCode, Value) {
    let cmd = Command::Consent(Consent {
        server_id: "team".into(),
        device_id: keys.public().device_id(),
        generation,
        revision,
        decision: choice,
    });
    send(app, "b", &signed(keys, challenge(app, "b").await, cmd)).await
}

#[tokio::test]
async fn only_the_assigned_pc_can_accept_and_stale_commands_cannot_override_newer_decisions() {
    let (app, _, db, _, a, b) = meetings::two_authors().await;
    seed_admin(&db, "root", "Админ", ADMIN_ID);
    let admin = login_token(&app, "root", PASSWORD).await;
    let id = b.public().device_id();
    let path = format!("{ROOT}/boris");
    let body = |generation| Some(json!({"device_id":id,"generation":generation}));
    assert_eq!(
        call(&app, "GET", &path, None, Some("login")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "PUT", &path, body(0), Some("b")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "GET", ROOT, None, Some(&admin)).await.1["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(&app, "GET", &path, None, Some(&admin)).await.1["items"][0]["device_id"],
        id
    );
    assert_eq!(decide(&app, &b, Decision::Accept, 1, 0).await.0, StatusCode::CONFLICT);
    for _ in 0..2 {
        let (code, v) = call(&app, "PUT", &path, body(0), Some(&admin)).await;
        assert_eq!(code, StatusCode::OK, "{v}");
        assert_eq!(v["generation"], 1);
        assert_eq!(v["status"], "pending");
    }
    let route = format!("{PATH}/{id}/workers");
    assert_eq!(
        call(&app, "GET", &route, None, Some("b")).await.1["items"][0]["server_name"],
        "Штаб"
    );
    assert_eq!(
        call(&app, "GET", &route, None, Some("login")).await.1["items"],
        json!([])
    );
    let cmd = Command::Consent(Consent {
        server_id: "team".into(),
        device_id: id.clone(),
        generation: 1,
        revision: 0,
        decision: Decision::Accept,
    });
    let forged = signed(&a, challenge(&app, "login").await, cmd);
    assert_eq!(send(&app, "login", &forged).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&app, "GET", ROOT, None, Some("login")).await.1["items"], json!([]));
    let accepted = decide(&app, &b, Decision::Accept, 1, 0).await;
    assert_eq!(accepted.0, StatusCode::OK, "{}", accepted.1);
    assert_eq!(accepted.1["revision"], 1);
    assert_eq!(decide(&app, &b, Decision::Accept, 1, 0).await, accepted);
    assert_eq!(decide(&app, &b, Decision::Resume, 1, 0).await.0, StatusCode::CONFLICT);
    let v = call(&app, "GET", ROOT, None, Some("login")).await.1;
    let item = &v["items"][0];
    assert_eq!(item.as_object().unwrap().len(), 2);
    assert_eq!(item["computer"].as_str().unwrap().len(), 12);
    assert!(!v.to_string().contains(&id));
    assert_eq!(decide(&app, &b, Decision::Pause, 1, 1).await.1["status"], "paused");
    assert_eq!(call(&app, "GET", ROOT, None, Some("login")).await.1["items"], json!([]));
    assert_eq!(decide(&app, &b, Decision::Resume, 1, 2).await.1["status"], "active");
    assert_eq!(decide(&app, &b, Decision::Pause, 1, 1).await.0, StatusCode::CONFLICT);
    assert_eq!(
        decide(&app, &b, Decision::Withdraw, 1, 3).await.1["status"],
        "unassigned"
    );
    assert_eq!(
        call(&app, "PUT", &path, body(0), Some(&admin)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(call(&app, "PUT", &path, body(1), Some(&admin)).await.1["generation"], 2);
    assert_eq!(decide(&app, &b, Decision::Accept, 1, 0).await.0, StatusCode::CONFLICT);
    assert_eq!(
        call(&app, "DELETE", &path, body(1), Some(&admin)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&app, "DELETE", &path, body(2), Some(&admin)).await.1["status"],
        "unassigned"
    );
}

#[tokio::test]
async fn leaving_and_rejoining_does_not_revive_consent_or_change_another_team() {
    let (app, _, db, anna, _, b) = meetings::two_authors().await;
    let req = Assignment {
        device_id: b.public().device_id(),
        generation: 0,
    };
    db.create_server(
        &StoredServer {
            id: "other".into(),
            name: "Вторая".into(),
            key: [1; 32],
            rooms: vec![],
        },
        &anna,
        0,
    )
    .unwrap();
    db.add_member("other", "boris", 0).unwrap();
    for server in ["team", "other"] {
        db.assign(server, "boris", &req, true).unwrap();
    }
    assert_eq!(decide(&app, &b, Decision::Accept, 1, 0).await.0, StatusCode::OK);
    let first = db.notice("team", &anna, None).unwrap();
    assert_eq!(first.items.len(), 1);
    assert_eq!(db.notice("other", &anna, None).unwrap().items.len(), 0);
    let cmd = Command::Consent(Consent {
        server_id: "other".into(),
        device_id: req.device_id.clone(),
        generation: 1,
        revision: 0,
        decision: Decision::Accept,
    });
    assert_eq!(
        send(&app, "b", &signed(&b, challenge(&app, "b").await, cmd)).await.0,
        StatusCode::OK
    );
    let other = db.notice("other", &anna, None).unwrap();
    assert_ne!(first.items[0].computer, other.items[0].computer);
    assert!(db.remove_member("team", "boris").unwrap());
    assert_eq!(call(&app, "GET", ROOT, None, Some("b")).await.0, StatusCode::FORBIDDEN);
    db.add_member("team", "boris", 0).unwrap();
    assert_eq!(db.notice("team", &anna, None).unwrap().items.len(), 0);
    assert_eq!(db.notice("other", &anna, None).unwrap(), other);
    assert_eq!(decide(&app, &b, Decision::Accept, 1, 0).await.0, StatusCode::CONFLICT);
    let revoke = Command::Revoke {
        target: req.device_id,
        version: 1,
    };
    assert_eq!(
        send(&app, "b", &signed(&b, challenge(&app, "b").await, revoke)).await.0,
        StatusCode::OK
    );
    assert_eq!(db.notice("other", &anna, None).unwrap().items.len(), 0);
}
