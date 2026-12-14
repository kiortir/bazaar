//! Закрытые ключи профиля. DPAPI текущего пользователя без запроса через окно.
//! Данные привязаны к адресу службы и учётной записи также внутри шифротекста.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    ptr,
};

use kiotalk_publication::registration::Keys;
use sha2::{Digest, Sha256};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData},
};
use zeroize::{Zeroize, Zeroizing};

const LIMIT: u64 = 16 * 1024;

fn blob(bytes: &mut [u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(io::Error::other)?,
        pbData: bytes.as_mut_ptr(),
    })
}

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Protect,
    Open,
}

pub(super) fn dpapi(operation: Operation, data: &mut [u8], scope: &mut [u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    let input = blob(data)?;
    let entropy = blob(scope)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: обе входные области живут до возвращения DPAPI. Результат получаем
    // в отдельный нулевой дескриптор. Описание и интерфейс не запрашиваем.
    let ok = unsafe {
        match operation {
            Operation::Protect => CryptProtectData(
                &raw const input,
                ptr::null(),
                &raw const entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            ),
            Operation::Open => CryptUnprotectData(
                &raw const input,
                ptr::null_mut(),
                &raw const entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            ),
        }
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if output.pbData.is_null() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: при успехе область cbData выделена DPAPI и принадлежит этому вызову.
    // До LocalFree очищаем даже системную копию. Наружу отдаём только свою.
    let copy = unsafe {
        let bytes = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let copy = Zeroizing::new(bytes.to_vec());
        bytes.zeroize();
        LocalFree(output.pbData.cast());
        copy
    };
    Ok(copy)
}

fn load(path: &Path, scope: &mut [u8]) -> io::Result<Keys> {
    let mut bytes = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let secret = dpapi(Operation::Open, &mut bytes, scope)?;
    Keys::restore(&secret).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// Вызывается после согласования возможностей службы. Повреждённый файл
/// не заменяем новой парой. Одновременные запуски используют победившую запись.
pub(crate) fn open(root: &Path, service: &str, account: &str, create: bool) -> io::Result<Keys> {
    let mut scope = Sha256::new()
        .chain_update(b"kiotalk/device-keys/v1")
        .chain_update([0])
        .chain_update(service.as_bytes())
        .chain_update([0])
        .chain_update(account.as_bytes())
        .finalize();
    let path = root.join(format!("{scope:x}.dpapi"));
    match load(&path, &mut scope) {
        Err(e) if create && e.kind() == io::ErrorKind::NotFound => (),
        result => return result,
    }
    fs::create_dir_all(root)?;
    let keys = Keys::generate();
    let mut input = Zeroizing::new(keys.for_local_protection().to_vec());
    let encrypted = dpapi(Operation::Protect, &mut input, &mut scope)?;
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(&encrypted)?;
    tmp.as_file().sync_all()?;
    match tmp.persist_noclobber(&path) {
        Ok(_) => Ok(keys),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => load(&path, &mut scope),
        Err(e) => Err(e.error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_protects_keys_by_profile_and_never_overwrites_a_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let load = |service, account| open(dir.path(), service, account, true);
        let first = load("https://one", "a").unwrap();
        let path = fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap().path();
        let encrypted = fs::read(&path).unwrap();
        assert!(
            !encrypted
                .windows(32)
                .any(|part| part == &first.for_local_protection()[..32])
        );
        assert_eq!(first.public(), load("https://one", "a").unwrap().public());
        assert_ne!(first.public(), load("https://two", "a").unwrap().public());
        assert_ne!(first.public(), load("https://one", "b").unwrap().public());
        assert!(dpapi(Operation::Open, &mut encrypted.clone(), &mut [0; 32]).is_err());
        fs::write(&path, b"damaged").unwrap();
        assert!(load("https://one", "a").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"damaged");
    }
}
