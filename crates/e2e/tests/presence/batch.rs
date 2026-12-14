//! Пакет из локальных записей на настоящей службе. Другое устройство
//! успевает взять одну запись, каталог ещё одной временно исчезает.
use super::{
    Journal, Pending, RecordingState, SessionCommand, SqliteStore, Stack, Trigger, deliver, notice, recognize_work,
    start_recording, trusted_helper, update_in, wait_for,
};
use kiotalk_client::{
    api::devices::{
        inputs::Inputs,
        jobs::{Control, Step, queue::Outcome, read, remote::Peer},
    },
    recognition::queue::{Batch, Conditions, Hold},
    session::Target,
};
use kiotalk_core::{
    settings::QueueSettings,
    transcript::{Segment, Status as TextStatus},
};
use kiotalk_link_service::store::Store;
use kiotalk_publication::{
    job::{Mode, Status},
    meeting::State,
};
use std::{fs, io::Write, path::Path, thread, time::Duration};

fn record(root: &Path, target: &Target, account: &str, journal: &Journal, previous: &[Pending]) -> Pending {
    let base = &target.service_url;
    let token = &target.session_token;
    let cancel = false.into();
    let sync = |event| deliver(root, base, token, account, &cancel, &event).unwrap();
    let mut person = start_recording(target.clone(), root);
    let entry = super::new_entry(journal, previous);
    assert_eq!(sync(Trigger::Started(entry.folder.clone())), Some(State::Recording));
    thread::sleep(Duration::from_millis(1100));
    person.cmd(SessionCommand::StopRecording);
    assert!(matches!(person.recording(), RecordingState::Finished(_)));
    assert_eq!(sync(Trigger::Finished(entry.folder.clone())), Some(State::Preparing));
    person.cmd(SessionCommand::Leave);
    person.left();
    Inputs::default().poll(root, base, token, account, &cancel).unwrap();
    entry
}

fn run_batch(batch: &mut Batch, db: &rusqlite::Connection, root: &Path, target: &Target, author: &str) {
    let prefs = QueueSettings {
        schedule: Some([1320, 420]),
        ..Default::default()
    };
    let mut clock = Conditions {
        minute: 1320,
        idle: true,
        ..Default::default()
    };
    let done = Outcome::Finished(Step::Done);
    for (index, expected) in [
        Outcome::Skipped(Status::Busy),
        Outcome::Skipped(Status::WaitingSource),
        done,
        done,
        done,
    ]
    .into_iter()
    .enumerate()
    {
        if index == 3 {
            clock.minute = 420;
            assert_eq!(clock.hold(&prefs, batch.paused), Some(Hold::Schedule));
            assert!(batch.next(clock.hold(&prefs, batch.paused)).is_none());
            assert_eq!(batch.pending.len(), 2);
            wait_for(db, "SELECT COUNT(*)=1 FROM transcript_versions");
            clock.minute = 1320;
            clock.high = true;
            assert_eq!(clock.hold(&prefs, batch.paused), Some(Hold::Load));
            assert!(batch.next(clock.hold(&prefs, batch.paused)).is_none());
            clock.high = false;
        }
        assert_eq!(clock.hold(&prefs, batch.paused), None);
        let item = batch.next(clock.hold(&prefs, batch.paused)).unwrap().clone();
        let control = Control::default();
        let peer = Peer::new(root, &target.service_url, &target.session_token, author, &control);
        let outcome = peer
            .perform_local(&item, Mode::Manual, |work| {
                assert_eq!(expected, done);
                assert_eq!(work.revision.meeting_id, item.meeting_id);
                if index == 4 {
                    batch.stopped = true;
                }
                let track_id = work.bundle.tracks[0].track_id.clone();
                let mut text = recognize_work(work)?;
                if index == 4 {
                    // У синтетической записи без речи может не быть реплик.
                    // Контрольную строку добавляем только к тестовой публикации.
                    text.status = TextStatus::Ready;
                    text.segments = vec![Segment {
                        track_id,
                        account_id: author.to_owned(),
                        name: "Анна".into(),
                        segment_index: 0,
                        start_ms: 0,
                        end_ms: text.duration_ms,
                        text: super::wire::CANARY.into(),
                    }];
                }
                Ok(text)
            })
            .unwrap();
        assert_eq!(outcome, expected);
        batch.finish(&item.job_id, outcome);
    }
    assert!(batch.stopped && batch.next(None).is_none() && batch.pending.is_empty());
    assert_eq!(batch.history.len(), 5);
}

#[test]
#[ignore = "Docker Desktop, LiveKit, два профиля и модуль CPU"]
fn frozen_five_skip_busy_and_missing_keep_late_work_and_publish_three() {
    if std::env::var("KIOTALK_ASR_TEST_CPU").as_deref() != Ok("1") {
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut stack = rt.block_on(Stack::with_events()).unwrap();
    let db = rusqlite::Connection::open(stack.db_path()).unwrap();
    let store = SqliteStore::open(stack.db_path()).unwrap();
    let author = store.account_by_username("anna").unwrap().unwrap().id;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let meter = rt.block_on(super::wire::Meter::start(&mut stack, root));
    trusted_helper(&stack, &store, root);
    let mut target = stack.login("anna");
    let token = target.session_token.clone();
    let base = &stack.base;
    let server = &stack.server_id;
    let cancel = false.into();
    update_in(&root.join("meeting-keys"), base, &token, &author, None, &cancel)
        .unwrap()
        .unwrap();
    let policy = notice(base, &token, server, &stack.room_id).unwrap();
    let journal = Journal::new(&root.join("meetings"), base, &author).with_registration(true);
    journal.set_policy(Some(policy.fingerprint));
    target.journal = Some(journal.clone());
    let mut recordings = Vec::new();
    for _ in 0..5 {
        recordings.push(record(root, &target, &author, &journal, &recordings));
    }
    wait_for(&db, "SELECT COUNT(*)=5 FROM jobs");
    let control = Control::default();
    let source = Peer::new(root, base, &token, &author, &control);
    let snapshot = || source.snapshot(std::slice::from_ref(server), false).unwrap();
    let mut batch = Batch::snapshot(&snapshot(), None);
    assert_eq!(batch.pending.len(), 5);
    let late = record(root, &target, &author, &journal, &recordings);
    assert_eq!(snapshot().len(), 6);
    assert!(batch.pending.iter().all(|i| i.recording_id != late.recording_id));
    let mut prepared = source.prepare(server, &batch.pending[0].recording_id).unwrap();
    assert!(prepared.poll().unwrap().is_none());
    let helper = store.account_by_username("root").unwrap().unwrap().id;
    let other = root.join("helper");
    let session = stack.login("root").session_token;
    let other_control = Control::default();
    let worker = Peer::new(&other, base, &session, &helper, &other_control);
    let task = worker.take(server).unwrap().unwrap();
    assert!(prepared.poll().unwrap().is_some());
    let missing = recordings
        .iter()
        .find(|r| r.recording_id == batch.pending[1].recording_id)
        .unwrap();
    assert!(
        missing
            .folder
            .canonicalize()
            .unwrap()
            .starts_with(root.canonicalize().unwrap())
    );
    let offline = root.join("offline");
    fs::rename(&missing.folder, &offline).unwrap();
    run_batch(&mut batch, &db, root, &target, &author);
    fs::rename(offline, &missing.folder).unwrap();
    wait_for(&db, "SELECT COUNT(*)=3 FROM jobs WHERE state='ready'");
    wait_for(&db, "SELECT COUNT(*)=1 FROM attempts WHERE ended_at_ms IS NULL");
    let recent = read::recent(root, base, &token, &author, &control).unwrap();
    assert_eq!(recent.len(), 3);
    let mut markers = 0;
    for item in recent {
        let text = read::open(root, base, &token, &author, &control, &item).unwrap();
        markers += text.segments.iter().filter(|s| s.text == super::wire::CANARY).count();
    }
    assert_eq!(markers, 1);
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM attempts", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        4
    );
    let rest = snapshot();
    assert_eq!(rest.len(), 2);
    for id in [&late.recording_id, &missing.recording_id] {
        assert!(rest.iter().any(|item| &item.recording_id == id && item.fence == 0));
    }
    task.give_back();
    let backup = root.join("batch.db");
    let report = kiotalk_link_service::sqlite::backup::create(stack.db_path(), &backup).unwrap();
    assert_eq!(report.rows["transcript_versions"], 3);
    super::wire::Meter::check_file(&backup, root);
    super::wire::Meter::check_file(stack.db_path(), root);
    writeln!(
        std::io::stdout(),
        "backup_bytes={}",
        fs::metadata(backup).unwrap().len()
    )
    .unwrap();
    meter.verify().unwrap();
}
