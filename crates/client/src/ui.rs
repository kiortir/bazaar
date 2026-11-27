//! Интерфейс: палитра и рисование (`theme`), наборы виджетов (`widgets`),
//! тосты (`toasts`) и экраны (`screens`).

pub(crate) mod screens;
pub(crate) mod theme;
pub(crate) mod toasts;
#[cfg(test)]
pub(crate) mod visual;
pub(crate) mod widgets;
