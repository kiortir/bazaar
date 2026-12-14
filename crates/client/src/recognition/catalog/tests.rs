//! Фикстура подписана одноразовым тестовым ключом. Файлы содержат четыре
//! синтетических байта. Тесты никогда не запускают содержимое каталога.

use super::*;
use minisign_verify::{PublicKey, Signature};
mod staged;

const BYTES: &[u8] = include_bytes!("fixtures/index.json");
const SIGNATURE: &str = include_str!("fixtures/index.minisig");
const KEY: &str = include_str!("fixtures/key.pub");

fn signed(bytes: &[u8], now: u64, prior: Option<&Checkpoint>) -> Result<Catalog, CatalogError> {
    Catalog::checked(bytes, SIGNATURE, now, prior, |data, sig| {
        let key = PublicKey::from_base64(KEY.trim()).unwrap();
        key.verify(data, &Signature::decode(sig).unwrap(), false).is_ok()
    })
}

/// Проверка подписи выпущенного каталога — вшитым ключом обновлений. Локальная
/// проба выпуска без закрытого ключа задаёт открытый ключ одноразовой подписи
/// в `KIOTALK_ASR_TEST_PUB`; в выпуске переменная не задаётся.
pub(super) fn release_verify(bytes: &[u8], signature: &str) -> bool {
    match std::env::var("KIOTALK_ASR_TEST_PUB") {
        Ok(key) => PublicKey::from_base64(key.trim())
            .ok()
            .zip(Signature::decode(signature).ok())
            .is_some_and(|(public, signature)| public.verify(bytes, &signature, false).is_ok()),
        Err(_) => update::verify_signature(bytes, signature),
    }
}

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

#[test]
fn exact_bytes_test_key_expiration_and_rollback_are_checked_before_use() {
    let catalog = signed(BYTES, 1, None).unwrap();
    let prior = catalog.checkpoint();
    assert!(signed(BYTES, 1, Some(prior)).is_ok());
    assert!(matches!(
        Catalog::verify(BYTES, SIGNATURE, 1, None),
        Err(CatalogError::Signature)
    ));
    let mut changed = BYTES.to_vec();
    changed.push(b' ');
    assert!(matches!(signed(&changed, 1, None), Err(CatalogError::Signature)));
    assert!(matches!(
        signed(BYTES, 2_000_000_000_000, None),
        Err(CatalogError::Expired)
    ));
    for version in [3, 4] {
        let other = Checkpoint {
            version,
            sha256: "0".repeat(64),
        };
        assert!(matches!(signed(BYTES, 1, Some(&other)), Err(CatalogError::Rollback)));
    }
}

#[test]
fn windows_names_wrong_origin_duplicates_and_lied_sizes_are_rejected() {
    for value in [
        "../a",
        "..\\a",
        "C:foo",
        "\\\\share",
        "COM3.txt",
        "a:b",
        "nul",
        "dir/file",
        "x.",
        "name ",
    ] {
        assert!(!safe_name(value), "{value}");
    }
    let mut package = signed(BYTES, 1, None).unwrap().index.packages.remove(0);
    assert!(package.valid());
    package.installed_bytes += 1;
    assert!(!package.valid());
    package.installed_bytes -= 1;
    let url = package.files[0].url.clone();
    package.files[0].url = url.replace("github.com", "github.com.example");
    assert!(!package.valid());
    package.files[0].url = url;
    let mut duplicate = package.files[0].clone();
    duplicate.name.make_ascii_uppercase();
    duplicate.url = duplicate.url.replace("kiotalk-asr.exe", "KIOTALK-ASR.EXE");
    package.files.push(duplicate);
    package.installed_bytes += 4;
    package.download_bytes += 4;
    assert!(!package.valid());
}

#[test]
fn unsigned_plugin_modified_dll_and_cancelled_verification_block_launch() {
    let root = tempfile::tempdir().unwrap();
    let index = signed(BYTES, 1, None).unwrap();
    let flag = AtomicBool::new(false);
    let profile = index
        .profile(root.path(), Backend::Cpu, 0, Model::Base, Language::Ru)
        .unwrap();
    for (folder, package) in [("cpu", &profile.package), ("models", &profile.weights)] {
        let dir = root.path().join(folder);
        fs::create_dir(&dir).unwrap();
        for asset in &package.files {
            fs::write(dir.join(&asset.name), b"demo").unwrap();
        }
    }
    let lock = profile.lock_package(&flag).unwrap();
    let dll = root.path().join("cpu/whisper.dll");
    assert!(fs::write(&dll, b"evil").is_err());
    drop(lock);
    assert!(matches!(
        profile.lock_package(&AtomicBool::new(true)),
        Err(Code::Cancelled)
    ));
    let extra = root.path().join("cpu/ggml-cpu-extra.dll");
    fs::write(&extra, b"demo").unwrap();
    assert!(matches!(profile.lock_package(&flag), Err(Code::ModelInvalid)));
    fs::remove_file(extra).unwrap();
    fs::write(&dll, b"evil").unwrap();
    assert!(matches!(profile.lock_package(&flag), Err(Code::ModelInvalid)));
}
