//! Сантехника звукового тракта: захват микрофона, своя передача, устройства
//! до входа в комнату и улучшенное шумоподавление (`DeepFilterNet` 3).

/// На фасаде: потребители — зонд `self_capture_probe`, бенчи ресемплера и
/// визуальная приёмка в `tests/`.
pub mod capture;
/// На фасаде: потребители — визуальная приёмка в `tests/` (`LobbyAudio::start`).
pub mod devices;
pub(crate) mod enhance;
pub(crate) mod tract;
