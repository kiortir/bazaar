//! Показ экрана: публикация своего (захват кадров и отправитель курсора) и приём
//! чужого (просмотр кадров и слой курсора у зрителя).

// Модули `capture`, `cursor`, `view` — часть фасада: их типы замыкают сигнатуры
// `session` (`SessionSink`, `SessionCommand::StartScreenShare`), приёмка E2E
// строит их значения (спека 2026-11-27-e2e).
pub mod capture;
pub mod cursor;
pub(crate) mod sender;
pub mod view;
