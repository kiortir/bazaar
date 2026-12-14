//! Только локальный стенд сборки. Ключ существует на время проверки, его
//! закрытая часть не записывается. У клиента нет пути доверия к этому ключу.
use super::super::tests::release_verify;
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use blake2::Blake2b512;
use ed25519_dalek::{Signer, SigningKey};
use rand::rngs::OsRng;
use std::path::PathBuf;

fn test_signature(bytes: &[u8]) -> (String, String) {
    let key = SigningKey::generate(&mut OsRng);
    let id = b"ASR-TEST";
    let public = BASE64.encode([b"Ed".as_slice(), id, &key.verifying_key().to_bytes()].concat());
    let raw = key.sign(&Blake2b512::digest(bytes)).to_bytes();
    let signature = BASE64.encode([b"ED".as_slice(), id, &raw].concat());
    let comment = "local ASR test only";
    let global = BASE64.encode(key.sign(&[raw.as_slice(), comment.as_bytes()].concat()).to_bytes());
    (
        public,
        format!("untrusted comment: test only\n{signature}\ntrusted comment: {comment}\n{global}\n"),
    )
}

fn stand() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/asr")
        .canonicalize()
        .unwrap()
}

fn validate(bytes: &[u8], key: &str, sig: &str, now: u64) -> Result<Catalog, CatalogError> {
    let public = PublicKey::from_base64(key).unwrap();
    Catalog::checked(bytes, sig, now, None, |data, signature| {
        public
            .verify(data, &Signature::decode(signature).unwrap(), false)
            .is_ok()
    })
}

#[test]
fn staging_key_never_grants_production_trust() {
    let (public, signature) = test_signature(BYTES);
    validate(BYTES, &public, &signature, 1).unwrap();
    assert!(matches!(
        Catalog::verify(BYTES, &signature, 1, None),
        Err(CatalogError::Signature)
    ));
    let (other, _) = test_signature(BYTES);
    assert!(matches!(
        validate(BYTES, &other, &signature, 1),
        Err(CatalogError::Signature)
    ));
}

#[test]
fn old_catalog_has_no_turbo_and_signed_upgrade_selects_distinct_weights() {
    let root = tempfile::tempdir().unwrap();
    let previous = signed(BYTES, 1, None).unwrap();
    let select = |catalog: &Catalog, model| catalog.profile(root.path(), Backend::Cpu, 0, model, Language::Ru);
    assert!(matches!(
        select(&previous, Model::LargeV3Turbo),
        Err(CatalogError::MissingPackage)
    ));
    let mut index: serde_json::Value = serde_json::from_slice(BYTES).unwrap();
    index["catalog_version"] = (previous.checkpoint().version + 1).into();
    let packages = index["packages"].as_array_mut().unwrap();
    for model in [Model::Small, Model::LargeV3Turbo] {
        let mut weights = packages[1].clone();
        weights["id"] = model.name().into();
        let file = &mut weights["files"][0];
        file["url"] = file["url"]
            .as_str()
            .unwrap()
            .replace("ggml-base.bin", model.weights_file())
            .into();
        file["name"] = model.weights_file().into();
        packages.push(weights);
    }
    let bytes = serde_json::to_vec(&index).unwrap();
    let (key, sig) = test_signature(&bytes);
    let catalog = validate(&bytes, &key, &sig, 1).unwrap();
    for model in Model::ALL {
        let profile = select(&catalog, model).unwrap();
        assert_eq!(profile.weights.files[0].name, model.weights_file());
    }
    assert!(matches!(
        signed(BYTES, 1, Some(catalog.checkpoint())),
        Err(CatalogError::Rollback)
    ));
    let invalid = String::from_utf8(bytes).unwrap().replace("large-v3-turbo", "unknown");
    let (key, sig) = test_signature(invalid.as_bytes());
    assert!(matches!(
        validate(invalid.as_bytes(), &key, &sig, 1),
        Err(CatalogError::Invalid)
    ));
}

/// Удерживает открытые дескрипторы каждого сочетания движка и модели из каталога.
fn lock_every_pair(catalog: &Catalog, root: &Path) -> usize {
    let cancel = AtomicBool::new(false);
    let mut checked = 0;
    for package in catalog.index.packages.iter().filter(|p| p.backend != "weights") {
        let backend = match package.backend.as_str() {
            "cpu" => Backend::Cpu,
            "cuda" => Backend::Cuda,
            "vulkan" => Backend::Vulkan,
            other => panic!("неизвестный вариант {other}"),
        };
        for weights in catalog.index.packages.iter().filter(|p| p.backend == "weights") {
            let model = Model::from_weights(&weights.files[0].name).unwrap();
            let profile = catalog.profile(root, backend, 0, model, Language::Ru).unwrap();
            let handles = profile.lock_package(&cancel).unwrap();
            assert_eq!(handles.len(), package.files.len() + 1);
            checked += 1;
        }
    }
    checked
}

#[test]
#[ignore = "Сборка выпуска: build-asr -CargoProfile release, publish-asr, подпись ключом обновлений"]
fn release_catalog_is_trusted_and_matches_every_package() {
    let root = stand();
    let dir = root.join("catalog-release");
    let bytes = fs::read(dir.join("index.json")).unwrap();
    let signature = fs::read_to_string(dir.join("index.json.minisig")).unwrap();
    let catalog = Catalog::checked(&bytes, &signature, now_ms(), None, release_verify).unwrap();
    assert!(release_verify(&bytes, &signature));
    let engines = catalog.index.packages.iter().filter(|p| p.backend != "weights").count();
    let weights = catalog.index.packages.len() - engines;
    assert!(engines >= 1 && weights >= 1);
    assert_eq!(lock_every_pair(&catalog, &root), engines * weights);
}

#[test]
#[ignore = "Отдельная сборка scripts/test-asr-catalog.ps1, реальные файлы в target/asr"]
fn staged_packages_match_the_signed_index() {
    let root = stand();
    let dir = root.join("catalog-test");
    let bytes = fs::read(dir.join("index.json")).unwrap();
    let (public, signature) = test_signature(&bytes);
    let catalog = validate(&bytes, &public, &signature, now_ms()).unwrap();
    assert!(matches!(
        Catalog::verify(&bytes, &signature, 1, None),
        Err(CatalogError::Signature)
    ));
    assert!(lock_every_pair(&catalog, &root) > 0);
    fs::write(dir.join("test.pub"), public).unwrap();
    fs::write(dir.join("index.test.minisig"), signature).unwrap();
}
