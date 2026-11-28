//! Экраны приложения: «Ваши серверы» (`servers`), «Добавить сервер» (`connect`),
//! лобби комнаты (`lobby`), комната (`room`) и общий каркас окна (`shell`).

// Экраны на фасаде: визуальная приёмка в `tests/` собирает их состояния.
pub mod connect;
pub mod lobby;
pub mod room;
pub mod servers;
pub mod shell;
