//! Две одновременные записи на одной службе, в разных командах и с разными ключами.
use super::{
    Journal, RecordingState, SessionCommand, SqliteStore, Stack, Trigger, deliver, first_entry, notice,
    start_recording, update_in, wait_for,
};
use kiotalk_admin::{api::AdminApi, transport::UreqTransport};
use kiotalk_client::api::{ApiError, devices::Error};
use kiotalk_client::{
    api::devices::{
        inputs::Inputs,
        jobs::{Control, Step, read},
    },
    session::Target,
};
use kiotalk_e2e::stack::{ADMIN_LOGIN, TEST_PASSWORD};
use kiotalk_link_service::{sqlite::backup, store::Store};
use kiotalk_publication::meeting::State;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

struct Reader<'a> {
    root: &'a Path,
    login: &'a str,
    account: &'a str,
    own: &'a kiotalk_publication::Recent,
    foreign: &'a kiotalk_publication::Recent,
}

impl Reader<'_> {
    fn check(&self, base: &str, rounds: usize) -> io::Result<()> {
        let control = Control::default();
        let mut times = Vec::with_capacity(rounds);
        for n in 0..rounds {
            if n > 0 {
                thread::sleep(Duration::from_millis(250));
            }
            let start = Instant::now();
            let failure = |op: &str, e: Error| {
                io::Error::other(format!(
                    "round={} op={op} error={e:?} elapsed_ms={}",
                    n + 1,
                    start.elapsed().as_millis()
                ))
            };
            let current =
                read::recent(self.root, base, self.login, self.account, &control).map_err(|e| failure("recent", e))?;
            assert_eq!(current.len(), 1);
            assert_eq!(current[0].meeting_id, self.own.meeting_id);
            assert_eq!(current[0].digest, self.own.digest);
            let text = read::open(self.root, base, self.login, self.account, &control, &current[0])
                .map_err(|e| failure("open", e))?;
            assert_eq!(text.revision.server_id, self.own.server_id);
            assert_eq!(text.revision.meeting_id, self.own.meeting_id);
            times.push(start.elapsed());
            if n % 10 == 0 {
                match read::open(self.root, base, self.login, self.account, &control, self.foreign) {
                    Err(Error::Api(ApiError::Rejected)) => (),
                    Err(e) => return Err(failure("foreign", e)),
                    Ok(_) => return Err(io::Error::other("Доступ к чужой встрече")),
                }
            }
        }
        times.sort_unstable();
        writeln!(
            io::stdout(),
            "read_rounds={rounds} p95_ms={} max_ms={}",
            times[(rounds * 95).div_ceil(100) - 1].as_millis(),
            times[rounds - 1].as_millis()
        )
    }
}

fn inventory(root: &Path) -> BTreeMap<PathBuf, u64> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(folder) = pending.pop() {
        for item in fs::read_dir(folder).unwrap() {
            let file = item.unwrap();
            let kind = file.file_type().unwrap();
            if kind.is_dir() {
                pending.push(file.path());
            } else {
                assert!(kind.is_file());
                files.insert(file.path(), file.metadata().unwrap().len());
            }
        }
    }
    files
}

fn compare_snapshots(root: &Path, db: &Path, during: &backup::Report) -> io::Result<()> {
    let first = root.join("parallel.db");
    let last = root.join("after.db");
    let after = backup::create(db, &last).unwrap();
    for table in ["meetings", "jobs", "transcript_versions", "key_boxes", "attempts"] {
        assert_eq!(during.rows[table], 2, "{table}");
        assert_eq!(after.rows[table], 2, "{table}");
    }
    for path in [&first, &last] {
        super::wire::Meter::check_file(path, root);
    }
    writeln!(
        io::stdout(),
        "snapshot_during_bytes={} snapshot_after_bytes={}",
        fs::metadata(first)?.len(),
        fs::metadata(last)?.len()
    )
}

fn record(root: &Path, db: &Path, mut target: Target, account: &str) {
    let connection = rusqlite::Connection::open(db).unwrap();
    let base = target.service_url.clone();
    let token = target.session_token.clone();
    let canceled = false.into();
    let view = update_in(&root.join("meeting-keys"), &base, &token, account, None, &canceled)
        .unwrap()
        .unwrap();
    assert!(view.processing);
    let policy = notice(&base, &token, &target.server_id, &target.room_id).unwrap();
    assert_eq!(policy.items.len(), 0);
    let journal = Journal::new(&root.join("meetings"), &base, account).with_registration(true);
    journal.set_policy(Some(policy.fingerprint));
    target.journal = Some(journal.clone());
    let mut person = start_recording(target, root);
    let entry = first_entry(&journal);
    let sync = |event| deliver(root, &base, &token, account, &canceled, &event).unwrap();
    assert_eq!(sync(Trigger::Started(entry.folder.clone())), Some(State::Recording));
    // Оба старта зафиксированы до первой остановки. На ожидания есть предел.
    wait_for(&connection, "SELECT COUNT(*)=2 FROM meetings");
    wait_for(
        &connection,
        "SELECT COUNT(DISTINCT room_sid)=2 FROM room_events WHERE kind='joined'",
    );
    thread::sleep(Duration::from_secs(1));
    person.cmd(SessionCommand::StopRecording);
    assert!(matches!(person.recording(), RecordingState::Finished(_)));
    assert_eq!(sync(Trigger::Finished(entry.folder)), Some(State::Preparing));
    person.cmd(SessionCommand::Leave);
    person.left();
    Inputs::default().poll(root, &base, &token, account, &canceled).unwrap();
    wait_for(&connection, "SELECT COUNT(*)=2 FROM jobs");
    assert_eq!(super::recognize_locally(root, &base, &token, account), Step::Done);
}

#[test]
#[ignore = "Docker Desktop, LiveKit и модуль CPU"]
fn two_teams_record_and_publish_independently_on_one_coordinator() {
    if std::env::var("KIOTALK_ASR_TEST_CPU").as_deref() != Ok("1") {
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut stack = rt.block_on(Stack::with_events()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let meter = rt.block_on(super::wire::Meter::start(&mut stack, root.path()));
    let store = SqliteStore::open(stack.db_path()).unwrap();
    let mut admin = AdminApi::new(UreqTransport::new(&stack.base));
    admin.login(ADMIN_LOGIN, TEST_PASSWORD).unwrap();
    let name = "Вторая команда";
    let other = admin.create_server(name).unwrap();
    let second = other["id"].as_str().unwrap();
    admin.add_member(second, "boris").unwrap();
    admin.remove_member(&stack.server_id, "boris").unwrap();
    let mut b = stack.login("boris");
    b.server_id = second.to_owned();
    b.server_name = name.into();
    b.room_id = other["rooms"][0]["id"].as_str().unwrap().to_owned();
    b.room_name = other["rooms"][0]["name"].as_str().unwrap().to_owned();
    let a = stack.login("anna");
    let path = stack.db_path();
    let anna = store.account_by_username("anna").unwrap().unwrap().id;
    let boris = store.account_by_username("boris").unwrap().unwrap().id;
    let ta = a.session_token.clone();
    let tb = b.session_token.clone();
    let first = tempfile::tempdir_in(root.path()).unwrap();
    let next = tempfile::tempdir_in(root.path()).unwrap();
    thread::scope(|scope| {
        scope.spawn(|| record(first.path(), path, a, &anna));
        scope.spawn(|| record(next.path(), path, b, &boris));
    });
    let base = &stack.base;
    let control = Control::default();
    let left = read::recent(first.path(), base, &ta, &anna, &control).unwrap();
    let right = read::recent(next.path(), base, &tb, &boris, &control).unwrap();
    assert_eq!((left.len(), right.len()), (1, 1));
    assert_eq!(left[0].server_id, stack.server_id);
    assert_eq!(right[0].server_id, second);
    let rounds = std::env::var("KIOTALK_ASR_READ_ROUNDS").map_or(1, |s| s.parse::<usize>().unwrap());
    assert!((1..=10_000).contains(&rounds));
    let copy = root.path().join("parallel.db");
    let files = || [inventory(first.path()), inventory(next.path())];
    let before = files();
    let report = thread::scope(|scope| {
        for (dir, login, account, own, foreign) in [
            (first.path(), &ta, &anna, &left[0], &right[0]),
            (next.path(), &tb, &boris, &right[0], &left[0]),
        ] {
            let reader = Reader {
                root: dir,
                login,
                account,
                own,
                foreign,
            };
            scope.spawn(move || reader.check(base, rounds).unwrap());
        }
        backup::create(path, &copy).unwrap()
    });
    assert!(
        files() == before,
        "После чтения изменился набор или размер локальных файлов"
    );
    compare_snapshots(root.path(), path, &report).unwrap();
    meter.verify().unwrap();
}
