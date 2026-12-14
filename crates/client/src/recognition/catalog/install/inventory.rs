//! Перечень устройств Windows служит подсказкой. Реальный адаптер и поддержку
//! вычислений подтверждает только проба с выбранным вариантом движка.
use super::super::Package;
use super::{Backend, Checkpoint, Choice, Language, Model, Profile, Result, State, Store, Verify, files, now};
use std::{collections::HashSet, path::Path};
use windows_sys::Win32::Graphics::Gdi::{DISPLAY_DEVICE_MIRRORING_DRIVER, DISPLAY_DEVICEW, EnumDisplayDevicesW};

// Без распаковки и дублирования данных. Старые версии уже учтены свободным местом.
const RESERVE: u64 = 16 * 1024 * 1024;

fn adapters() -> Vec<String> {
    let mut names = Vec::new();
    for index in 0..64 {
        let mut info = DISPLAY_DEVICEW {
            cb: u32::try_from(size_of::<DISPLAY_DEVICEW>()).unwrap_or_default(),
            ..Default::default()
        };
        // SAFETY: null запрашивает адаптеры, размер выставлен до вызова.
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &raw mut info, 0) } == 0 {
            break;
        }
        if info.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER != 0 {
            continue;
        }
        let end = info
            .DeviceString
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(info.DeviceString.len());
        let name = String::from_utf16_lossy(&info.DeviceString[..end]);
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn missing(dir: &Path, partial: &Path, package: &Package) -> Result<u64> {
    let mut distinct = HashSet::new();
    let mut size = 0;
    for asset in &package.files {
        if distinct.insert(&asset.sha256) && files::regular(&dir.join(&asset.sha256))? != Some(asset.bytes) {
            size += asset.bytes - super::download::resumable(partial, asset, &package.version)?;
        }
    }
    Ok(size)
}

pub(super) fn needed(store: &Store, profile: &Profile) -> Result<u64> {
    Ok(missing(&store.engines, &store.partial, &profile.package)?
        + missing(&store.weights, &store.partial, &profile.weights)?
        + RESERVE)
}

pub(crate) struct OptionInfo {
    pub backend: Backend,
    pub model: Model,
    pub bytes: u64,
    pub required: u64,
    pub installed: u64,
    pub version: String,
    pub details: String,
}

pub(crate) struct Inventory {
    pub current: Option<(Choice, String)>,
    pub rollback: Option<String>,
    pub choices: Vec<OptionInfo>,
    pub latest: Option<Checkpoint>,
    pub free: u64,
    pub adapters: Vec<String>,
    pub expired: bool,
    pub blocked: bool,
    pub cached: bool,
}

impl Inventory {
    pub fn recommended(&self) -> Backend {
        let has = |kind| self.choices.iter().any(|o| o.backend == kind);
        if self.adapters.iter().any(|s| s.to_ascii_lowercase().contains("nvidia")) && has(Backend::Cuda) {
            Backend::Cuda
        } else if !self.adapters.is_empty() && has(Backend::Vulkan) {
            Backend::Vulkan
        } else {
            Backend::Cpu
        }
    }

    pub(super) fn read(store: &Store, state: &State, verify: Verify) -> Result<Self> {
        let mut view = Self {
            current: state.active.as_ref().map(|s| (s.choice, s.device_name.clone())),
            rollback: state.previous.as_ref().map(|s| s.device_name.clone()),
            choices: Vec::new(),
            latest: None,
            free: files::available(&store.root)?,
            adapters: adapters(),
            expired: false,
            blocked: false,
            cached: [&store.weights, &store.engines, &store.partial]
                .into_iter()
                .any(|dir| std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some())),
        };
        let Some(signed) = &state.latest else { return Ok(view) };
        let catalog = signed.read(verify, 0, None)?;
        view.latest = Some(catalog.checkpoint().clone());
        view.expired = catalog.index.expires_at <= now()?;
        view.blocked = state
            .active
            .as_ref()
            .is_some_and(|s| s.profile(store, &catalog, verify).is_err());
        for backend in [Backend::Cpu, Backend::Cuda, Backend::Vulkan] {
            for model in Model::ALL {
                let choice = Choice {
                    backend,
                    model,
                    language: Language::Ru,
                    device: 0,
                };
                let Ok(profile) = catalog.select(&store.root, choice) else {
                    continue;
                };
                let engine = &profile.package;
                let weights = &profile.weights;
                let required = needed(store, &profile)?;
                view.choices.push(OptionInfo {
                    backend,
                    model,
                    bytes: required - RESERVE,
                    required,
                    installed: engine.installed_bytes + weights.installed_bytes,
                    version: format!("{} · {}", engine.version, weights.version),
                    details: format!(
                        "{} · {}\n{}",
                        engine.license,
                        weights.license,
                        engine.requirements.join(", ")
                    ),
                });
            }
        }
        Ok(view)
    }
}
