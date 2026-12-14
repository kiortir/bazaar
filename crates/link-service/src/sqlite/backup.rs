//! Снимок до миграции. Здесь нельзя вызывать `SqliteStore::open`, который сам обновляет схему.

use std::{collections::BTreeMap, path::Path, time::Duration};

use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use tempfile::NamedTempFile;

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct Report {
    pub version: i64,
    pub rows: BTreeMap<String, i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Ошибка файла. {0}")]
    File(#[from] std::io::Error),
    #[error("Ошибка SQLite. {0}")]
    Database(#[from] rusqlite::Error),
    #[error("Неизвестная версия или структура базы.")]
    Schema,
    #[error("Выберите новое имя без существующей базы и файлов её журнала.")]
    Occupied,
    #[error("Снимок не завершён. Повторите после окончания записи в базу.")]
    Incomplete,
    #[error("Не удалось подтвердить целостность и совпадение данных.")]
    Verification,
}

fn read_only(path: &Path) -> Result<Connection, Error> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(5))?;
    Ok(db)
}

fn inspect(db: &Connection) -> Result<Report, Error> {
    let version = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if !(1..=super::SCHEMA_VERSION).contains(&version) {
        return Err(Error::Schema);
    }
    let mut tables = db.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*'")?;
    let mut rows = BTreeMap::new();
    for name in tables.query_map([], |row| row.get::<_, String>(0))? {
        let name = name?;
        let quoted = name.replace('"', "\"\"");
        let count = db.query_row(&format!("SELECT COUNT(*) FROM \"{quoted}\""), [], |row| row.get(0))?;
        rows.insert(name, count);
    }
    for (since, table) in [
        (1, "servers"),
        (1, "rooms"),
        (2, "accounts"),
        (2, "sessions"),
        (3, "members"),
        (4, "meetings"),
    ] {
        if version >= since && !rows.contains_key(table) {
            return Err(Error::Schema);
        }
    }
    Ok(Report { version, rows })
}

fn check_name(path: &Path) -> Result<(), Error> {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        if Path::new(&name).try_exists()? {
            return Err(Error::Occupied);
        }
    }
    Ok(())
}

/// Копирует зафиксированные страницы `SQLite`, включая журнал WAL. Только новый файл.
///
/// # Errors
/// Открытие, резервирование, проверка целостности или публикация файла не удались.
pub fn create(source: &Path, output: &Path) -> Result<Report, Error> {
    check_name(output)?;
    let tmp = NamedTempFile::new_in(output.parent().ok_or(Error::Occupied)?)?;
    let expected = {
        let mut src = read_only(source)?;
        // Версия, счётчики и backup видят одну и ту же транзакцию чтения.
        let tx = src.transaction()?;
        let expected = inspect(&tx)?;
        let mut dest = Connection::open_with_flags(tmp.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        if !matches!(Backup::new(&tx, &mut dest)?.step(-1)?, StepResult::Done) {
            return Err(Error::Incomplete);
        }
        tx.commit()?;
        dest.execute_batch("PRAGMA journal_mode=DELETE")?;
        expected
    };
    // Заново открываем снимок без записи, уже не удерживая блокировку на источнике.
    {
        let copy = read_only(tmp.path())?;
        let integrity: String = copy.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        if integrity != "ok" || copy.prepare("PRAGMA foreign_key_check")?.exists([])? || inspect(&copy)? != expected {
            return Err(Error::Verification);
        }
    }
    tmp.as_file().sync_all()?;
    check_name(output)?;
    tmp.persist_noclobber(output).map_err(|e| e.error)?;
    Ok(expected)
}

#[cfg(test)]
mod tests;
