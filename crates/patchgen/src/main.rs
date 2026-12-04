//! CLI `patchgen <old> <new> <out>`: читает старую и новую версии
//! (например, exe текущего релиза и собранный exe нового), строит
//! дельта-патч `patchgen::make_patch` и записывает его в файл.
//! Патч кладётся в релиз рядом с манифестом обновлений.

use std::process::ExitCode;

use patchgen::make_patch;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [old_path, new_path, out_path] = arguments.as_slice() else {
        report("использование: patchgen <old> <new> <out>");
        return ExitCode::from(2);
    };
    match generate(old_path, new_path, out_path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&error.text());
            ExitCode::from(1)
        }
    }
}

/// Строит патч по трём путям: старая версия, новая версия, файл результата.
fn generate(old_path: &str, new_path: &str, out_path: &str) -> Result<(), PatchgenError> {
    let old = std::fs::read(old_path).map_err(|source| PatchgenError::ReadOld {
        path: old_path.into(),
        source,
    })?;
    let new = std::fs::read(new_path).map_err(|source| PatchgenError::ReadNew {
        path: new_path.into(),
        source,
    })?;
    let patch = make_patch(&old, &new);
    std::fs::write(out_path, &patch).map_err(|source| PatchgenError::WritePatch {
        path: out_path.into(),
        source,
    })
}

/// Ошибка, дошедшая до пользователя CLI: чтение входа или запись патча.
#[derive(Debug)]
enum PatchgenError {
    /// Не удалось прочитать старую версию — словарь патча.
    ReadOld { path: String, source: std::io::Error },
    /// Не удалось прочитать новую версию — цель патча.
    ReadNew { path: String, source: std::io::Error },
    /// Не удалось записать файл патча.
    WritePatch { path: String, source: std::io::Error },
}

impl std::fmt::Display for PatchgenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadOld { path, source } => {
                write!(formatter, "не удалось прочитать старую версию «{path}»: {source}")
            }
            Self::ReadNew { path, source } => {
                write!(formatter, "не удалось прочитать новую версию «{path}»: {source}")
            }
            Self::WritePatch { path, source } => {
                write!(formatter, "не удалось записать патч «{path}»: {source}")
            }
        }
    }
}

impl PatchgenError {
    /// Готовый русский текст для человека (Debug — для журнала).
    fn text(&self) -> String {
        self.to_string()
    }
}

/// Единственный выход CLI — строка в stderr; stdout у патчегенератора молчит.
#[expect(
    clippy::print_stderr,
    reason = "назначение инструмента — сообщить об ошибке и вернуть код выхода"
)]
fn report(message: &str) {
    eprintln!("patchgen: {message}");
}
