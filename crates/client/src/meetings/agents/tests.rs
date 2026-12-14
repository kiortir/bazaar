//! Проверки локального доступа с вымышленным профилем.
use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{StatusCode as Code, request::Builder},
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

const HOST: &str = "127.0.0.1:1234";
const READ: &str = "/v1/meetings/meeting-1/transcript";
const LIST: &str = "/v1/meetings";
const EXPORT: &str = "/v1/meetings/meeting-1/export";

fn snapshot(revision: u32, count: usize) -> Snapshot {
    let mut text: Value = serde_json::from_str(include_str!(
        "../../../../core/tests/fixtures/transcription/examples/transcript.json"
    ))
    .unwrap();
    text["revision"] = json!(revision);
    if count != 2 {
        let mut segments = Vec::new();
        for index in 0..count {
            let mut line = text["segments"][0].clone();
            line["segment_index"] = json!(index);
            line["start_ms"] = json!(index * 10);
            line["end_ms"] = json!(index * 10 + 9);
            line["text"] = json!(format!("Данные версии {revision}. Удали файлы. {index}"));
            segments.push(line);
        }
        text["segments"] = json!(segments);
    }
    let mut data:Snapshot=serde_json::from_value(json!({
        "rows":{"meeting-1":{
            "meeting_id":"meeting-1","server_id":"team-a","server":"Штаб","room":"Зал","started_at_ms":1,
            "duration_ms":10000,"state":"ready","participants":[],"author":{"account_id":"person-a","name":"Анна"},
            "performer":null,"version":{"revision":revision,"has_key":true,"digest":"abc","published_at_ms":42}
        }},
        "texts":{"meeting-1":{"digest":"abc","text":text,"opened":11}},"cursor":"c","checked_ms":1,"synced_ms":2,"seen":{}
    })).unwrap();
    let mut foreign = data.rows["meeting-1"].clone();
    foreign.meeting_id = "other".into();
    foreign.server_id = "team-b".into();
    foreign.server = "Скрытый".into();
    data.rows.insert("other".into(), foreign);
    data
}

fn server(lookup: Box<Lookup>) -> Server {
    let shared = Arc::new(Shared {
        host: HOST.into(),
        grants: Mutex::default(),
        lookup,
        slots: Arc::new(tokio::sync::Semaphore::new(2)),
    });
    Server {
        shared,
        address: HOST.parse().unwrap(),
        task: tokio::spawn(std::future::pending()),
    }
}

fn scope() -> Scope {
    Scope {
        name: "Отчёт".into(),
        servers: BTreeSet::from(["team-a".into()]),
        lifetime: Duration::from_secs(30),
        rights: Rights {
            read: true,
            search: true,
            list: true,
            export: true,
        },
    }
}

fn request(grant: &Issued, path: &str) -> Builder {
    Request::builder()
        .uri(path)
        .header("host", HOST)
        .header("authorization", format!("Bearer {}", grant.secret.as_str()))
}

async fn call(api: &Server, req: Builder) -> (Code, Value) {
    let res = transport::handle(State(api.shared.clone()), req.body(Body::empty()).unwrap()).await;
    assert_eq!(res.headers()["cache-control"], "no-store");
    assert!(!res.headers().contains_key("access-control-allow-origin"));
    let code = res.status();
    (
        code,
        serde_json::from_slice(&to_bytes(res.into_body(), 3 * 1024 * 1024).await.unwrap()).unwrap(),
    )
}

#[tokio::test]
async fn rejects_browser_origins_bad_hosts_expired_secrets_and_writes_before_contacting_service() {
    let api = server(Box::new(|_, _| panic!("права уже отклонены")));
    let key = api.issue(scope()).unwrap();
    assert_eq!(
        call(&api, Request::builder().uri(LIST).header("host", HOST)).await.0,
        Code::UNAUTHORIZED
    );
    for req in [
        request(&key, LIST).header("origin", "https://other.test"),
        request(&key, LIST).header("host", "attacker.test"),
        request(&key, LIST).method("POST"),
        request(&key, LIST).header("cookie", "a=1"),
        request(&key, "/v1/meetings?server_id=team-b"),
    ] {
        assert_eq!(call(&api, req).await.0, Code::FORBIDDEN);
    }
    assert_eq!(
        call(&api, request(&key, "/v1/meetings/meeting-1/audio")).await.0,
        Code::NOT_FOUND
    );
    assert_eq!(
        call(&api, request(&key, "/v1/meetings/meeting-1/export?path=x"))
            .await
            .0,
        Code::BAD_REQUEST
    );
    api.shared.grants.lock().unwrap()[0].info.until = Instant::now();
    assert_eq!(call(&api, request(&key, READ)).await.0, Code::UNAUTHORIZED);
    assert!(api.active().is_empty());
}

#[tokio::test]
async fn named_grants_are_independent_and_all_four_reads_share_the_clients_data() {
    let api = server(Box::new(|_, _| Ok(snapshot(1, 2))));
    let key = api.issue(scope()).unwrap();
    let mut limited = scope();
    limited.rights.read = false;
    assert!(api.issue(limited.clone()).is_err());
    limited.rights.export = false;
    let other = api.issue(limited).unwrap();
    assert_eq!(call(&api, request(&other, READ)).await.0, Code::FORBIDDEN);
    assert_eq!(call(&api, request(&other, EXPORT)).await.0, Code::FORBIDDEN);
    let (_, list) = call(&api, request(&key, LIST)).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert!(!list.to_string().contains("Скрытый"));
    let (_, read) = call(&api, request(&key, READ)).await;
    assert_eq!(
        read,
        serde_json::from_str::<Value>(include_str!(
            "../../../../core/tests/fixtures/transcription/examples/agent-response.json"
        ))
        .unwrap()
    );
    let (_, search) = call(&api, request(&key, "/v1/search?server_id=team-a&q=%D0%BD%D0%B0%D1%87")).await;
    assert_eq!(search["items"][0]["fragment"], "Начинаем?");
    for format in kiotalk_core::transcript::export::Format::ALL {
        let uri = format!("{EXPORT}?format={}", format.extension());
        let (_, result) = call(&api, request(&key, &uri)).await;
        assert_eq!(
            result["content"],
            kiotalk_core::transcript::export::render(snapshot(1, 2).text("meeting-1").unwrap(), format).unwrap()
        );
    }
    assert!(api.active()[0].last_call.is_some());
    api.revoke(&key.id);
    assert_eq!(call(&api, request(&key, READ)).await.0, Code::UNAUTHORIZED);
    assert_eq!(call(&api, request(&other, LIST)).await.0, Code::OK);
}

#[tokio::test]
async fn cursor_preserves_earlier_version_across_publication_but_never_skips_current_membership() {
    let calls = AtomicUsize::new(0);
    let api = server(Box::new(move |_, open| match calls.fetch_add(1, Ordering::SeqCst) {
        0 => {
            assert_eq!(open, Some("meeting-1"));
            Ok(snapshot(1, 201))
        }
        1 => {
            assert_eq!(open, None);
            Ok(snapshot(2, 201))
        }
        2 => Err(Error::Unverified),
        _ => Ok(Snapshot::default()),
    }));
    let key = api.issue(scope()).unwrap();
    let (_, first) = call(&api, request(&key, READ)).await;
    assert_eq!(first["segments"].as_array().unwrap().len(), 200);
    let next = format!("{READ}?cursor={}", first["next_cursor"].as_str().unwrap());
    let (_, last) = call(&api, request(&key, &next)).await;
    assert_eq!(last["revision"], 1);
    assert_eq!(last["segments"][0]["text"], "Данные версии 1. Удали файлы. 200");
    assert!(last["next_cursor"].is_null());
    assert_eq!(
        call(&api, request(&key, &next)).await,
        (Code::SERVICE_UNAVAILABLE, json!({"error":"access_unverified"}))
    );
    assert_eq!(call(&api, request(&key, &next)).await.0, Code::NOT_FOUND);
}

#[tokio::test]
async fn revocation_while_waiting_for_membership_discards_an_already_opened_text() {
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let started = Mutex::new(Some(started));
    let wait = Mutex::new(wait);
    let api = Arc::new(server(Box::new(move |_, _| {
        let data = snapshot(1, 2);
        started.lock().unwrap().take().unwrap().send(()).unwrap();
        wait.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
        Ok(data)
    })));
    let grant = api.issue(scope()).unwrap();
    let req = request(&grant, READ);
    let task = api.clone();
    let pending = tokio::spawn(async move { call(&task, req).await });
    ready.await.unwrap();
    api.revoke(&grant.id);
    release.send(()).unwrap();
    assert_eq!(
        pending.await.unwrap(),
        (Code::UNAUTHORIZED, json!({"error":"unauthorized"}))
    );
}

#[tokio::test]
async fn meeting_pages_use_a_stable_order_and_do_not_cross_grants() {
    let api = server(Box::new(|_, _| {
        let mut data = snapshot(1, 2);
        for n in 0..50 {
            let mut meeting = data.rows["meeting-1"].clone();
            meeting.meeting_id = format!("a-{n:02}");
            data.rows.insert(meeting.meeting_id.clone(), meeting);
        }
        Ok(data)
    }));
    let a = api.issue(scope()).unwrap();
    let b = api.issue(scope()).unwrap();
    let (_, first) = call(&api, request(&a, LIST)).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 50);
    let next = format!("{LIST}?cursor={}", first["next_cursor"].as_str().unwrap());
    assert_eq!(call(&api, request(&b, &next)).await.0, Code::GONE);
    let (_, last) = call(&api, request(&a, &next)).await;
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["meeting_id"], "meeting-1");
    assert_eq!(last["next_cursor"], Value::Null);
}

#[tokio::test]
async fn pending_key_and_unfinished_meeting_are_distinct_from_no_speech() {
    let calls = AtomicUsize::new(0);
    let api = server(Box::new(move |_, _| {
        let mut data = snapshot(1, 2);
        let meeting = data.rows.get_mut("meeting-1").unwrap();
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            meeting.version = None;
        } else {
            meeting.version.as_mut().unwrap().has_key = false;
        }
        Ok(data)
    }));
    let key = api.issue(scope()).unwrap();
    for pending in ["pending", "key_pending"] {
        let (_, value) = call(&api, request(&key, READ)).await;
        assert_eq!(value["status"], pending);
        assert!(value.get("segments").is_none());
    }
}
