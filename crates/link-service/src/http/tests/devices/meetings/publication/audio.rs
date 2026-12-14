//! Проверяем отдельное разрешение на оригинал через подписанные запросы.
use super::*;
use kiotalk_publication::meeting::{AudioGrant, Original};
use kiotalk_publication::transfer::{Download, Operation, Purpose, Request as Pair};

fn open(pair: &Pair) -> Command {
    Command::Transfer {
        request: Box::new(pair.clone()),
        operation: Operation::Open,
    }
}

async fn begin(app: &Router, author: &Keys, reader: &Keys, permit: &Value) -> Pair {
    let cmd = Command::Download {
        meeting_id: permit["meeting_id"].as_str().unwrap().into(),
        grant_id: permit["grant_id"].as_str().unwrap().into(),
        operation: Download::Begin,
    };
    assert_eq!(submit(app, "login", author, cmd.clone()).await.0, StatusCode::NOT_FOUND);
    let (a, b) = tokio::join!(submit(app, "b", reader, cmd.clone()), submit(app, "b", reader, cmd));
    let (ok, fail) = if a.0 == StatusCode::OK { (a, b) } else { (b, a) };
    assert_eq!(ok.0, StatusCode::OK, "{ok:?}");
    assert_eq!(fail.0, StatusCode::CONFLICT);
    assert_eq!(deliver(app, author, "login", Command::Downloads, vec![]).await, ok);
    let pair: Pair = serde_json::from_value(ok.1[0].clone()).unwrap();
    let target = deliver(app, reader, "b", open(&pair), vec![]).await;
    assert_eq!(target.0, StatusCode::OK, "{target:?}");
    let source = deliver(app, author, "login", open(&pair), vec![]).await;
    assert_eq!(source.1["binding"], target.1["binding"]);
    assert!(source.1["binding"].get("job_id").is_none());
    let mut forged = pair.clone();
    forged.target_device_id = author.public().device_id();
    assert_ne!(deliver(app, reader, "b", open(&forged), vec![]).await.0, StatusCode::OK);
    forged = pair.clone();
    forged.input_hash = "09".repeat(32);
    assert_ne!(deliver(app, reader, "b", open(&forged), vec![]).await.0, StatusCode::OK);
    forged = pair.clone();
    forged.purpose = Purpose::Processing;
    assert_ne!(deliver(app, reader, "b", open(&forged), vec![]).await.0, StatusCode::OK);
    pair
}

fn saved(pair: &Pair) -> Option<Command> {
    let Purpose::Original { grant_id, download_id } = &pair.purpose else {
        return None;
    };
    Some(Command::Download {
        meeting_id: pair.meeting_id.clone(),
        grant_id: grant_id.clone(),
        operation: Download::Saved {
            download_id: download_id.clone(),
        },
    })
}

pub(super) async fn permit_after_publication(
    app: &Router,
    author: &Keys,
    reader: &Keys,
    meeting: &str,
    recording: &str,
) -> Command {
    let permit = Command::AudioGrant(AudioGrant {
        meeting_id: meeting.into(),
        account_id: "boris".into(),
        original: Some(Original {
            recording_id: recording.into(),
            wav_sha256: "ac".repeat(32),
            bytes: 123_456,
        }),
    });
    let (status, list) = submit(app, "login", author, permit).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 1);
    let read = Command::AudioGrants {
        meeting_id: meeting.into(),
    };
    assert_eq!(deliver(app, reader, "b", read.clone(), vec![]).await.1, list);
    read
}

pub(in crate::http::tests::devices::meetings) async fn check(
    app: &Router,
    author: &Keys,
    reader: &Keys,
    input: &Input,
) {
    let list = Command::AudioGrants {
        meeting_id: input.meeting_id.clone(),
    };
    let change = |account: &str, hash: Option<String>| {
        Command::AudioGrant(AudioGrant {
            meeting_id: input.meeting_id.clone(),
            account_id: account.into(),
            original: hash.map(|wav_sha256| Original {
                recording_id: input.recording_id.clone(),
                wav_sha256,
                bytes: 123_456,
            }),
        })
    };
    let hash = "ac".repeat(32);
    let grant = change("boris", Some(hash.clone()));
    let revoke = change("boris", None);
    let empty = (StatusCode::OK, json!([]));
    assert_eq!(deliver(app, reader, "b", list.clone(), vec![]).await, empty);
    assert_eq!(submit(app, "b", reader, grant.clone()).await.0, StatusCode::FORBIDDEN);
    for invalid in [
        change("boris", Some(input.input_hash.clone())),
        change("boris", Some("short".into())),
        change("outside", Some(hash.clone())),
    ] {
        assert_eq!(submit(app, "login", author, invalid).await.0, StatusCode::FORBIDDEN);
    }
    let (code, issued) = submit(app, "login", author, grant.clone()).await;
    assert_eq!(code, StatusCode::OK, "{issued}");
    assert_eq!(issued.as_array().unwrap().len(), 1);
    assert_eq!(issued[0]["original"]["wav_sha256"], hash);
    assert_eq!(issued[0]["account_id"], "boris");
    assert_eq!(issued[0]["source_device_id"], author.public().device_id());
    assert_eq!(submit(app, "login", author, grant.clone()).await.1, issued);
    assert_eq!(
        submit(app, "login", author, change("boris", Some("07".repeat(32))))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        submit(app, "login", author, change("vera", Some("07".repeat(32))))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let both = submit(app, "login", author, change("vera", Some(hash))).await.1;
    assert_eq!(both.as_array().unwrap().len(), 2);
    assert_eq!(deliver(app, reader, "b", list.clone(), vec![]).await.1, issued);
    assert_eq!(submit(app, "b", reader, revoke.clone()).await.0, StatusCode::FORBIDDEN);
    let stale = begin(app, author, reader, &issued[0]).await;
    assert_eq!(
        submit(app, "login", author, revoke.clone()).await.1[0]["account_id"],
        "vera"
    );
    assert_eq!(deliver(app, reader, "b", list.clone(), vec![]).await, empty);
    assert_eq!(
        deliver(app, reader, "b", open(&stale), vec![]).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        submit(app, "b", reader, saved(&stale).unwrap()).await.0,
        StatusCode::NOT_FOUND
    );
    let replacement = submit(app, "login", author, grant).await.1;
    assert_eq!(replacement[0]["account_id"], "boris");
    assert_ne!(replacement[0]["grant_id"], issued[0]["grant_id"]);
    let current = begin(app, author, reader, &replacement[0]).await;
    assert_eq!(
        deliver(app, author, "login", open(&stale), vec![]).await.0,
        StatusCode::NOT_FOUND
    );
    for _ in 0..2 {
        assert_eq!(submit(app, "b", reader, saved(&current).unwrap()).await, empty);
    }
    assert_eq!(
        deliver(app, reader, "b", open(&current), vec![]).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(deliver(app, reader, "b", list, vec![]).await.1[0]["saved"], true);
    let again = Command::Download {
        meeting_id: input.meeting_id.clone(),
        grant_id: replacement[0]["grant_id"].as_str().unwrap().into(),
        operation: Download::Begin,
    };
    assert_eq!(submit(app, "b", reader, again).await.0, StatusCode::CONFLICT);
    assert_eq!(
        submit(app, "login", author, change("vera", None)).await.0,
        StatusCode::OK
    );
    assert_eq!(submit(app, "login", author, revoke).await, empty);
}
