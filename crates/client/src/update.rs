//! Ядро проверки и установки обновлений клиента.
//!
//! Релиз в GitHub содержит два служебных актива: `manifest.json` (версия,
//! заметки, список активов) и `manifest.minisig` — minisign-подпись манифеста.
//! Публичный ключ релизов вшит в бинарник (`update/release.pub`), поэтому
//! клиент принимает только подписанные манифесты.
//!
//! Патчи — zstd-фреймы «patch-from»: словарь сжатия — байты текущего exe,
//! так что патч разворачивается только поверх ожидаемой версии.
//!
//! Сетевые функции (`run_check`, `download_and_install`) блокирующие (ureq):
//! вызывающий код уходит с async-потока через `spawn_blocking`, как в `session`.

use std::fs;
use std::io;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use minisign_verify::{PublicKey, Signature};
use zstd::bulk::Decompressor;

/// Публичный ключ релизов; base64 — последняя непустая строка файла.
const RELEASE_PUBLIC_KEY: &str = include_str!("update/release.pub");

/// Адрес последнего релиза в GitHub API.
pub const UPDATE_API_URL: &str = "https://api.github.com/repos/kiortir/bazaar/releases/latest";

/// Версия работающего клиента — «текущая» для всех сравнений.
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Активы релиза с манифестом и его подписью.
const MANIFEST_ASSET: &str = "manifest.json";
const SIGNATURE_ASSET: &str = "manifest.minisig";

/// Таймаут запросов к API и мелких файлов (манифест, подпись).
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// Таймаут скачивания полного exe или патча.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Заголовки запросов к GitHub API.
const USER_AGENT: &str = concat!("kiotalk/", env!("CARGO_PKG_VERSION"));
const GITHUB_ACCEPT: &str = "application/vnd.github+json";

/// Предложение обновления — то, что показывается пользователю.
#[derive(Clone, Debug)]
pub struct UpdateOffer {
    pub version: String,
    pub notes: Option<String>,
}

/// Состояние обновления в окне: машина от тихой проверки до перезапуска. Живёт в
/// `App` всю жизнь приложения; диалог рисуется для всех состояний, кроме `Idle`.
#[derive(Clone, Debug)]
pub enum UpdateUi {
    /// Обновлений нет: окно ничего не рисует.
    Idle,
    /// Нашёлся более новый релиз: диалог предлагает «Обновить» и «Позже».
    Offer(UpdateOffer),
    /// Скачивание и установка идут: диалог без кнопок, исход придёт событием.
    Installing(UpdateOffer),
    /// Новый exe на месте прежнего: диалог предлагает перезапуск.
    Installed,
}

/// Манифест релиза (`manifest.json`), подписанный ключом релизов.
#[derive(Debug, Deserialize)]
pub struct Manifest {
    pub version: String,
    /// Момент сборки (unix-секунды): пишет CI, клиент читает как необязательный.
    #[serde(default)]
    pub timestamp: Option<u64>,
    pub notes: Option<String>,
    pub assets: Vec<Asset>,
}

/// Актив релиза: полный exe или патч от предыдущей версии.
#[derive(Debug, Deserialize)]
pub struct Asset {
    pub kind: AssetKind,
    pub name: String,
    pub sha256: String,
    pub size: u64,
    /// Для патча: версия, поверх которой патч применяется.
    pub from: Option<String>,
    /// Для патча: sha256 развёрнутого целевого exe.
    pub target_sha256: Option<String>,
    /// Для патча: размер развёрнутого целевого exe.
    pub target_size: Option<u64>,
}

/// Вид актива: полный exe или патч.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum AssetKind {
    Full,
    Patch,
}

/// Ошибка слоя обновлений; наружу идёт только через логи и тихие отказы.
#[derive(Debug)]
pub enum UpdateError {
    NoRelease,
    Http(String),
    BadManifest(String),
    BadSignature,
    BadSha256,
    Io(String),
}

/// Покомпонентное числовое сравнение версий: `0.1.10` новее `0.1.9`.
/// Отсутствующие компоненты считаются нулями, поэтому `0.1.0` не новее `0.1`;
/// нечисловая версия никуда не новее.
#[must_use]
pub fn is_newer(current: &str, candidate: &str) -> bool {
    let (Some(current), Some(candidate)) = (numeric_version(current), numeric_version(candidate)) else {
        return false;
    };
    for index in 0..current.len().max(candidate.len()) {
        let here = current.get(index).copied().unwrap_or(0);
        let there = candidate.get(index).copied().unwrap_or(0);
        if here != there {
            return there > here;
        }
    }
    false
}

fn numeric_version(version: &str) -> Option<Vec<u64>> {
    let mut parts = Vec::new();
    for chunk in version.split('.') {
        parts.push(chunk.parse().ok()?);
    }
    Some(parts)
}

/// Разбирает байты `manifest.json`.
///
/// # Errors
///
/// `UpdateError::BadManifest` — байты не JSON или не той формы.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, UpdateError> {
    serde_json::from_slice(bytes).map_err(|error| UpdateError::BadManifest(error.to_string()))
}

/// Проверяет minisign-подпись манифеста вшитым ключом релизов.
///
/// `signature` — полный текст файла `manifest.minisig` (формат minisign:
/// комментарии и две base64-строки). Успех — только строгая проверка: и сама
/// подпись, и подпись trusted-комментария должны сойтись.
#[must_use]
pub fn verify_signature(manifest: &[u8], signature: &str) -> bool {
    let Some(key) = release_public_key() else {
        return false;
    };
    let Ok(signature) = Signature::decode(signature) else {
        return false;
    };
    // Строгий режим minisign-verify: проверяются и подпись данных, и подпись
    // trusted-комментария; legacy-подписи (без pre-hash) не принимаются.
    key.verify(manifest, &signature, false).is_ok()
}

/// Публичный ключ релизов из вшитого файла: base64 — последняя непустая строка.
fn release_public_key() -> Option<PublicKey> {
    let key_b64 = RELEASE_PUBLIC_KEY.lines().rev().find(|line| !line.trim().is_empty())?;
    PublicKey::from_base64(key_b64.trim()).ok()
}

/// SHA-256 байтов, hex в нижнем регистре.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Предложение обновления: только если версия манифеста новее `current`.
#[must_use]
pub fn offer(manifest: &Manifest, current: &str) -> Option<UpdateOffer> {
    is_newer(current, &manifest.version).then(|| UpdateOffer {
        version: manifest.version.clone(),
        notes: manifest.notes.clone(),
    })
}

/// Чистый хвост сетевого слоя: подпись + разбор + предложение. Любой сбой —
/// тихий `None`: проверка обновлений не должна шуметь из-за сети или ключей.
#[must_use]
pub fn offer_from_release(manifest_bytes: &[u8], signature_text: &str) -> Option<UpdateOffer> {
    offer_to(manifest_bytes, signature_text, CLIENT_VERSION)
}

/// То же для заданной текущей версии: фикстура релиза подписана ключом
/// выпуска, поэтому тесты не могут перевыпустить её под новую версию пакета.
fn offer_to(manifest_bytes: &[u8], signature_text: &str, current: &str) -> Option<UpdateOffer> {
    verified_manifest(manifest_bytes, signature_text)
        .ok()
        .and_then(|manifest| offer(&manifest, current))
}

/// Чем обновляться: патч от текущей версии, иначе полный exe, иначе ничего.
#[must_use]
pub fn plan<'a>(manifest: &'a Manifest, current: &str) -> Option<&'a Asset> {
    manifest
        .assets
        .iter()
        .find(|asset| asset.kind == AssetKind::Patch && asset.from.as_deref() == Some(current))
        .or_else(|| manifest.assets.iter().find(|asset| asset.kind == AssetKind::Full))
}

/// Разворачивает zstd-патч поверх байтов текущего exe (patch-from).
///
/// Размер цели берётся из заголовка фрейма (content size): его пишет
/// `zstd::bulk::Compressor` при сборке патча; фрейм без размера — отказ.
///
/// # Errors
///
/// `UpdateError::Io` — заголовок фрейма не читается, в фрейме нет размера
/// цели или развёртывание не удалось (словарь не тот, патч повреждён).
pub fn apply_patch(patch: &[u8], current_exe: &[u8]) -> Result<Vec<u8>, UpdateError> {
    let unpack = |error: io::Error| UpdateError::Io(format!("патч не развернулся: {error}"));
    let target_size = zstd::zstd_safe::get_frame_content_size(patch)
        .map_err(|error| UpdateError::Io(format!("заголовок патча не читается: {error}")))?
        .and_then(|size| usize::try_from(size).ok())
        .ok_or_else(|| UpdateError::Io("в zstd-фрейме патча нет размера цели".into()))?;
    let mut decompressor =
        Decompressor::with_dictionary(current_exe).map_err(|error| UpdateError::Io(error.to_string()))?;
    decompressor.decompress(patch, target_size).map_err(unpack)
}

/// Пути танца установки: `<exe>.new` и `<exe>.old`.
#[must_use]
pub fn install_paths(exe: &Path) -> (PathBuf, PathBuf) {
    let mut new_path = exe.as_os_str().to_owned();
    new_path.push(".new");
    let mut old_path = exe.as_os_str().to_owned();
    old_path.push(".old");
    (PathBuf::from(new_path), PathBuf::from(old_path))
}

/// Установка: записать `<exe>.new`, переименовать `exe → <exe>.old`, затем
/// `<exe>.new → exe`. Если второй rename не удался — вернуть старый exe на
/// место и сообщить об ошибке: без обновления, но и без сломанного клиента.
///
/// # Errors
///
/// `UpdateError::Io` — запись `<exe>.new` или один из rename не удались.
pub fn install(new_exe: &[u8], exe: &Path) -> Result<(), UpdateError> {
    let (new_path, old_path) = install_paths(exe);
    let io_of = |what: String, error: io::Error| UpdateError::Io(format!("{what}: {error}"));

    fs::write(&new_path, new_exe).map_err(|error| io_of(format!("запись {}", new_path.display()), error))?;
    if let Err(error) = fs::rename(exe, &old_path) {
        let _ = fs::remove_file(&new_path);
        return Err(io_of(
            format!("rename {} → {}", exe.display(), old_path.display()),
            error,
        ));
    }
    if let Err(error) = fs::rename(&new_path, exe) {
        // Откат: старый exe обязан вернуться на место, иначе клиент сломан.
        let _ = fs::rename(&old_path, exe);
        let _ = fs::remove_file(&new_path);
        return Err(io_of(
            format!("rename {} → {}", new_path.display(), exe.display()),
            error,
        ));
    }
    Ok(())
}

/// Удаляет `<exe>.old` после успешного обновления. Best-effort: неудача
/// игнорируется, мусорный файл работе не мешает.
pub fn cleanup_old(exe: &Path) {
    let (_, old_path) = install_paths(exe);
    let _ = fs::remove_file(old_path);
}

/// Перезапуск: запустить новый экземпляр с теми же аргументами и завершить
/// текущий процесс.
#[expect(
    clippy::exit,
    reason = "restart() по определению завершает процесс, выпустив новый экземпляр"
)]
pub fn restart() {
    if let Ok(exe) = std::env::current_exe() {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        // Диагностика на случай, когда новый экземпляр не поднялся: процесс всё
        // равно завершится, и без записи в журнал причины не останется.
        if let Err(error) = std::process::Command::new(&exe).args(args).spawn() {
            log::warn!("новый экземпляр клиента не запустился: {error}");
        }
    }
    std::process::exit(0);
}

/// Итог тихой проверки: предложение обновления, если вышел более новый релиз.
///
/// Блокирующая сеть (ureq) — вызывать под `spawn_blocking`. Любой сбой —
/// `None`: обновление не критичный путь, промолчать лучше, чем мешать работе.
#[must_use]
pub fn run_check(api_url: &str) -> Option<UpdateOffer> {
    let (manifest_bytes, signature_text) = fetch_manifest_pair(api_url).ok()?;
    offer_from_release(&manifest_bytes, &signature_text)
}

/// Скачать и установить обновление. Блокирующая сеть (ureq) — вызывать под
/// `spawn_blocking`.
///
/// Если план выбрал патч и он сошёлся (sha256, размер цели) — ставить его;
/// любой сбой патча означает откат к полному exe.
///
/// # Errors
///
/// `UpdateError::Http` — сетевые сбои; `BadSignature`/`BadManifest` —
/// манифест не прошёл подпись или разбор; `BadSha256` — актив не сошёлся
/// контрольной суммой; `NoRelease` — в манифесте нет подходящего актива;
/// `Io` — файловые операции. Несовпадение sha256 скачанного патча или его
/// цели уводит на полный exe, наружу попадает уже его сбой.
pub fn download_and_install(api_url: &str, _offer: &UpdateOffer) -> Result<(), UpdateError> {
    let assets = fetch_release_assets(api_url)?;
    let dir = update_dir().map_err(|error| UpdateError::Io(error.to_string()))?;
    let (manifest_bytes, signature_text) = download_manifest_pair(&dir, &assets)?;
    let manifest = verified_manifest(&manifest_bytes, &signature_text)?;
    let exe_path = std::env::current_exe().map_err(|error| UpdateError::Io(error.to_string()))?;
    let chosen = plan(&manifest, CLIENT_VERSION).ok_or(UpdateError::NoRelease)?;
    match install_asset(&dir, &assets, chosen, &exe_path) {
        Ok(()) => Ok(()),
        // Любой сбой патча — достоверный полный exe вместо него.
        Err(patch_error) if chosen.kind == AssetKind::Patch => {
            log::warn!("патч не подошёл ({patch_error:?}), ставлю полный exe");
            let full = manifest
                .assets
                .iter()
                .find(|asset| asset.kind == AssetKind::Full)
                .ok_or(UpdateError::NoRelease)?;
            install_asset(&dir, &assets, full, &exe_path)
        }
        Err(error) => Err(error),
    }
}

/// Скачивает выбранный планом актив, проверяет sha256 и ставит его.
///
/// Для патча: развернуть поверх текущего exe и сверить `target_sha256`.
fn install_asset(dir: &Path, assets: &[ReleaseAsset], asset: &Asset, exe_path: &Path) -> Result<(), UpdateError> {
    let bytes = download_asset(dir, assets, &asset.name)?;
    // Сумма в манифесте пишет CI; hex сравнивается без учёта регистра.
    if !sha256_hex(&bytes).eq_ignore_ascii_case(&asset.sha256) {
        return Err(UpdateError::BadSha256);
    }
    match asset.kind {
        AssetKind::Full => install(&bytes, exe_path),
        AssetKind::Patch => {
            let current_exe = fs::read(exe_path).map_err(|error| UpdateError::Io(error.to_string()))?;
            let new_exe = apply_patch(&bytes, &current_exe)?;
            if asset
                .target_sha256
                .as_ref()
                .is_some_and(|expected| !sha256_hex(&new_exe).eq_ignore_ascii_case(expected))
            {
                return Err(UpdateError::BadSha256);
            }
            install(&new_exe, exe_path)
        }
    }
}

/// Ответ GitHub API со списком активов релиза.
#[derive(Deserialize)]
struct Release {
    assets: Vec<ReleaseAsset>,
}

/// Актив релиза GitHub: имя и ссылка на скачивание.
#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
}

fn fetch_release_assets(api_url: &str) -> Result<Vec<ReleaseAsset>, UpdateError> {
    let release: Release = serde_json::from_slice(&http_get_bytes(api_url, QUERY_TIMEOUT)?)
        .map_err(|error| UpdateError::Http(format!("ответ GitHub не JSON: {error}")))?;
    Ok(release.assets)
}

/// GET с заголовками GitHub API; тело ответа байтами.
fn http_get_bytes(url: &str, timeout: Duration) -> Result<Vec<u8>, UpdateError> {
    let response = ureq::get(url)
        .timeout(timeout)
        .set("User-Agent", USER_AGENT)
        .set("Accept", GITHUB_ACCEPT)
        .call();
    match response {
        Ok(response) => {
            let mut bytes = Vec::new();
            response
                .into_reader()
                .read_to_end(&mut bytes)
                .map_err(|error| UpdateError::Http(error.to_string()))?;
            Ok(bytes)
        }
        Err(ureq::Error::Status(code, _)) => Err(UpdateError::Http(format!("HTTP {code}"))),
        Err(error) => Err(UpdateError::Http(error.to_string())),
    }
}

/// Каталог загрузок обновлений: `<data_local>/kiotalk/update/`; создаётся рекурсивно.
fn update_dir() -> io::Result<PathBuf> {
    let data_local = dirs::data_local_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "нет каталога локальных данных"))?;
    let dir = data_local.join("kiotalk").join("update");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Скачать актив по имени в каталог загрузок, вернуть его байты. Прежние загрузки
/// каталога убираются перед скачиванием, чтобы он не копил устаревшие файлы.
fn download_asset(dir: &Path, assets: &[ReleaseAsset], name: &str) -> Result<Vec<u8>, UpdateError> {
    let url = assets
        .iter()
        .find(|asset| asset.name == name)
        .map(|asset| asset.browser_download_url.as_str())
        .ok_or_else(|| UpdateError::Http(format!("в релизе нет актива {name}")))?;
    cleanup_download_dir(dir);
    let bytes = http_get_bytes(url, DOWNLOAD_TIMEOUT)?;
    fs::write(dir.join(name), &bytes).map_err(|error| UpdateError::Io(error.to_string()))?;
    Ok(bytes)
}

/// Убирает устаревшие файлы каталога загрузок. Best-effort: не снявшийся файл
/// загрузке не мешает, а каталог — не мусорка скачанных когда-то активов.
fn cleanup_download_dir(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let _ = fs::remove_file(entry.path());
    }
}

/// Манифест и подпись релиза из сети: список активов, каталог загрузок, оба файла.
fn fetch_manifest_pair(api_url: &str) -> Result<(Vec<u8>, String), UpdateError> {
    let assets = fetch_release_assets(api_url)?;
    let dir = update_dir().map_err(|error| UpdateError::Io(error.to_string()))?;
    download_manifest_pair(&dir, &assets)
}

/// Манифест и подпись из уже известных активов релиза; подпись — текстом
/// (не UTF-8 — `BadManifest`).
fn download_manifest_pair(dir: &Path, assets: &[ReleaseAsset]) -> Result<(Vec<u8>, String), UpdateError> {
    let manifest_bytes = download_asset(dir, assets, MANIFEST_ASSET)?;
    let signature_bytes = download_asset(dir, assets, SIGNATURE_ASSET)?;
    let signature_text = std::str::from_utf8(&signature_bytes)
        .map_err(|error| UpdateError::BadManifest(format!("manifest.minisig не текст: {error}")))?
        .to_owned();
    Ok((manifest_bytes, signature_text))
}

/// Манифест из скачанных байтов: подпись + разбор.
fn verified_manifest(manifest_bytes: &[u8], signature_text: &str) -> Result<Manifest, UpdateError> {
    if !verify_signature(manifest_bytes, signature_text) {
        return Err(UpdateError::BadSignature);
    }
    parse_manifest(manifest_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Фикстура манифеста релиза 0.2.0: полный exe и патч от 0.1.0.
    /// Байты этой константы подписаны rsign-ом; подписи — SIG_-константы ниже.
    const MANIFEST: &str = r#"{"version":"0.2.0","timestamp":1796342400,"notes":"Что нового: zstd-патчи, подписи манифеста, тихая проверка обновлений.","assets":[{"kind":"full","name":"kiotalk-0.2.0-win-x64.exe","sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","size":11018240},{"kind":"patch","name":"kiotalk-0.1.0-to-0.2.0-win-x64.zpatch","sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad","size":131072,"from":"0.1.0","target_sha256":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f","target_size":11020224}]}"#;

    /// Та же фикстура с версией, НЕ новее текущей (0.1.0 крейта): тихий отказ.
    const MANIFEST_SAME: &str = r#"{"version":"0.1.0","timestamp":1796342400,"notes":"Что нового: zstd-патчи, подписи манифеста, тихая проверка обновлений.","assets":[{"kind":"full","name":"kiotalk-0.2.0-win-x64.exe","sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","size":11018240},{"kind":"patch","name":"kiotalk-0.1.0-to-0.2.0-win-x64.zpatch","sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad","size":131072,"from":"0.1.0","target_sha256":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f","target_size":11020224}]}"#;

    /// Подпись MANIFEST ключом релизов: полный текст manifest.minisig.
    const SIGNATURE_OK: &str = concat!(
        "untrusted comment: kiotalk manifest signature\n",
        "RURWu51Rl4t/itxygRH3JTBSVUxfsBII3QzGDPTb4A59doHhpw/B/NdwFJF80oo/QPq2YA9ROJFMeZvjjhApTvjvGDq9qsvxoQw=\n",
        "trusted comment: kiotalk manifest 0.2.0\n",
        "kgaSINJo2+bhv+Sb6rnqQwNC7+5XVeeQLdn6MNQIBt6Kaqa/tWUCgfKDENC8rBi2v2FEo+RBxbIFQYsG5bguCg==",
    );

    /// Подпись MANIFEST чужой (тестовой) парой: должна быть отвергнута.
    const SIGNATURE_WRONG_KEY: &str = concat!(
        "untrusted comment: kiotalk manifest signature\n",
        "RUS89OGxFCFae7jLXyGXx3DGTL0OKYhfOAPQoSjENUFjjQIRkxloUHWIpK/Jl7KoBbdQ8af+0e7+B5AXRWJ+CWFQNKCLBaN4sQ8=\n",
        "trusted comment: kiotalk manifest 0.2.0\n",
        "LvZWEql3r8kl3blo9Ddt//uDv1Oiiy+ibSYbTyi0WB4ZpTYnSslbgndeOddbFCmSOPZex3HPee9ckQrB4aJ4DQ==",
    );

    /// Подпись `MANIFEST_SAME` ключом релизов: версия не новее — тихий отказ.
    const SIGNATURE_SAME: &str = concat!(
        "untrusted comment: kiotalk manifest signature\n",
        "RURWu51Rl4t/ilaKwyh2n0z3rrn9QOpWcbTTnAS7BwaoOaeegbgDo4uFZ0SLsV0s/1qeqc+trgry7qPY5RC2dKMUYIH9mRQiJQ8=\n",
        "trusted comment: kiotalk manifest 0.1.0\n",
        "pL6iRkHJ8QKFKt7QbMkWVJVc8JyJV07O1BK+zgf7xRifAUlqPA6lRJxEdM2K30wzmG+fYyuHJX43pAUz0TsvCQ==",
    );

    #[test]
    fn is_newer_cases() {
        assert!(is_newer("0.1.0", "0.1.1"));
        // Покомпонентно 10 > 9; строковое сравнение дало бы обратное.
        assert!(is_newer("0.1.9", "0.1.10"));
        assert!(!is_newer("0.1.10", "0.1.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1"));
    }

    #[test]
    fn parse_manifest_ok() {
        let manifest = parse_manifest(MANIFEST.as_bytes()).unwrap();
        assert_eq!(manifest.version, "0.2.0");
        assert_eq!(manifest.timestamp, Some(1_796_342_400));
        assert_eq!(manifest.assets.len(), 2);
        assert_eq!(manifest.assets[0].kind, AssetKind::Full);
        assert_eq!(manifest.assets[0].size, 11_018_240);
        assert_eq!(manifest.assets[1].kind, AssetKind::Patch);
        assert_eq!(manifest.assets[1].from.as_deref(), Some("0.1.0"));
        assert!(manifest.assets[1].target_sha256.is_some());
        assert_eq!(manifest.assets[1].target_size, Some(11_020_224));
    }

    #[test]
    fn parse_manifest_bad_json() {
        let error = parse_manifest(b"{\"version\":").unwrap_err();
        assert!(matches!(error, UpdateError::BadManifest(_)));
    }

    #[test]
    fn verify_signature_ok() {
        assert!(verify_signature(MANIFEST.as_bytes(), SIGNATURE_OK));
    }

    #[test]
    fn verify_signature_wrong_key_rejected() {
        assert!(!verify_signature(MANIFEST.as_bytes(), SIGNATURE_WRONG_KEY));
    }

    #[test]
    fn sha256_hex_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn patch_roundtrip() {
        let old: Vec<u8> = (0..64 * 1024).map(|i| u8::try_from(i % 251).unwrap()).collect();
        let mut new = old.clone();
        new[..1024].fill(7);
        let mut compressor = zstd::bulk::Compressor::with_dictionary(3, &old).unwrap();
        let patch = compressor.compress(&new).unwrap();
        let restored = apply_patch(&patch, &old).unwrap();
        assert_eq!(restored, new);
    }

    #[test]
    fn offer_not_newer_none() {
        let manifest = parse_manifest(MANIFEST_SAME.as_bytes()).unwrap();
        assert!(offer(&manifest, "0.1.0").is_none());
    }

    #[test]
    fn offer_newer_some() {
        let manifest = parse_manifest(MANIFEST.as_bytes()).unwrap();
        let offer = offer(&manifest, "0.1.0").unwrap();
        assert_eq!(offer.version, "0.2.0");
        assert_eq!(
            offer.notes.as_deref(),
            Some("Что нового: zstd-патчи, подписи манифеста, тихая проверка обновлений.")
        );
    }

    #[test]
    fn offer_from_release_silent_on_failure() {
        // Фикстура — релиз 0.2.0, текущая версия в тесте всегда 0.1.0.
        let offer_from_release = |m: &[u8], s: &str| offer_to(m, s, "0.1.0");
        // Чужая подпись — тихий отказ.
        assert!(offer_from_release(MANIFEST.as_bytes(), SIGNATURE_WRONG_KEY).is_none());
        // Мусор вместо подписи — тихий отказ.
        assert!(offer_from_release(MANIFEST.as_bytes(), "не подпись").is_none());
        // Невалидный JSON даже под валидной подписью — тихий отказ.
        assert!(offer_from_release(b"{\"version\":", SIGNATURE_OK).is_none());
        // Версия не новее текущей — тихий отказ.
        assert!(offer_from_release(MANIFEST_SAME.as_bytes(), SIGNATURE_SAME).is_none());
        // Валидный набор — предложение.
        let offer = offer_from_release(MANIFEST.as_bytes(), SIGNATURE_OK).unwrap();
        assert_eq!(offer.version, "0.2.0");
    }

    #[test]
    fn plan_patch_only_when_base_matches() {
        let manifest = parse_manifest(MANIFEST.as_bytes()).unwrap();
        let chosen = plan(&manifest, "0.1.0").unwrap();
        assert_eq!(chosen.kind, AssetKind::Patch);
        let chosen = plan(&manifest, "0.0.9").unwrap();
        assert_eq!(chosen.kind, AssetKind::Full);
    }

    #[test]
    fn install_and_cleanup_in_temp() {
        let dir = std::env::temp_dir().join(format!("kiotalk-update-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("kiotalk.exe");
        fs::write(&exe, b"old exe bytes").unwrap();

        install(b"new exe bytes", &exe).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new exe bytes");
        assert_eq!(fs::read(dir.join("kiotalk.exe.old")).unwrap(), b"old exe bytes");
        assert!(!dir.join("kiotalk.exe.new").exists());

        cleanup_old(&exe);
        assert!(!dir.join("kiotalk.exe.old").exists());

        fs::remove_dir_all(&dir).unwrap();
    }
}
