//! Проверяем, в какой момент обработчик впервые читает поток.
use super::*;

#[tokio::test]
async fn result_rejects_missing_or_invalid_session_without_polling_body() {
    let (app, _, _, _) = test_app();
    for token in [None, Some("unknown")] {
        let read = Arc::new(AtomicBool::new(false));
        let flag = read.clone();
        let body = Body::new(Body::from("x").map_frame(move |frame| {
            flag.store(true, Ordering::SeqCst);
            frame
        }));
        let mut request = Request::put("/api/v1/jobs/job/result");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let reply = app.clone().oneshot(request.body(body).unwrap()).await.unwrap();
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
        assert!(!read.load(Ordering::SeqCst));
    }
}

async fn upload(app: &Router, body: Body) -> StatusCode {
    let command = Command::Publish {
        job_id: "job".into(),
        command_id: "publication-1".into(),
        body_sha256: format!("{:x}", Sha256::digest(b"{}")),
    };
    let proof = signed(&Keys::generate(), challenge(app, "login").await, command);
    let request = Request::put("/api/v1/jobs/job/result")
        .header("authorization", "Bearer login")
        .header("idempotency-key", "publication-1")
        .header("x-kiotalk-command", B64.encode(serde_json::to_vec(&proof).unwrap()))
        .body(body)
        .unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn result_keeps_route_limit_for_authenticated_uploads() {
    let (app, _, db, _) = test_app();
    seeded_session(&db, "login", now_unix());
    let body = Body::from(vec![0; 48 * 1024 * 1024 + 1]);
    assert_eq!(upload(&app, body).await, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn session_revoked_during_upload_is_rejected_before_publication() {
    let (app, _, db, _) = test_app();
    seeded_session(&db, "login", now_unix());
    let body = Body::new(Body::from("{}").map_frame(move |frame| {
        db.revoke_session(&session_token_hash("login")).unwrap();
        frame
    }));
    assert_eq!(upload(&app, body).await, StatusCode::UNAUTHORIZED);
}
