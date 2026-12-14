//! Настоящие подписи и файловый протокол. Для обычных тестов вместо движка
//! четыре безопасных байта, для отдельного стенда — собранные локально пакеты.
use super::super::tests::release_verify;
use super::*;
use download::{Response, Source};
use minisign_verify::{PublicKey, Signature};
use std::io::{Cursor, Read};

mod resume;

const CHOICE: Choice = Choice {
    backend: Backend::Cpu,
    device: 0,
    model: Model::Base,
    language: Language::Ru,
};
const INDEX: &str = include_str!("../fixtures/index.json");
const SIGNATURE: &str = include_str!("../fixtures/index.minisig");

fn verify(bytes: &[u8], signature: &str) -> bool {
    let key = PublicKey::from_base64(include_str!("../fixtures/key.pub").trim()).unwrap();
    Signature::decode(signature).is_ok_and(|sig| key.verify(bytes, &sig, false).is_ok())
}

fn response(body: impl Read + 'static) -> Response {
    Response {
        body: Box::new(body),
        status: 200,
        tag: Some(r#""first""#.into()),
        range: None,
        length: None,
    }
}

struct Fixture;
impl Source for Fixture {
    fn get(&self, url: &str, partial: Option<(u64, &str)>) -> Result<Response> {
        assert!(partial.is_none());
        let data = if url.ends_with("index.json") {
            INDEX
        } else if url.ends_with(".minisig") {
            SIGNATURE
        } else {
            "demo"
        };
        Ok(response(Cursor::new(data.as_bytes())))
    }
}

fn setup<'a>(store: &'a Store, monitor: &'a Monitor) -> Setup<'a> {
    Setup {
        store,
        monitor,
        source: &Fixture,
        available: files::available,
        verify,
        probe: |_, _| Ok("Проверено".into()),
    }
}

fn install(setup: &Setup<'_>) -> Inventory {
    let hash = setup.execute(Action::Refresh).unwrap().latest.unwrap();
    setup.execute(Action::Install(CHOICE, hash)).unwrap()
}

fn active(store: &Store) -> String {
    store.load().unwrap().active.unwrap().slot
}

#[test]
fn failed_probe_and_cancellation_at_commit_leave_the_old_version_intact() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let monitor = Monitor::default();
    let mut setup = setup(&store, &monitor);
    let view = install(&setup);
    assert_eq!(view.current.unwrap().0, CHOICE);
    let old = active(&store);
    let install = || Action::Install(CHOICE, view.latest.clone().unwrap());
    setup.probe = |_, _| Err(Failure::Probe);
    assert!(matches!(setup.execute(install()), Err(Failure::Probe)));
    assert_eq!(active(&store), old);
    setup.probe = |_, flag| {
        flag.store(true, Ordering::Release);
        Ok("CPU".into())
    };
    assert!(matches!(setup.execute(install()), Err(Failure::Cancelled)));
    assert_eq!(active(&store), old);
    assert_eq!(fs::read_dir(&store.sets).unwrap().count(), 1);
    assert!(matches!(Store::open(root.path()), Err(Failure::Busy)));
}

#[test]
fn rollback_retains_a_busy_version_and_removal_only_purges_models_by_request() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("notes.txt"), "записи").unwrap();
    let store = Store::open(&root.path().join("asr")).unwrap();
    let monitor = Monitor::default();
    let setup = setup(&store, &monitor);
    let view = install(&setup);
    let first = active(&store);
    let hash = view.latest.unwrap();
    let new = Choice {
        language: Language::Auto,
        ..CHOICE
    };
    let view = setup.execute(Action::Install(new, hash)).unwrap();
    assert!(view.rollback.is_some());
    assert_ne!(first, active(&store));
    assert_eq!(view.choices[0].bytes, 0);
    assert_eq!(fs::read_dir(&store.weights).unwrap().count(), 1);
    setup.execute(Action::Rollback).unwrap();
    assert_eq!(first, active(&store));
    let state = store.load().unwrap();
    let index = state.latest.unwrap().read(verify, 0, None).unwrap();
    let held = state.active.unwrap().profile(&store, &index, verify).unwrap();
    assert!(matches!(
        setup.execute(Action::Remove { models: true }),
        Err(Failure::InUse)
    ));
    assert_eq!(active(&store), first);
    let result = setup.execute(Action::Remove { models: false }).unwrap();
    assert!(result.current.is_none() && result.rollback.is_none());
    assert!(held.executable.exists());
    drop(held);
    setup.execute(Action::Inspect).unwrap();
    assert_eq!(fs::read_dir(&store.sets).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&store.weights).unwrap().count(), 1);
    setup.execute(Action::Remove { models: true }).unwrap();
    assert_eq!(fs::read_dir(&store.weights).unwrap().count(), 0);
    assert_eq!(fs::read_to_string(root.path().join("notes.txt")).unwrap(), "записи");
}

#[test]
fn stale_catalog_and_corrupt_package_cannot_be_activated_and_orphans_are_cleaned() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let monitor = Monitor::default();
    let setup = setup(&store, &monitor);
    let mut hash = install(&setup).latest.unwrap();
    hash.version -= 1;
    assert!(matches!(
        setup.execute(Action::Install(CHOICE, hash)),
        Err(Failure::Changed)
    ));
    let old = active(&store);
    let orphan = store.sets.join("set-1234567890abcdef");
    fs::create_dir_all(orphan.join("cpu")).unwrap();
    fs::write(orphan.join("cpu/unfinished.dll"), b"demo").unwrap();
    let exe = store.sets.join(&old).join("cpu/kiotalk-asr.exe");
    fs::write(exe, b"evil").unwrap();
    assert!(matches!(setup.execute(Action::Test), Err(Failure::Corrupt)));
    assert_eq!(active(&store), old);
    assert!(!orphan.exists());
}

#[test]
fn storage_exhaustion_before_an_update_keeps_the_old_installation() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let monitor = Monitor::default();
    let mut setup = setup(&store, &monitor);
    let view = install(&setup);
    let old = active(&store);
    setup.available = |_| Ok(0);
    assert!(matches!(
        setup.execute(Action::Install(CHOICE, view.latest.unwrap())),
        Err(Failure::NoSpace)
    ));
    assert_eq!(active(&store), old);
    assert_eq!(fs::read_dir(&store.sets).unwrap().count(), 1);
}

#[test]
fn failed_refresh_does_not_replace_trusted_metadata_or_break_an_offline_test() {
    struct Bad;
    impl Source for Bad {
        fn get(&self, _: &str, _: Option<(u64, &str)>) -> Result<Response> {
            Ok(response(Cursor::new(b"wrong")))
        }
    }
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let monitor = Monitor::default();
    let mut setup = setup(&store, &monitor);
    let latest = install(&setup).latest;
    setup.source = &Bad;
    assert!(matches!(setup.execute(Action::Refresh), Err(Failure::Signature)));
    assert_eq!(setup.execute(Action::Test).unwrap().latest, latest);
}

fn stand() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/asr")
}

#[test]
fn revocation_in_a_later_index_blocks_even_a_previously_verified_package() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let monitor = Monitor::default();
    let setup = setup(&store, &monitor);
    install(&setup);
    let state = store.load().unwrap();
    let mut latest = state.latest.unwrap().read(verify, 0, None).unwrap();
    let active = state.active.unwrap();
    assert!(active.profile(&store, &latest, verify).is_ok());
    latest.index.revoked_sha256.push(update::sha256_hex(b"demo"));
    assert!(matches!(
        active.profile(&store, &latest, verify),
        Err(Failure::Incompatible)
    ));
    assert!(matches!(latest.select(root.path(), CHOICE), Err(Failure::Incompatible)));
}

struct Local {
    catalog: PathBuf,
    /// Имя файла подписи в папке каталога.
    signed: &'static str,
}
impl Local {
    fn test() -> Self {
        Self {
            catalog: stand().join("catalog-test"),
            signed: "index.test.minisig",
        }
    }

    fn release() -> Self {
        Self {
            catalog: stand().join("catalog-release"),
            signed: "index.json.minisig",
        }
    }
}
impl Source for Local {
    fn get(&self, url: &str, _partial: Option<(u64, &str)>) -> Result<Response> {
        let name = url.rsplit('/').next().unwrap();
        assert!(super::super::safe_name(name));
        let file = match name {
            "index.json" => self.catalog.join("index.json"),
            _ if name.ends_with(".minisig") => self.catalog.join(self.signed),
            _ if Model::from_weights(name).is_some() => stand().join("models").join(name),
            _ if url.contains("-cuda-") => stand().join("cuda").join(name),
            _ if url.contains("-vulkan-") => stand().join("vulkan").join(name),
            _ => stand().join("cpu").join(name),
        };
        Ok(response(File::open(file)?))
    }
}

fn stand_setup<'a>(store: &'a Store, monitor: &'a Monitor, source: &'a dyn Source, verify: Verify) -> Setup<'a> {
    Setup {
        store,
        source,
        available: files::available,
        monitor,
        probe,
        verify,
    }
}

fn local_setup<'a>(store: &'a Store, monitor: &'a Monitor, local: &'a Local) -> Setup<'a> {
    stand_setup(store, monitor, local, |bytes, signature| {
        let key = fs::read_to_string(stand().join("catalog-test/test.pub")).unwrap();
        let key = PublicKey::from_base64(key.trim()).unwrap();
        key.verify(bytes, &Signature::decode(signature).unwrap(), false).is_ok()
    })
}

#[test]
#[ignore = "Сборка выпуска: подписанный каталог версии в target/asr/catalog-release"]
fn install_release_cpu_and_check_bundled_phrase_without_network() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let monitor = Monitor::default();
    let local = Local::release();
    let setup = stand_setup(&store, &monitor, &local, release_verify);
    let view = install(&setup);
    assert!(!view.blocked);
    assert_eq!(view.current.unwrap().0, CHOICE);
    assert!(setup.execute(Action::Test).is_ok());
    assert!(
        setup
            .execute(Action::Remove { models: true })
            .unwrap()
            .current
            .is_none()
    );
}

#[test]
#[ignore = "Явный запуск на стенде после проверенной локальной сборки CPU"]
fn install_staged_cpu_and_check_bundled_phrase_without_network() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let monitor = Monitor::default();
    let local = Local::test();
    let setup = local_setup(&store, &monitor, &local);
    let view = install(&setup);
    assert!(!view.blocked);
    assert_eq!(view.current.unwrap().0, CHOICE);
    assert!(setup.execute(Action::Test).is_ok());
    assert!(
        setup
            .execute(Action::Remove { models: true })
            .unwrap()
            .current
            .is_none()
    );
}

#[test]
#[ignore = "Локальный каталог с CUDA, base и large-v3-turbo, подходящая видеокарта"]
fn switch_staged_turbo_reuses_engine_checks_space_and_rolls_back() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let monitor = Monitor::default();
    let local = Local::test();
    let mut setup = local_setup(&store, &monitor, &local);
    let latest = setup.execute(Action::Refresh).unwrap().latest.unwrap();
    let base = Choice {
        backend: Backend::Cuda,
        ..CHOICE
    };
    let turbo = Choice {
        model: Model::LargeV3Turbo,
        ..base
    };
    let view = setup.execute(Action::Install(base, latest.clone())).unwrap();
    let old = active(&store);
    let option = view
        .choices
        .iter()
        .find(|o| o.model == turbo.model && o.backend == turbo.backend)
        .unwrap();
    assert_eq!(option.bytes, 1_624_555_275);
    assert!(option.required > option.bytes);
    setup.available = |_| Ok(1_624_555_275);
    assert!(matches!(
        setup.execute(Action::Install(turbo, latest.clone())),
        Err(Failure::NoSpace)
    ));
    assert_eq!(active(&store), old);
    setup.available = files::available;
    let view = setup.execute(Action::Install(turbo, latest)).unwrap();
    assert_eq!(view.current.unwrap().0, turbo);
    assert_eq!(fs::read_dir(&store.weights).unwrap().count(), 2);
    let restored = setup.execute(Action::Rollback).unwrap();
    assert_eq!(restored.current.unwrap().0, base);
    assert_eq!(active(&store), old);
    setup.execute(Action::Remove { models: true }).unwrap();
}

#[test]
#[ignore = "Локальные пакеты CUDA и Vulkan, тестовая подпись и подходящая видеокарта"]
fn switch_staged_gpu_installations_and_keep_the_last_working_one_on_bad_device() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let install = |backend, device| {
        let monitor = Monitor::default();
        let local = Local::test();
        let setup = local_setup(&store, &monitor, &local);
        let index = setup.execute(Action::Refresh).unwrap().latest.unwrap();
        setup.execute(Action::Install(
            Choice {
                backend,
                device,
                ..CHOICE
            },
            index,
        ))
    };
    let cuda = install(Backend::Cuda, 0).unwrap();
    assert_eq!(cuda.current.unwrap().0.backend, Backend::Cuda);
    let old = active(&store);
    assert!(matches!(install(Backend::Cuda, 63), Err(Failure::Device)));
    assert_eq!(active(&store), old);
    let vulkan = install(Backend::Vulkan, 0).unwrap();
    assert_eq!(vulkan.current.unwrap().0.backend, Backend::Vulkan);
    assert_eq!(fs::read_dir(&store.weights).unwrap().count(), 1);
    let monitor = Monitor::default();
    let local = Local::test();
    let setup = local_setup(&store, &monitor, &local);
    setup.execute(Action::Rollback).unwrap();
    assert_eq!(active(&store), old);
    setup.execute(Action::Remove { models: true }).unwrap();
}
