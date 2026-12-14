//! Проверка восстановления на отдельной базе и том же адресе координатора.
//! Проверяем обе версии и конверты на диске, текущий текст читаем заново по сети.
use std::{path::Path, sync::Arc, time::Duration};

use kiotalk_client::{
    api::devices::{
        jobs::{Control, history::History, read, remote::Peer},
        update_in,
    },
    meetings::agents::{Rights, Scope, Server},
};
use kiotalk_core::transcript::export::{Format, render};
use kiotalk_e2e::stack::Stack;
use kiotalk_link_service::{config::Rollout, sqlite::backup};
use kiotalk_publication::meeting::RetryMode;
use serde_json::json;

pub(super) fn stop_transfer(
    stack: &mut Stack,
    rt: &tokio::runtime::Runtime,
    root: &Path,
    (author, token): (&str, &str),
    guest: &str,
    recording: &str,
) {
    let base = stack.base.clone();
    let server = stack.server_id.clone();
    let path = stack.db_path().to_owned();
    let db = rusqlite::Connection::open(&path).unwrap();
    let reader = root.join("reader");
    let session = stack.login("boris").session_token;
    update_in(
        &reader.join("meeting-keys"),
        &base,
        &session,
        guest,
        None,
        &false.into(),
    )
    .unwrap()
    .unwrap();
    let send = Control::default();
    let recv = Control::default();
    let author = Peer::new(root, &base, token, author, &send);
    let participant = Peer::new(&reader, &base, &session, guest, &recv);
    let mut prepared = author.prepare(&server, recording).unwrap();
    assert!(prepared.poll().unwrap().is_none());
    let task = super::select_worker(&participant, &server, false);
    let mut delayed = prepared.poll().unwrap().unwrap();
    // Получатель уже продлил попытку для передачи. Отправителя задерживаем
    // до смены режима, чтобы тест не зависел от скорости локальной сети.
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| task.process(rt.handle(), None, |_| Err(kiotalk_asr::protocol::Code::Internal)));
        super::wait_for(&db, "SELECT EXISTS(SELECT 1 FROM jobs WHERE state='transferring')");
        let stopped = Rollout {
            history: true,
            ..Rollout::default()
        };
        rt.block_on(stack.restart(&path, Some(stopped))).unwrap();
        assert!(participant.take(&server).is_err());
        assert!(!matches!(
            worker.join().unwrap(),
            Ok(kiotalk_client::api::devices::jobs::Step::Done)
        ));
    });
    let stopped: i64 = db
        .query_row(
            "SELECT count(*) FROM attempts WHERE reason='processing_stopped' AND ended_at_ms IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stopped, 1);
    rt.block_on(stack.restart(&path, None)).unwrap();
    #[expect(clippy::default_trait_access, reason = "тип фабрики принадлежит зависимости клиента")]
    let factory = Default::default();
    assert!(rt.block_on(delayed.send(&factory, None)).is_err());
    assert_eq!(
        db.query_row("SELECT count(*) FROM transcript_versions", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

fn verify_copy(source: &Path, copy: &Path, root: &Path, token: &str) {
    let db = rusqlite::Connection::open_with_flags(copy, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    db.execute("ATTACH DATABASE ?1 AS live", [source.to_str().unwrap()])
        .unwrap();
    for table in [
        "transcript_versions",
        "key_boxes",
        "members",
        "device_keys",
        "meeting_readers",
    ] {
        for (a, b) in [("live", "main"), ("main", "live")] {
            let sql = format!("SELECT * FROM {a}.{table} EXCEPT SELECT * FROM {b}.{table}");
            assert!(!db.prepare(&sql).unwrap().exists([]).unwrap(), "расхождение в {table}");
        }
    }
    for file in [source, copy] {
        let bytes = std::fs::read(file).unwrap();
        for marker in [
            token.as_bytes(),
            root.to_str().unwrap().as_bytes(),
            b"fLaC\x80\x00\x00\x22",
        ] {
            assert!(!bytes.windows(marker.len()).any(|w| w == marker));
        }
        assert!(
            !bytes
                .windows(12)
                .any(|w| w.starts_with(b"RIFF") && w.ends_with(b"WAVE"))
        );
    }
}

pub(super) fn check(stack: &mut Stack, rt: &tokio::runtime::Runtime, root: &Path, author: &str, id: &str) {
    let base = stack.base.clone();
    let source = stack.db_path().to_owned();
    let copy = root.join("restore.db");
    let token = stack.login("anna").session_token;
    let control = Control::default();
    let settings = |session: &str| update_in(&root.join("meeting-keys"), &base, session, author, None, &false.into());
    let read_text = |token: &str| {
        let recent = read::recent(root, &base, token, author, &control).unwrap();
        let item = recent.iter().find(|m| m.meeting_id == id).unwrap();
        assert_eq!(item.revision, 2);
        let text = read::open(root, &base, token, author, &control, item).unwrap();
        render(&text, Format::Json).unwrap()
    };
    let view = settings(&token).unwrap().unwrap();
    assert!(view.agents && view.processing && view.workers);
    let published = read_text(&token);
    let history = Arc::new(History::new(root, &base, author, &view.local.device_id()));
    let api = Server::start(history, token.clone(), rt.handle()).unwrap();
    let key = api
        .issue(Scope {
            name: "Чтение".into(),
            servers: [stack.server_id.clone()].into_iter().collect(),
            lifetime: Duration::from_secs(120),
            rights: Rights {
                list: true,
                read: true,
                export: false,
                search: false,
            },
        })
        .unwrap();
    api.connect_mcp(root, &key).unwrap();
    let agent = || super::agents::tool(root, &key.id, "get_transcript", &json!({"meeting_id":id}));
    assert!(agent()["segments"].is_array());

    let report = backup::create(&source, &copy).unwrap();
    assert_eq!(report.version, 4);
    assert_eq!(report.rows["transcript_versions"], 2);
    assert!(report.rows["key_boxes"] >= 2);
    verify_copy(&source, &copy, root, &token);
    let newer = stack.login("anna").session_token;
    let paused = Rollout {
        history: true,
        ..Rollout::default()
    };
    rt.block_on(stack.restart(&copy, Some(paused))).unwrap();
    assert!(settings(&newer).is_err());
    let view = settings(&token).unwrap().unwrap();
    assert!(view.history && view.recent);
    assert!(
        !view.agents && !view.meetings && !view.inputs && !view.processing && !view.direct_transfer && !view.workers
    );
    assert_eq!(agent()["error"], "access_unverified");
    api.revoke(&key.id);
    let stale = Peer::new(root, &base, &token, author, &control);
    assert!(stale.retry(id, 2, RetryMode::Rerun).is_err());
    assert_eq!(read_text(&token), published);

    rt.block_on(stack.restart(&copy, Some(Rollout::default()))).unwrap();
    let local = stack.login("anna").session_token;
    assert!(settings(&local).unwrap().is_none());
    assert!(read::recent(root, &base, &token, author, &control).is_err());
    // Возвращаемся на исходную БД с более поздней сессией. Её не затираем снимком.
    rt.block_on(stack.restart(&source, None)).unwrap();
    assert!(settings(&local).is_err());
    assert!(settings(&newer).unwrap().unwrap().processing);
    assert_eq!(read_text(&newer), published);
}
