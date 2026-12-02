//! Интерфейс: палитра и рисование (`theme`), наборы виджетов (`widgets`),
//! тосты (`toasts`) и экраны (`screens`).

// На фасаде: визуальная приёмка в `tests/` собирает состояния экранов через
// эти модули (OW-1). `widgets` — только внутреннее рисование.
pub mod screens;
pub mod theme;
pub mod toasts;
pub(crate) mod widgets;
