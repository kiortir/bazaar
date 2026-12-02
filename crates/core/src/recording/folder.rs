//! Папка записи: свободное место, свежая папка и имена файлов.

use std::{
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use chrono::DateTime;

use super::{MIN_FREE_BYTES, RecordingError};

/// Проверяет, что на диске хватит места для начала записи.
///
/// # Errors
///
/// Свободно меньше `MIN_FREE_BYTES` — `RecordingError::NotEnoughSpace`, в значении —
/// сколько свободно.
pub fn check_free_space(free: u64) -> Result<(), RecordingError> {
    if free < MIN_FREE_BYTES {
        Err(RecordingError::NotEnoughSpace(free))
    } else {
        Ok(())
    }
}

/// Сколько байт доступно пользователю на диске, где лежит `path` или его ближайший существующий предок.
pub(crate) fn free_space(path: &Path) -> io::Result<u64> {
    let mut existing = path;
    while !existing.exists() {
        existing = existing
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "у пути нет существующей части"))?;
    }
    fs2::available_space(existing)
}

/// Папка новой записи: `<дата время> <имя сервера>`; если такая уже есть — с номером в скобках.
pub(crate) fn fresh_folder(parent: &Path, title: &str, started_at: SystemTime) -> Result<PathBuf, RecordingError> {
    let base = folder_name(title, &DateTime::<chrono::Local>::from(started_at));
    (1..=1_000)
        .map(|attempt| {
            parent.join(if attempt == 1 {
                base.clone()
            } else {
                format!("{base} ({attempt})")
            })
        })
        .find(|candidate| !candidate.exists())
        .ok_or_else(|| {
            RecordingError::Folder(
                parent.join(&base),
                io::Error::new(io::ErrorKind::AlreadyExists, "тысяча записей в одну минуту"),
            )
        })
}

/// Имя папки записи по местному времени: `ГГГГ-ММ-ДД ЧЧ.ММ <имя сервера>`.
pub fn folder_name<Tz: chrono::TimeZone>(title: &str, at: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    format!("{} {}", at.format("%Y-%m-%d %H.%M"), safe_file_name(title))
}

/// Имя участника или сервера как имя файла: символы, недопустимые в пути, заменяются на `_`.
#[must_use]
pub fn safe_file_name(name: &str) -> String {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
        "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let cleaned: String = name
        .chars()
        .map(|character| {
            if matches!(character, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || character.is_control() {
                '_'
            } else {
                character
            }
        })
        .collect();
    // Windows не различает регистр в зарезервированных именах и не сохраняет точки в конце.
    let cleaned = cleaned.trim().trim_end_matches('.');
    if cleaned.is_empty() {
        return "Участник".to_string();
    }
    let stem = cleaned.split('.').next().unwrap_or_default();
    if RESERVED.iter().any(|reserved| reserved.eq_ignore_ascii_case(stem)) {
        return format!("_{cleaned}");
    }
    cleaned.to_string()
}
