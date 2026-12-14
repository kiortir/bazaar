//! Меняем текущего исполнителя в тестовой БД, чтобы проверить запрет
//! сигналов до назначения и после его потери, сохраняя тот же номер попытки.
use super::*;
use kiotalk_publication::transfer::{Binding, Description, Operation, Request as Pair, Side};

fn assignment(db: &SqliteStore, job: &str, device: &str) {
    let db = db.test_connection();
    db.execute("UPDATE jobs SET device_id=?1 WHERE job_id=?2", [device, job])
        .unwrap();
    db.execute("UPDATE attempts SET device_id=?1,signing_key_id=(SELECT key_id FROM device_keys WHERE device_id=?1 AND purpose='sign')
        WHERE job_id=?2 AND fence=2",[device,job]).unwrap();
}

pub(in crate::http::tests::devices::meetings) async fn check(
    app: &Router,
    a: &Keys,
    b: &Keys,
    job: &Value,
    db: &SqliteStore,
) {
    let id = job["job_id"].as_str().unwrap();
    let meeting_id = db
        .test_connection()
        .query_row("SELECT meeting_id FROM jobs WHERE job_id=?1", [id], |r| r.get(0))
        .unwrap();
    let pair = Pair {
        purpose: kiotalk_publication::transfer::Purpose::Processing,
        job_id: id.into(),
        meeting_id,
        fence: 2,
        revision: 1,
        input_hash: job["input_hash"].as_str().unwrap().into(),
        source_device_id: a.public().device_id(),
        target_device_id: b.public().device_id(),
    };
    let command = |operation| Command::Transfer {
        request: Box::new(pair.clone()),
        operation,
    };
    let open = command(Operation::Open);
    assert_eq!(
        deliver(app, b, "b", open.clone(), vec![]).await.0,
        StatusCode::NOT_FOUND
    );
    assignment(db, id, &pair.target_device_id);
    let (status, source) = deliver(app, a, "login", open.clone(), vec![]).await;
    assert_eq!(status, StatusCode::OK, "{source}");
    let binding: Binding = serde_json::from_value(source["binding"].clone()).unwrap();
    let target = deliver(app, b, "b", open.clone(), vec![]).await.1;
    assert_eq!(target["binding"], source["binding"]);
    assert!((1..=60000).contains(&target["remaining_ms"].as_u64().unwrap()));
    let fp = vec!["AB"; 32].join(":");
    let desc = Description {
        sdp: format!(
            "v=0\r\no=- 12 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=setup:actpass\r\na=fingerprint:sha-256 {fp}\r\na=ice-ufrag:a123\r\na=ice-pwd:abcdefghijklmnopqrstuvwxyz\r\na=sctp-port:5000\r\n"
        ),
        candidates: vec![],
    };
    let signal = binding.sign(a, Side::Source, desc, None).unwrap();
    let data = serde_json::to_vec(&signal).unwrap();
    let send = command(Operation::Send {
        transfer_id: binding.transfer_id.clone(),
        body_sha256: format!("{:x}", Sha256::digest(&data)),
    });
    assert_eq!(
        deliver(app, b, "b", send.clone(), data.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        deliver(app, a, "login", send.clone(), vec![1]).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(deliver(app, a, "login", send, data).await.0, StatusCode::OK);
    let read = |after_seq| {
        command(Operation::Read {
            transfer_id: binding.transfer_id.clone(),
            after_seq,
        })
    };
    assert!(deliver(app, a, "login", read(0), vec![]).await.1["signal"].is_null());
    assert_eq!(
        deliver(app, b, "b", read(0), vec![]).await.1["signal"]["signature"],
        signal.signature
    );
    assert!(deliver(app, b, "b", read(1), vec![]).await.1["signal"].is_null());
    assignment(db, id, &pair.source_device_id);
    assert_eq!(deliver(app, b, "b", read(0), vec![]).await.0, StatusCode::NOT_FOUND);
}
