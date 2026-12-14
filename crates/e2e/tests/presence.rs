//! Проверяем фактический формат webhook контейнера, подпись и неизменность состава после выхода.
#![expect(
    clippy::unwrap_used,
    reason = "сценарий приёмки останавливается при отказе любого звена"
)]

use std::{
    collections::BTreeSet,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
#[path = "presence/agents.rs"]
mod agents;
#[cfg(windows)]
#[path = "presence/batch.rs"]
mod batch;
#[cfg(windows)]
#[path = "presence/legacy.rs"]
mod legacy;
#[cfg(windows)]
#[path = "presence/parallel.rs"]
mod parallel;
#[cfg(windows)]
#[path = "presence/rollout.rs"]
mod rollout;
#[cfg(windows)]
#[path = "presence/wire.rs"]
mod wire;
use kiotalk_client::session::SessionCommand;
#[cfg(windows)]
use kiotalk_client::{
    api::devices::{
        notice,
        sync::{Trigger, deliver},
        update_in,
    },
    meetings::journal::{Journal, Pending},
    session::RecordingState,
};
use kiotalk_e2e::{room::Member, stack::Stack};
use kiotalk_link_service::{
    presence::{Attendance, PresenceStore, Room},
    sqlite::SqliteStore,
};

fn wait_for(db: &rusqlite::Connection, sql: &str) {
    let until = Instant::now() + Duration::from_secs(25);
    while !db.query_row(sql, [], |r| r.get::<_, bool>(0)).unwrap() {
        assert!(Instant::now() < until, "Не дождались наблюдения {sql}");
        thread::sleep(Duration::from_millis(100));
    }
}

fn now_ms() -> i64 {
    i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

#[test]
#[ignore = "Docker Desktop и реальный LiveKit с webhook"]
fn silent_participant_is_confirmed_after_leaving_the_room() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let stack = runtime.block_on(Stack::with_events()).unwrap();
    let db = rusqlite::Connection::open(stack.db_path()).unwrap();
    let store = SqliteStore::open(stack.db_path()).unwrap();
    let target = stack.login("anna");
    let start = now_ms();
    let mut member = Member::join(target, false);
    member.connected();
    let account = member.participants().into_iter().find(|p| p.is_self).unwrap().identity;
    wait_for(&db, "SELECT EXISTS(SELECT 1 FROM room_events WHERE kind='joined')");
    wait_for(&db, "SELECT EXISTS(SELECT 1 FROM room_samples)");
    let sid = db
        .query_row("SELECT room_sid FROM room_events WHERE kind='joined'", [], |r| r.get(0))
        .unwrap();
    let room = Room {
        server: stack.server_id.clone(),
        room: stack.room_id.clone(),
        sid,
    };
    let end = now_ms() + 1;
    member.cmd(SessionCommand::Leave);
    member.left();
    wait_for(
        &db,
        "SELECT EXISTS(SELECT 1 FROM presence_intervals WHERE left_at_ms IS NOT NULL)",
    );
    assert_eq!(
        store
            .attendance(&room, start, end, std::slice::from_ref(&account))
            .unwrap(),
        Attendance::Confirmed(BTreeSet::from([account]))
    );
}

#[cfg(windows)]
fn trusted_helper(stack: &Stack, store: &SqliteStore, root: &std::path::Path) -> String {
    use kiotalk_link_service::{
        store::Store,
        workers::{Assignment, WorkerStore},
    };
    use kiotalk_publication::{
        registration::Command,
        worker::{Consent, Decision, Status},
    };
    let account = store.account_by_username("root").unwrap().unwrap().id;
    let token = stack.login("root").session_token;
    let sync = |cmd| {
        update_in(
            &root.join("helper/meeting-keys"),
            &stack.base,
            &token,
            &account,
            cmd,
            &false.into(),
        )
        .unwrap()
        .unwrap()
    };
    let device_id = sync(None).local.device_id();
    let offer = store
        .assign(
            &stack.server_id,
            &account,
            &Assignment {
                device_id: device_id.clone(),
                generation: 0,
            },
            true,
        )
        .unwrap();
    let active = sync(Some(Command::Consent(Consent {
        server_id: stack.server_id.clone(),
        device_id: device_id.clone(),
        generation: offer.generation,
        revision: 0,
        decision: Decision::Accept,
    })));
    assert_eq!(active.offers[0].status, Status::Active);
    device_id
}

#[cfg(windows)]
#[test]
#[ignore = "Два клиента, временное хранилище Windows и LiveKit в Docker"]
fn author_registers_once_and_late_silent_guest_is_in_the_final_roster() {
    recording_session(None);
}

#[cfg(windows)]
#[test]
#[ignore = "Два устройства, LiveKit и локальный модуль с поддержкой передачи FLAC"]
fn participant_can_finish_without_the_source() {
    if std::env::var_os("KIOTALK_ASR_TEST_EXE").is_some() {
        recording_session(Some(false));
    }
}

#[cfg(windows)]
#[test]
#[ignore = "Три устройства, LiveKit и локальный модуль с поддержкой передачи FLAC"]
fn trusted_helper_can_publish_but_cannot_read_the_meeting() {
    if std::env::var_os("KIOTALK_ASR_TEST_EXE").is_some() {
        recording_session(Some(true));
    }
}

#[cfg(windows)]
fn first_entry(journal: &Journal) -> Pending {
    new_entry(journal, &[])
}

#[cfg(windows)]
fn new_entry(journal: &Journal, previous: &[Pending]) -> Pending {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(entry) = journal
            .recover()
            .unwrap()
            .into_iter()
            .find(|e| previous.iter().all(|old| old.recording_id != e.recording_id))
        {
            return entry;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(windows)]
fn observe_guest(db: &rusqlite::Connection, anna: &mut Member, mut boris: Member) {
    boris.connected();
    boris.recorders_where(
        "поздний участник видит запись",
        Duration::from_secs(10),
        |names| names.iter().any(|n| n == "Анна"),
    );
    anna.participants_where("двое в комнате", Duration::from_secs(10), |p| p.len() == 2);
    wait_for(db, "SELECT COUNT(*)=2 FROM room_events WHERE kind='joined'");
    boris.cmd(SessionCommand::Leave);
    boris.left();
    wait_for(db, "SELECT COUNT(*)=1 FROM room_events WHERE kind='left'");
}

#[cfg(windows)]
fn start_recording(target: kiotalk_client::session::Target, root: &std::path::Path) -> Member {
    let mut anna = Member::join(target, false);
    anna.connected();
    anna.participants();
    anna.cmd(SessionCommand::StartRecording {
        parent: root.to_owned(),
    });
    assert!(matches!(anna.recording(), RecordingState::Active { .. }));
    anna
}

#[cfg(windows)]
fn recording_session(remote: Option<bool>) {
    use kiotalk_link_service::{store::Store, workers::WorkerStore};
    use kiotalk_publication::meeting::State;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut stack = runtime.block_on(Stack::with_events()).unwrap();
    let db = rusqlite::Connection::open(stack.db_path()).unwrap();
    let store = SqliteStore::open(stack.db_path()).unwrap();
    let author = store.account_by_username("anna").unwrap().unwrap().id;
    let guest = store.account_by_username("boris").unwrap().unwrap().id;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let meter = runtime.block_on(wire::Meter::start(&mut stack, root));
    let mut target = stack.login("anna");
    let token = target.session_token.clone();
    let flag = false.into();
    let view = update_in(&root.join("meeting-keys"), &stack.base, &token, &author, None, &flag)
        .unwrap()
        .unwrap();
    assert!(view.meetings && view.inputs && view.direct_transfer);
    let journal = Journal::new(&root.join("meetings"), &stack.base, &author);
    let helper = trusted_helper(&stack, &store, root);
    let policy = notice(&stack.base, &token, &stack.server_id, &stack.room_id).unwrap();
    assert_eq!(policy.items.len(), 1);
    assert!(!policy.recording);
    journal.set_policy(Some(policy.fingerprint));
    target.journal = Some(journal.clone().with_registration(true));
    let sync = |trigger| deliver(root, &stack.base, &token, &author, &flag, &trigger).unwrap();
    let mut anna = start_recording(target, root);
    let entry = first_entry(&journal);
    assert_eq!(sync(Trigger::Started(entry.folder.clone())), Some(State::Recording));
    let prepare = || {
        kiotalk_client::api::devices::inputs::Inputs::default()
            .poll(root, &stack.base, &token, &author, &flag)
            .unwrap();
    };
    prepare();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM jobs", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );
    let late = stack.login("boris");
    let current = notice(&stack.base, &late.session_token, &stack.server_id, &stack.room_id).unwrap();
    assert!(current.recording);
    assert_eq!(current.items, policy.items);
    observe_guest(&db, &mut anna, Member::join(late, false));
    anna.cmd(SessionCommand::StopRecording);
    assert!(matches!(anna.recording(), RecordingState::Finished(_)));
    let folder = if remote.is_none() {
        restore_interrupted(
            root,
            (&stack.base, &token, &author),
            &view.local.device_id(),
            &entry,
            sync,
        )
    } else {
        // Имитация перезапуска после закрытия WAV до отправки конца.
        assert_eq!(sync(Trigger::Recover), Some(State::Preparing));
        entry.folder.clone()
    };
    assert_eq!(sync(Trigger::Recover), None);
    let id = check_roster(&db, &author, &guest);
    assert!(store.can_help(&id, &helper).unwrap());
    anna.cmd(SessionCommand::Leave);
    anna.left();
    prepare();
    check_source(&db, root, &folder, &entry.recording_id, prepare);
    assert!(store.can_help(&id, &helper).unwrap());
    if remote == Some(false) {
        rollout::stop_transfer(
            &mut stack,
            &runtime,
            root,
            (&author, &token),
            &guest,
            &entry.recording_id,
        );
    }
    if remote.is_some() || std::env::var("KIOTALK_ASR_TEST_CPU").as_deref() == Ok("1") {
        check_reader(&stack, &store, root, &guest, &id, &author, |session| match remote {
            Some(helper) => check_direct(
                &stack,
                &store,
                root,
                (&author, &token),
                (&guest, session),
                (&id, &entry.recording_id),
                helper,
            ),
            None => (
                author.clone(),
                process_recording(&db, root, &stack.base, &token, &author, &guest),
            ),
        });
        if remote.is_none() {
            rollout::check(&mut stack, &runtime, root, &author, &id);
        }
    }
    meter.verify().unwrap();
}

#[cfg(windows)]
fn restore_interrupted(
    root: &std::path::Path,
    (base, token, author): (&str, &str, &str),
    device: &str,
    entry: &Pending,
    sync: impl Fn(Trigger) -> Option<kiotalk_publication::meeting::State>,
) -> std::path::PathBuf {
    use kiotalk_client::api::devices::jobs::{Control, history::History, remote::Peer};
    use kiotalk_publication::meeting::State;
    let recording = entry.recording_id.as_str();
    std::fs::remove_file(entry.folder.join("sealed.json")).unwrap();
    assert_eq!(sync(Trigger::Incomplete(entry.folder.clone())), Some(State::Incomplete));
    assert_eq!(sync(Trigger::Recover), None);
    let ack = root
        .join("meetings")
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join(format!("{recording}.ack"));
    let before = std::fs::read(&ack).unwrap();
    let history = History::new(root, base, author, device);
    let state = history.update(token, None, true).unwrap();
    let card = state.snapshot.rows.values().next().unwrap();
    assert_eq!(card.state, "incomplete");
    assert_eq!(card.restore_recording_id.as_deref(), Some(recording));
    let control = Control::default();
    let peer = Peer::new(root, base, token, author, &control);
    assert!(peer.restore_meeting("other", recording, root).is_err());
    let copy = peer.restore_meeting(&card.meeting_id, recording, root).unwrap();
    assert!(!entry.folder.join("sealed.json").exists());
    // Служба уже приняла восстановление, но локальная квитанция осталась прежней.
    std::fs::write(ack, before).unwrap();
    assert_eq!(sync(Trigger::Recover), Some(State::Preparing));
    assert_eq!(
        kiotalk_core::recording::seal::open(&copy).unwrap().recording_id,
        recording
    );
    let refreshed = history.update(token, None, false).unwrap();
    let after = &refreshed.snapshot.rows[&card.meeting_id];
    assert_eq!(after.state, "preparing");
    assert!(after.restore_recording_id.is_none());
    history.close();
    copy
}

#[cfg(windows)]
fn check_roster(db: &rusqlite::Connection, author: &str, guest: &str) -> String {
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        1
    );
    let mut attendees = db.prepare("SELECT account_id FROM attendees").unwrap();
    let roster = attendees
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<BTreeSet<_>>>()
        .unwrap();
    assert_eq!(roster, BTreeSet::from([author.to_owned(), guest.to_owned()]));
    db.query_row("SELECT meeting_id FROM meetings", [], |r| r.get(0))
        .unwrap()
}

#[cfg(windows)]
fn check_reader(
    stack: &Stack,
    store: &SqliteStore,
    root: &std::path::Path,
    guest: &str,
    id: &str,
    author: &str,
    publish: impl FnOnce(&str) -> (String, String),
) {
    use kiotalk_client::api::devices::jobs::history::History;
    use kiotalk_core::transcript::export::{Format, render};
    use kiotalk_link_service::store::Store;
    let reader = root.join("reader");
    let session = stack.login("boris").session_token;
    let info = update_in(
        &reader.join("meeting-keys"),
        &stack.base,
        &session,
        guest,
        None,
        &false.into(),
    )
    .unwrap()
    .unwrap();
    assert!(info.history);
    let history = || History::new(&reader, &stack.base, guest, &info.local.device_id());
    let first = history();
    let waiting = first.update(&session, None, false).unwrap();
    assert!(waiting.snapshot.rows[id].version.is_none());
    assert!(waiting.notices.is_empty());
    let (performer, author_json) = publish(&session);
    store.revoke_account_sessions(author).unwrap();
    let ready = first.update(&session, Some(id), false).unwrap();
    assert_eq!(ready.notices, [id]);
    let card = &ready.snapshot.rows[id];
    let guest_control = kiotalk_client::api::devices::jobs::Control::default();
    let guest_peer =
        kiotalk_client::api::devices::jobs::remote::Peer::new(&reader, &stack.base, &session, guest, &guest_control);
    assert!(
        guest_peer
            .retry(
                id,
                card.version.as_ref().unwrap().revision,
                kiotalk_publication::meeting::RetryMode::Rerun
            )
            .is_err()
    );
    assert_eq!(card.author.account_id, author);
    assert_eq!(card.performer.as_ref().unwrap().account_id, performer);
    assert_eq!(card.participants.len(), 2);
    assert_eq!(
        render(ready.snapshot.text(id).unwrap(), Format::Json).unwrap(),
        author_json
    );
    first.close();
    let reopened = std::sync::Arc::new(history());
    let full = reopened.update(&session, None, true).unwrap();
    assert!(full.notices.is_empty());
    assert!(full.snapshot.text(id).is_some());
    agents::check(
        &reader,
        reopened.clone(),
        &session,
        &stack.server_id,
        id,
        &author_json,
        || {
            assert!(store.remove_member(&stack.server_id, guest).unwrap());
        },
    );
    let revoked = reopened.update(&session, Some(id), false).unwrap();
    assert!(revoked.snapshot.rows.is_empty());
    assert!(revoked.snapshot.text(id).is_none());
    assert!(
        history()
            .update(&session, None, false)
            .unwrap()
            .snapshot
            .rows
            .is_empty()
    );
}

#[cfg(windows)]
fn check_direct(
    stack: &Stack,
    store: &SqliteStore,
    root: &std::path::Path,
    (author, token): (&str, &str),
    (guest, session): (&str, &str),
    (meeting, recording): (&str, &str),
    helper: bool,
) -> (String, String) {
    use kiotalk_asr::{
        process::Worker,
        protocol::{Backend, Language, Model},
    };
    use kiotalk_client::api::devices::jobs::{self, Control, Step, remote::Peer};
    use kiotalk_core::transcript::{
        self,
        export::{Format, render},
    };
    use kiotalk_link_service::store::Store;
    let (reader, account, login) = if helper {
        (
            root.join("helper"),
            store.account_by_username("root").unwrap().unwrap().id,
            stack.login("root").session_token,
        )
    } else {
        (root.join("reader"), guest.to_owned(), session.to_owned())
    };
    let send_control = Control::default();
    let recv_control = Control::default();
    let source = Peer::new(root, &stack.base, token, author, &send_control);
    let target = Peer::new(&reader, &stack.base, &login, &account, &recv_control);
    let server = &stack.server_id;
    let holder_root = root.join("reader");
    let holder = Peer::new(&holder_root, &stack.base, session, guest, &send_control);
    if helper {
        assert!(target.originals(meeting).is_err());
        assert!(source.allow_original(meeting, &account).is_err());
    }
    let permission = check_original_permissions(&source, &holder, meeting, guest, helper);
    let mut prepared = if let Some(id) = permission {
        let prepared = holder.prepare_copy(meeting, &id).unwrap();
        store.revoke_account_sessions(author).unwrap();
        prepared
    } else {
        source.prepare(server, recording).unwrap()
    };
    assert!(prepared.poll().unwrap().is_none());
    let task = select_worker(&target, server, helper);
    let mut upload = prepared.poll().unwrap().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let exe = std::env::var_os("KIOTALK_ASR_TEST_EXE").unwrap();
    let mut json = String::new();
    thread::scope(|scope| {
        let sender = scope.spawn(|| {
            #[expect(clippy::default_trait_access, reason = "тип фабрики принадлежит зависимости клиента")]
            let factory = Default::default();
            runtime.block_on(upload.send(&factory, None))
        });
        let result = task.process(runtime.handle(), None, |work| {
            store.revoke_account_sessions(author).unwrap();
            let mut worker = Worker::start(std::path::Path::new(&exe), Backend::Cpu, Model::Base, 0).unwrap();
            let count = work.audio.inventory().unwrap().tracks.len();
            assert!(count > 0);
            let results = (0..count)
                .map(|n| {
                    work.audio
                        .recognize(n, &mut worker, Language::Ru, work.cancel, |_| {})
                        .unwrap()
                })
                .collect();
            let engine = transcript::Engine {
                build: worker.hello().build.clone(),
                model: "base".into(),
                language: transcript::Language::Ru,
                backend: transcript::Backend::Cpu,
            };
            let text = work.assemble(engine, results)?;
            check_clips(&text, stack, (root, author), (&reader, &account), helper);
            json = render(&text, Format::Json).unwrap();
            Ok(text)
        });
        let sent = sender.join().unwrap();
        assert_eq!(
            result,
            Ok(Step::Done),
            "передача {sent:?}, этап {:?}, готовый текст {}",
            recv_control.step(),
            !json.is_empty()
        );
        sent.unwrap();
    });
    assert_eq!(std::fs::read_dir(reader.join("transfers")).unwrap().count(), 0);
    let recent = jobs::read::recent(&reader, &stack.base, &login, &account, &recv_control).unwrap();
    assert_eq!(recent.is_empty(), helper);
    let db = rusqlite::Connection::open(stack.db_path()).unwrap();
    let boxes: i64 = db
        .query_row("SELECT COUNT(*) FROM key_boxes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(boxes, 2);
    (account, json)
}

#[cfg(windows)]
fn select_worker<'a>(
    target: &'a kiotalk_client::api::devices::jobs::remote::Peer<'a>,
    server: &str,
    helper: bool,
) -> kiotalk_client::api::devices::jobs::remote::Task<'a> {
    let items = target.snapshot(&[server.to_owned()], true).unwrap();
    assert_eq!(items.len(), 1);
    let details = items[0].details.as_ref().unwrap();
    assert_eq!(details.room.is_none(), helper);
    assert_eq!(details.author.is_none(), helper);
    if helper {
        let access = kiotalk_publication::job::Scope {
            helper: true,
            ..Default::default()
        };
        let item = target.automatic(server, access, true).unwrap().unwrap();
        assert_eq!(item, items[0]);
        target.take_offer(&item).unwrap()
    } else {
        target.take(server).unwrap().unwrap()
    }
}

#[cfg(windows)]
fn check_clips(
    text: &kiotalk_core::transcript::Transcript,
    stack: &Stack,
    (root, author): (&std::path::Path, &str),
    (reader, account): (&std::path::Path, &str),
    helper: bool,
) {
    let local = kiotalk_client::api::devices::jobs::originals::Local::from_text(text);
    let (folder, manifest) = local.open(root, &stack.base, author).unwrap();
    let copy = local.open(reader, &stack.base, account);
    if helper {
        assert!(copy.is_err());
    } else {
        let (dest, downloaded) = copy.unwrap();
        for track in &manifest.participants {
            let start = track.offset_samples.div_ceil(48);
            let excerpt = |path: &std::path::Path, m: &kiotalk_core::recording::manifest::Manifest| {
                kiotalk_core::recording::original::excerpt(path, m, &track.track_id, &track.identity, start, start + 5)
                    .unwrap()
            };
            assert_eq!(excerpt(&folder, &manifest), excerpt(&dest, &downloaded));
        }
    }
}

#[cfg(windows)]
fn check_original_permissions(
    author: &kiotalk_client::api::devices::jobs::remote::Peer<'_>,
    target: &kiotalk_client::api::devices::jobs::remote::Peer<'_>,
    meeting: &str,
    account: &str,
    volunteer: bool,
) -> Option<String> {
    assert!(author.originals(meeting).unwrap().is_empty());
    assert!(target.originals(meeting).unwrap().is_empty());
    let one = author.allow_original(meeting, account).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(target.originals(meeting).unwrap(), one);
    assert_eq!(one[0].original.wav_sha256.len(), 64);
    assert!(one[0].original.bytes > 44);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let received = thread::scope(|scope| {
        let download = scope.spawn(|| target.download_original(meeting, &one[0].grant_id, runtime.handle()));
        let start = Instant::now();
        let outcome = loop {
            let step = author.send_pending_original(runtime.handle());
            if !matches!(step, Ok(kiotalk_client::api::devices::jobs::Step::Empty))
                || download.is_finished()
                || start.elapsed() > Duration::from_secs(8)
            {
                break step;
            }
            thread::sleep(Duration::from_millis(100));
        };
        let received = download.join().unwrap();
        assert_eq!(
            outcome,
            Ok(kiotalk_client::api::devices::jobs::Step::Sent),
            "получатель {received:?}"
        );
        received.unwrap()
    });
    let fp = kiotalk_core::recording::original::fingerprint(
        &received,
        &one[0].original.recording_id,
        &std::sync::atomic::AtomicBool::default(),
    )
    .unwrap();
    assert_eq!(fp.sha256, one[0].original.wav_sha256);
    assert_eq!(fp.bytes, one[0].original.bytes);
    assert!(author.originals(meeting).unwrap()[0].saved);
    assert!(target.prepare_copy(meeting, &one[0].grant_id).is_err());
    assert!(
        target
            .download_original(meeting, &one[0].grant_id, runtime.handle())
            .is_err()
    );
    if volunteer {
        let grant = &one[0].grant_id;
        let allowed = author.permit_source(meeting, grant, true).unwrap();
        let permission = allowed[0].source_permission.clone().unwrap();
        let mut prepared = target.prepare_copy(meeting, &permission).unwrap();
        assert!(prepared.poll().unwrap().is_none());
        author.permit_source(meeting, grant, false).unwrap();
        assert!(prepared.poll().is_err());
        let fresh = author.permit_source(meeting, grant, true).unwrap();
        assert_ne!(fresh[0].source_permission.as_ref(), Some(&permission));
        assert!(prepared.poll().is_err());
        return fresh[0].source_permission.clone();
    }
    assert!(author.revoke_original(meeting, account).unwrap().is_empty());
    assert!(kiotalk_core::recording::seal::open(&received).is_ok());
    assert!(target.originals(meeting).unwrap().is_empty());
    None
}

#[cfg(windows)]
fn recognize_locally(
    root: &std::path::Path,
    base: &str,
    token: &str,
    author: &str,
) -> kiotalk_client::api::devices::jobs::Step {
    use kiotalk_client::api::devices::jobs::{self, Control};
    jobs::process_next(root, base, token, author, &Control::default(), recognize_work).unwrap()
}

#[cfg(windows)]
fn recognize_work(
    mut work: kiotalk_client::api::devices::jobs::Work<'_>,
) -> Result<kiotalk_core::transcript::Transcript, kiotalk_asr::protocol::Code> {
    use kiotalk_asr::{
        process::Worker,
        protocol::{Backend, Language, Model},
    };
    use kiotalk_core::transcript;
    let exe = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/asr/cpu/kiotalk-asr.exe")
        .canonicalize()
        .unwrap();
    let mut worker = Worker::start(&exe, Backend::Cpu, Model::Base, 0).unwrap();
    work.revision.engine.build.clone_from(&worker.hello().build);
    work.revision.engine.model = "base".into();
    let results = work
        .bundle
        .tracks
        .iter_mut()
        .map(|track| worker.recognize(track, Language::Ru, work.cancel, |_| {}).unwrap())
        .collect();
    transcript::assemble(&work.manifest, work.revision, results).map_err(|_| kiotalk_asr::protocol::Code::Internal)
}

#[cfg(windows)]
fn process_recording(
    db: &rusqlite::Connection,
    root: &std::path::Path,
    base: &str,
    token: &str,
    author: &str,
    participant: &str,
) -> String {
    use kiotalk_client::api::devices::jobs::{self, Control, Step};
    use kiotalk_core::transcript;
    use kiotalk_publication::meeting::RetryMode;
    let process = || recognize_locally(root, base, token, author);
    assert_eq!(process(), Step::Done);
    assert!(
        db.query_row(
            "SELECT COUNT(*)=1 FROM meetings m JOIN jobs j USING(meeting_id)
        JOIN transcript_versions v USING(meeting_id,job_id,fence,revision)
        WHERE j.state='ready' AND m.visible_revision=1 AND length(v.ciphertext)>16",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap()
    );
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM key_boxes", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        2
    );
    let repeated = jobs::process_next(root, base, token, author, &Control::default(), |_| {
        Err(kiotalk_asr::protocol::Code::Internal)
    })
    .unwrap();
    assert_eq!(repeated, Step::Empty);
    let control = Control::default();
    let recent = jobs::read::recent(root, base, token, author, &control).unwrap();
    assert_eq!(recent.len(), 1);
    assert!(recent[0].has_key);
    let text = jobs::read::open(root, base, token, author, &control, &recent[0]).unwrap();
    assert_eq!(text.revision.author_id, author);
    assert_eq!(text.revision.meeting_id, recent[0].meeting_id);
    text.validate().unwrap();
    let (folder, manifest) = jobs::originals::Local::from_text(&text)
        .open(root, base, author)
        .unwrap();
    assert!(folder.exists());
    assert_eq!(manifest.recording_id, text.recording_id);
    let peer = jobs::remote::Peer::new(root, base, token, author, &control);
    assert_eq!(
        peer.allow_original(&recent[0].meeting_id, participant).unwrap().len(),
        1
    );
    assert!(
        peer.revoke_original(&recent[0].meeting_id, participant)
            .unwrap()
            .is_empty()
    );
    let id = &recent[0].meeting_id;
    let again = peer.retry(id, 1, RetryMode::Rerun).unwrap();
    assert_eq!(again.revision, 2);
    assert_eq!(peer.retry(id, 1, RetryMode::Rerun).unwrap(), again);
    assert!(peer.retry(id, 2, RetryMode::Rerun).is_err());
    assert!(
        jobs::process_next(root, base, token, author, &Control::default(), |_| Err(
            kiotalk_asr::protocol::Code::BadInput
        ))
        .is_err()
    );
    assert_eq!(
        jobs::read::open(root, base, token, author, &control, &recent[0])
            .unwrap()
            .revision
            .revision,
        1
    );
    let failure: (String, i64) = db
        .query_row("SELECT state,fence FROM jobs WHERE revision=2", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(failure.0, "failed");
    assert!(peer.retry(id, 2, RetryMode::Resume { fence: failure.1 + 1 }).is_err());
    assert_eq!(
        peer.retry(id, 2, RetryMode::Resume { fence: failure.1 }).unwrap(),
        again
    );
    assert_eq!(process(), Step::Done);
    assert_eq!(peer.retry(id, 1, RetryMode::Rerun).unwrap(), again);
    let updated = jobs::read::recent(root, base, token, author, &control).unwrap();
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].revision, 2);
    let text = jobs::read::open(root, base, token, author, &control, &updated[0]).unwrap();
    assert_eq!(text.revision.revision, 2);
    assert_eq!(
        db.query_row("SELECT count(*) FROM transcript_versions", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        2
    );
    transcript::export::render(&text, transcript::export::Format::Json).unwrap()
}

#[cfg(windows)]
fn check_source(
    db: &rusqlite::Connection,
    root: &std::path::Path,
    folder: &std::path::Path,
    recording: &str,
    prepare: impl Fn(),
) {
    let status = || {
        db.query_row(
            "SELECT j.job_id,j.state,s.available_until_ms FROM jobs j
        JOIN sources s USING(meeting_id,recording_id,input_hash)
        JOIN meeting_inputs i USING(meeting_id,recording_id,input_hash)
        WHERE j.revision=1 AND s.is_primary=1 AND i.bytes>0 AND i.tracks>0 AND length(i.input_hash)=64",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
        )
        .unwrap()
    };
    let (job, state, until) = status();
    assert_eq!(state, "queued");
    assert!(until > now_ms());
    let profile = std::fs::read_dir(root.join("meetings"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let path = profile.join(format!("{recording}.job"));
    let mut marker: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(marker["job_id"], job);
    // Ответ потерялся после фиксации транзакции, новый клиент повторит PUT.
    marker["job_id"] = serde_json::Value::Null;
    std::fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
    prepare();
    assert_eq!(status().0, job);
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM jobs", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        1
    );
    let seal = folder.join("sealed.json");
    let hidden = folder.join("held");
    std::fs::rename(&seal, &hidden).unwrap();
    prepare();
    assert_eq!(status(), (job.clone(), "waiting_source".into(), 0));
    std::fs::rename(&hidden, &seal).unwrap();
    prepare();
    let (id, state, until) = status();
    assert_eq!(id, job);
    assert_eq!(state, "queued");
    assert!(until > now_ms());
}
