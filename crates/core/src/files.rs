//! Файлы, которые нельзя оставить недописанными.

use std::{fs, io, path::Path};

/// Перезаписывает файл целиком: сначала пишет временный файл рядом, затем заменяет им цель.
/// Сбой посреди записи не портит прежнее содержимое и не оставляет временный файл.
/// Если заменить цель не вышло — на Windows её может держать открытой другая программа, —
/// файл перезаписывается на месте.
///
/// # Errors
///
/// Временный файл не записался — `io::Error` записи; цель не заменилась и на месте
/// не перезаписалась — `io::Error` перезаписи.
pub fn replace_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let temporary = path.with_file_name(format!(".{name}.tmp"));
    if let Err(error) = fs::write(&temporary, contents) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if fs::rename(&temporary, path).is_err() {
        let _ = fs::remove_file(&temporary);
        return overwrite_in_place(path, contents);
    }
    Ok(())
}

/// Перезаписывает файл на месте, не создавая новый: на переполненном диске для нового файла
/// может не найтись места. Сбой посреди записи портит содержимое.
///
/// # Errors
///
/// Файл не открылся на запись, запись не удалась или длину не изменили — `io::Error`.
pub fn overwrite_in_place(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = fs::File::options().write(true).open(path)?;
    io::Write::write_all(&mut file, contents)?;
    file.set_len(contents.len() as u64)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// Своё имя на тест: тесты идут параллельно.
    fn temp_path() -> PathBuf {
        let unique = format!(
            "kiotalk-files-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        std::env::temp_dir().join(unique).join("nested").join("data.json")
    }

    #[test]
    fn replace_creates_missing_file_and_leaves_no_temporary() {
        let path = temp_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        replace_file(&path, b"first").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert!(!path.with_file_name(".data.json.tmp").exists());
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn replace_removes_temporary_file_when_it_fails() {
        let path = temp_path();
        // Вместо файла — каталог: заменить его файлом не выйдет ни на одной системе.
        fs::create_dir_all(&path).unwrap();
        assert!(replace_file(&path, b"new").is_err());
        assert!(path.is_dir(), "цель осталась на месте");
        assert!(!path.with_file_name(".data.json.tmp").exists());
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn replace_keeps_old_contents_when_temporary_cannot_be_written() {
        let path = temp_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        replace_file(&path, b"old").unwrap();
        // На месте временного файла — каталог: записать его не выйдет.
        fs::create_dir_all(path.with_file_name(".data.json.tmp")).unwrap();
        assert!(replace_file(&path, b"new").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn overwrite_grows_and_shrinks_in_place() {
        let path = temp_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"old-long-contents").unwrap();
        overwrite_in_place(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        overwrite_in_place(&path, b"longer than before").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"longer than before");
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}
