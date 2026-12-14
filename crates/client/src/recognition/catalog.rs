//! Подпись проверяется по исходным байтам до разбора JSON. Каталог задаёт
//! плоский список файлов каждой версии. Архивы клиент не исполняет и не распаковывает.

pub(crate) mod install;
#[cfg(test)]
mod tests;

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::Read,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path},
    sync::atomic::{AtomicBool, Ordering},
};

use kiotalk_asr::protocol::{Backend, Code, Language, Model};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

use super::Profile;
use crate::update;

/// Сохраняется локально после успешной проверки. Равная версия допустима
/// только для того же документа.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub version: u64,
    pub sha256: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CatalogError {
    Signature,
    Invalid,
    Expired,
    Rollback,
    Incompatible,
    MissingPackage,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    name: String,
    url: String,
    bytes: u64,
    sha256: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Package {
    id: String,
    version: String,
    os: String,
    arch: String,
    backend: String,
    files: Vec<Asset>,
    download_bytes: u64,
    installed_bytes: u64,
    license: String,
    requirements: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    /// Контрольные суммы файлов, явно отозванных издателем.
    #[serde(default)]
    revoked_sha256: Vec<String>,
    catalog_version: u64,
    expires_at: u64,
    min_client: String,
    protocol: u32,
    packages: Vec<Package>,
}

pub struct Catalog {
    index: Index,
    checkpoint: Checkpoint,
}

fn safe_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().to_ascii_uppercase();
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

impl Package {
    fn valid(&self) -> bool {
        if !safe_name(&self.id)
            || !safe_name(&self.version)
            || self.os != "windows"
            || self.arch != "x86_64"
            || !matches!(self.backend.as_str(), "cpu" | "cuda" | "vulkan" | "weights")
            || self.license.trim().is_empty()
            || self.requirements.iter().any(|s| s.trim().is_empty())
            || !(1..=128).contains(&self.files.len())
        {
            return false;
        }
        let mut names = HashSet::new();
        let mut total = 0u64;
        for asset in &self.files {
            // Только точный HTTPS-источник выпуска, без параметров, альтернативного хоста и путей.
            let url = format!(
                "https://github.com/kiortir/bazaar/releases/download/asr-{}/{}",
                self.version, asset.name
            );
            if !safe_name(&asset.name)
                || !names.insert(asset.name.to_ascii_lowercase())
                || asset.url != url
                || !(1..=4_294_967_296).contains(&asset.bytes)
                || asset.sha256.len() != 64
                || !asset
                    .sha256
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            {
                return false;
            }
            total += asset.bytes;
        }
        let expected = if self.backend == "weights" {
            self.files.len() == 1 && Model::from_weights(&self.files[0].name).is_some()
        } else {
            [
                "kiotalk-asr.exe",
                "kiotalk-engine.dll",
                "whisper.dll",
                "ggml.dll",
                "ggml-base.dll",
            ]
            .iter()
            .all(|f| names.contains(*f))
                && names
                    .iter()
                    .any(|f| f.starts_with("ggml-cpu-") && Path::new(f).extension().is_some_and(|e| e == "dll"))
                && (self.backend == "cpu" || names.contains(&format!("ggml-{}.dll", self.backend)))
        };
        expected && total == self.download_bytes && total == self.installed_bytes
    }
}

impl Catalog {
    /// Время окончания действия каталога и `now_ms` заданы в миллисекундах Unix.
    ///
    /// # Errors
    /// Подпись, версия, срок действия, допустимые источники, состав или размеры расходятся.
    pub fn verify(
        bytes: &[u8],
        signature: &str,
        now_ms: u64,
        previous: Option<&Checkpoint>,
    ) -> Result<Self, CatalogError> {
        Self::checked(bytes, signature, now_ms, previous, update::verify_signature)
    }

    fn checked(
        bytes: &[u8],
        signature: &str,
        now_ms: u64,
        previous: Option<&Checkpoint>,
        verify: impl FnOnce(&[u8], &str) -> bool,
    ) -> Result<Self, CatalogError> {
        if bytes.len() > 1024 * 1024 || signature.len() > 8192 || !verify(bytes, signature) {
            return Err(CatalogError::Signature);
        }
        let index: Index = serde_json::from_slice(bytes).map_err(|_| CatalogError::Invalid)?;
        let checkpoint = Checkpoint {
            version: index.catalog_version,
            sha256: update::sha256_hex(bytes),
        };
        if previous.is_some_and(|old| {
            old.version > checkpoint.version || (old.version == checkpoint.version && old != &checkpoint)
        }) {
            return Err(CatalogError::Rollback);
        }
        if index.expires_at <= now_ms {
            return Err(CatalogError::Expired);
        }
        if index.protocol != 1
            || !index.min_client.split('.').all(|v| v.parse::<u64>().is_ok())
            || update::is_newer(env!("CARGO_PKG_VERSION"), &index.min_client)
        {
            return Err(CatalogError::Incompatible);
        }
        let mut ids = HashSet::new();
        let mut kinds = HashSet::new();
        if index
            .revoked_sha256
            .iter()
            .any(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
            || index.catalog_version == 0
            || index.packages.is_empty()
            || index.packages.iter().any(|p| {
                !p.valid()
                    || !ids.insert(p.id.to_ascii_lowercase())
                    || !kinds.insert(if p.backend == "weights" {
                        &p.files[0].name
                    } else {
                        &p.backend
                    })
            })
        {
            return Err(CatalogError::Invalid);
        }
        Ok(Self { index, checkpoint })
    }

    #[must_use]
    pub fn checkpoint(&self) -> &Checkpoint {
        &self.checkpoint
    }

    /// Выбирает локальный пакет по профилю. Каталог установки задаётся клиентом.
    ///
    /// # Errors
    /// Неполный профиль или недопустимый корневой путь.
    pub fn profile(
        &self,
        root: &Path,
        backend: Backend,
        device: u16,
        model: Model,
        language: Language,
    ) -> Result<Profile, CatalogError> {
        if !root.is_absolute() || root.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(CatalogError::Invalid);
        }
        let backend_id = match backend {
            Backend::Cpu => "cpu",
            Backend::Cuda => "cuda",
            Backend::Vulkan => "vulkan",
        };
        let model_file = model.weights_file();
        let package = self
            .index
            .packages
            .iter()
            .find(|p| p.backend == backend_id)
            .ok_or(CatalogError::MissingPackage)?;
        let weights = self
            .index
            .packages
            .iter()
            .find(|p| p.backend == "weights" && p.files[0].name == model_file)
            .ok_or(CatalogError::MissingPackage)?;
        if package
            .files
            .iter()
            .chain(&weights.files)
            .any(|a| self.index.revoked_sha256.contains(&a.sha256))
        {
            return Err(CatalogError::Incompatible);
        }
        Ok(Profile {
            lease: None,
            executable: root.join(backend_id).join("kiotalk-asr.exe"),
            device,
            model,
            backend,
            language,
            package: package.clone(),
            weights: weights.clone(),
        })
    }
}

fn directory(path: &Path) -> Result<(), Code> {
    let info = path.symlink_metadata().map_err(|_| Code::ModelInvalid)?;
    if !info.is_dir() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Code::ModelInvalid);
    }
    Ok(())
}

fn lock(dir: &Path, asset: &Asset, cancel: &AtomicBool) -> Result<File, Code> {
    let mut input = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir.join(&asset.name))
        .map_err(|_| Code::ModelInvalid)?;
    let info = input.metadata().map_err(|_| Code::ModelInvalid)?;
    if !info.is_file() || info.len() != asset.bytes || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Code::ModelInvalid);
    }
    let mut bytes = vec![0; 256 * 1024];
    let mut sha = Sha256::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Code::Cancelled);
        }
        let count = input.read(&mut bytes).map_err(|_| Code::ModelInvalid)?;
        if count == 0 {
            break;
        }
        sha.update(&bytes[..count]);
    }
    if format!("{:x}", sha.finalize()) != asset.sha256 {
        return Err(Code::ModelInvalid);
    }
    Ok(input)
}

impl Profile {
    pub(super) fn lock_package(&self, cancel: &AtomicBool) -> Result<Vec<File>, Code> {
        let dir = self.executable.parent().ok_or(Code::ModelInvalid)?;
        let root = dir.parent().ok_or(Code::ModelInvalid)?;
        directory(root)?;
        directory(dir)?;
        let models = root.join("models");
        directory(&models)?;
        // ggml ищет модули по маске. Даже один дополнительный файл делает пакет непригодным.
        let names: HashSet<_> = self.package.files.iter().map(|a| a.name.as_str()).collect();
        for entry in fs::read_dir(dir).map_err(|_| Code::ModelInvalid)? {
            let name = entry.map_err(|_| Code::ModelInvalid)?.file_name();
            if !name.to_str().is_some_and(|s| names.contains(s)) {
                return Err(Code::ModelInvalid);
            }
        }
        let mut handles = Vec::new();
        for asset in &self.package.files {
            handles.push(lock(dir, asset, cancel)?);
        }
        handles.push(lock(&models, &self.weights.files[0], cancel)?);
        Ok(handles)
    }
}
