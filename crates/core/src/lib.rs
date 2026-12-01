// В тестах разворачивать ошибки — норма (conventions.md, раздел 11).
#![cfg_attr(
    test,
    expect(clippy::unwrap_used, reason = "тесты намеренно разворачивают ошибки через unwrap")
)]

pub const APP_NAME: &str = "kiotalk";
/// Папка в «Документах», куда по умолчанию складываются записи.
pub const RECORDINGS_DIR: &str = "Kiotalk";

pub mod files;
pub mod link;
pub mod recording;
pub mod screen;
pub mod service;
pub mod settings;

#[cfg(test)]
mod tests {
    #[test]
    fn app_name_is_kiotalk() {
        assert_eq!(super::APP_NAME, "kiotalk");
    }
}
