//! Установка только по явному действию. В сети получаем подписанное описание,
//! собираем новую версию рядом со старой, проверяем запуск и затем меняем указатель.

mod download;
mod files;
pub(crate) mod inventory;
#[cfg(test)]
mod tests;

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use super::{Catalog, CatalogError, Checkpoint, Profile};
use crate::update;
use files::Store;
pub(crate) use inventory::Inventory;
use kiotalk_asr::{
    bundle::Track,
    process::{Error, Worker},
    protocol::{Backend, Code, Language, Model},
};
use serde::{Deserialize, Serialize};

type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    Busy,
    UnsafePath,
    Network,
    Unpublished,
    Source,
    Signature,
    Expired,
    Changed,
    Corrupt,
    Incompatible,
    Storage,
    NoSpace,
    Cancelled,
    Device,
    Timeout,
    Memory,
    Probe,
    NotInstalled,
    InUse,
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        match e.raw_os_error() {
            Some(112 | 39) => Self::NoSpace,
            Some(32 | 33) => Self::Busy,
            _ => Self::Storage,
        }
    }
}

impl From<CatalogError> for Failure {
    fn from(e: CatalogError) -> Self {
        match e {
            CatalogError::Expired => Self::Expired,
            CatalogError::Signature => Self::Signature,
            CatalogError::Rollback => Self::Changed,
            CatalogError::Incompatible | CatalogError::MissingPackage => Self::Incompatible,
            CatalogError::Invalid => Self::Corrupt,
        }
    }
}

#[derive(Default)]
pub(crate) struct Monitor {
    pub cancel: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
    step: AtomicU8,
}

impl Monitor {
    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(Failure::Cancelled);
        }
        Ok(())
    }
    pub fn progress(&self) -> (u8, u64, u64) {
        (
            self.step.load(Ordering::Relaxed),
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Choice {
    pub backend: Backend,
    pub model: Model,
    pub device: u16,
    pub language: Language,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed {
    index: String,
    signature: String,
}

type Verify = fn(&[u8], &str) -> bool;

impl Signed {
    fn read(&self, verify: Verify, time: u64, prior: Option<&Checkpoint>) -> Result<Catalog> {
        Ok(Catalog::checked(
            self.index.as_bytes(),
            &self.signature,
            time,
            prior,
            verify,
        )?)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Installed {
    slot: String,
    signed: Signed,
    choice: Choice,
    device_name: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    latest: Option<Signed>,
    active: Option<Installed>,
    previous: Option<Installed>,
    purge_weights: bool,
}

pub(crate) enum Action {
    Inspect,
    Refresh,
    Install(Choice, Checkpoint),
    Test,
    Rollback,
    Remove { models: bool },
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .filter(|n| *n > 0)
        .ok_or(Failure::Expired)
}

fn root() -> Result<PathBuf> {
    Ok(dirs::data_local_dir()
        .ok_or(Failure::Storage)?
        .join(kiotalk_core::APP_NAME)
        .join("recognition"))
}

impl Catalog {
    fn select(&self, dir: &Path, choice: Choice) -> Result<Profile> {
        if choice.backend == Backend::Cpu && choice.device != 0 {
            return Err(Failure::Device);
        }
        Ok(self.profile(dir, choice.backend, choice.device, choice.model, choice.language)?)
    }
}

fn allowed(catalog: &Catalog, profile: &Profile) -> Result<()> {
    if profile
        .package
        .files
        .iter()
        .chain(&profile.weights.files)
        .any(|a| catalog.index.revoked_sha256.contains(&a.sha256))
    {
        return Err(Failure::Incompatible);
    }
    Ok(())
}

impl Installed {
    // Срок действия управляет новыми установками. Уже установленная версия
    // работает без сети, если более новый подписанный индекс её не отозвал.
    fn profile(&self, store: &Store, latest: &Catalog, verify: Verify) -> Result<Profile> {
        if !files::valid_slot(&self.slot) {
            return Err(Failure::UnsafePath);
        }
        let dir = store.sets.join(&self.slot);
        let _guard = files::folder(&dir)?;
        let mut profile = self.signed.read(verify, 0, None)?.select(&dir, self.choice)?;
        allowed(latest, &profile)?;
        profile.lease = Some(files::read_file(&dir.join("pin"), false)?);
        Ok(profile)
    }
}

fn worker_error(error: &Error) -> Failure {
    match error {
        Error::Protocol => Failure::Incompatible,
        Error::Worker(Code::Cancelled) => Failure::Cancelled,
        Error::Worker(Code::Timeout) => Failure::Timeout,
        Error::Worker(Code::OutOfMemory) => Failure::Memory,
        Error::Worker(Code::UnsupportedDevice) => Failure::Device,
        Error::Worker(Code::ModelInvalid) => Failure::Corrupt,
        _ => Failure::Probe,
    }
}

fn probe(profile: &Profile, cancel: &AtomicBool) -> Result<String> {
    let mut worker = Worker::start_limited(
        &profile.executable,
        profile.backend,
        profile.model,
        profile.device,
        None,
        cancel,
    )
    .map_err(|e| worker_error(&e))?;
    let answer = worker
        .recognize(&mut Track::check_phrase()?, Language::Ru, cancel, |_| {})
        .map_err(|e| worker_error(&e))?;
    let text = answer.texts().collect::<Vec<_>>().join(" ").to_lowercase();
    if !text.contains("пятниц") || !text.contains("спасибо") {
        return Err(Failure::Probe);
    }
    Ok(worker.hello().device.clone())
}

struct Setup<'a> {
    store: &'a Store,
    available: fn(&Path) -> Result<u64>,
    source: &'a dyn download::Source,
    monitor: &'a Monitor,
    verify: Verify,
    probe: fn(&Profile, &AtomicBool) -> Result<String>,
}

impl Setup<'_> {
    fn test(&self, profile: &Profile) -> Result<String> {
        self.monitor.step.store(2, Ordering::Relaxed);
        let _locks = profile.lock_package(&self.monitor.cancel).map_err(|e| {
            if e == Code::Cancelled {
                Failure::Cancelled
            } else {
                Failure::Corrupt
            }
        })?;
        self.monitor.check()?;
        self.monitor.step.store(3, Ordering::Relaxed);
        let device = (self.probe)(profile, &self.monitor.cancel)?;
        self.monitor.check()?;
        Ok(device)
    }

    fn stage(&self, catalog: &Catalog, signed: &Signed, choice: Choice) -> Result<Installed> {
        let store = self.store;
        let temp = tempfile::Builder::new()
            .prefix("set-")
            .rand_bytes(16)
            .tempdir_in(&store.sets)?;
        let path = temp.keep();
        let slot = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| files::valid_slot(s))
            .ok_or(Failure::UnsafePath)?
            .to_owned();
        let _guard = files::folder(&path)?;
        File::create_new(path.join("pin"))?;
        let profile = catalog.select(&path, choice)?;
        let total = profile.package.download_bytes + profile.weights.download_bytes;
        let needed = inventory::needed(store, &profile)?;
        if (self.available)(&store.root)? < needed {
            return Err(Failure::NoSpace);
        }
        self.monitor.total.store(total, Ordering::Relaxed);
        self.monitor.step.store(1, Ordering::Relaxed);
        for (package, cache, name) in [
            (&profile.package, &store.engines, profile.package.backend.as_str()),
            (&profile.weights, &store.weights, "models"),
        ] {
            let dir = path.join(name);
            fs::create_dir(&dir)?;
            let _sub = files::folder(&dir)?;
            for asset in &package.files {
                let object = cache.join(&asset.sha256);
                download::obtain(
                    self.source,
                    asset,
                    &package.version,
                    &store.partial,
                    &object,
                    self.monitor,
                )?;
                fs::hard_link(object, dir.join(&asset.name))?;
            }
        }
        let device_name = self.test(&profile)?;
        if catalog.index.expires_at <= now()? {
            return Err(Failure::Expired);
        }
        Ok(Installed {
            slot,
            choice,
            signed: signed.clone(),
            device_name,
        })
    }

    fn apply(&self, mut state: State, action: Action) -> Result<()> {
        self.monitor.check()?;
        let latest = state
            .latest
            .as_ref()
            .map(|s| s.read(self.verify, 0, None))
            .transpose()?;
        match action {
            Action::Inspect => return Ok(()),
            Action::Refresh => {
                let signed = download::catalog(self.source, self.monitor)?;
                signed.read(self.verify, now()?, latest.as_ref().map(Catalog::checkpoint))?;
                state.latest = Some(signed);
            }
            Action::Install(choice, expected) => {
                let catalog = latest.as_ref().ok_or(Failure::Changed)?;
                if &expected != catalog.checkpoint() {
                    return Err(Failure::Changed);
                }
                if catalog.index.expires_at <= now()? {
                    return Err(Failure::Expired);
                }
                let signed = state.latest.as_ref().ok_or(Failure::Changed)?;
                let instance = self.stage(catalog, signed, choice)?;
                state.previous = state.active.replace(instance);
                state.purge_weights = false;
            }
            Action::Test | Action::Rollback => {
                let rollback = matches!(action, Action::Rollback);
                let instance = if rollback {
                    state.previous.as_mut()
                } else {
                    state.active.as_mut()
                }
                .ok_or(Failure::NotInstalled)?;
                let profile = instance.profile(self.store, latest.as_ref().ok_or(Failure::Corrupt)?, self.verify)?;
                instance.device_name = self.test(&profile)?;
                if rollback {
                    std::mem::swap(&mut state.active, &mut state.previous);
                }
            }
            Action::Remove { models } => {
                if models {
                    self.store.ensure_idle()?;
                }
                state.active = None;
                state.previous = None;
                state.purge_weights = models;
            }
        }
        self.monitor.check()?;
        self.store.save(&state)?;
        Ok(())
    }

    fn execute(&self, action: Action) -> Result<Inventory> {
        let state = self.store.load()?;
        self.store.recover(&state)?;
        let remove = matches!(action, Action::Remove { .. });
        let installed = matches!(action, Action::Install(..));
        let outcome = self.apply(state, action);
        let committed = self.store.load()?;
        self.store.recover(&committed)?;
        outcome?;
        if remove || installed {
            self.store.collect(&committed)?;
        }
        if remove {
            self.store.clear_partial()?;
        }
        Inventory::read(self.store, &committed, self.verify)
    }
}

pub(crate) fn execute(action: Action, monitor: &Monitor) -> Result<Inventory> {
    let store = Store::open(&root()?)?;
    Setup {
        store: &store,
        available: files::available,
        source: &download::Web::new(),
        monitor,
        verify: update::verify_signature,
        probe,
    }
    .execute(action)
}

pub(crate) fn recover() {
    let Ok(path) = root() else { return };
    if path.is_dir()
        && let Ok(store) = Store::open(&path)
        && let Ok(state) = store.load()
    {
        let removed = store.recover(&state).unwrap_or(false);
        if removed || state.purge_weights {
            let _ = store.collect(&state);
        }
    }
}

impl Profile {
    /// Открывает действующую установку без сети. Удерживает версию, пока профиль
    /// принадлежит заданию. Перед запуском процесса повторно сверяются все файлы.
    /// # Errors
    /// Модуль не установлен, отозван или его каталог повреждён.
    pub fn installed() -> std::result::Result<Self, Code> {
        let open = || -> Result<Self> {
            let store = Store::open(&root()?)?;
            let state = store.load()?;
            let latest = state
                .latest
                .as_ref()
                .ok_or(Failure::NotInstalled)?
                .read(update::verify_signature, 0, None)?;
            state
                .active
                .ok_or(Failure::NotInstalled)?
                .profile(&store, &latest, update::verify_signature)
        };
        open().map_err(|_| Code::ModelInvalid)
    }
}
