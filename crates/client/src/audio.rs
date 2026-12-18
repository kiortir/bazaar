//! Сантехника звукового тракта: захват микрофона, своя передача, устройства
//! до входа в комнату и улучшенное шумоподавление (`DeepFilterNet` 3).

/// На фасаде: потребители — зонд `self_capture_probe`, бенчи ресемплера и
/// визуальная приёмка в `tests/`.
pub mod capture;
/// На фасаде: потребители — визуальная приёмка в `tests/` (`LobbyAudio::start`).
pub mod devices;
/// На фасаде: бенчи кадра DFN (`audio::enhance::engine::DfEngine`, OW-2).
pub mod enhance;
pub(crate) mod level;
/// На фасаде: потребители — каркас E2E (`kiotalk_client::audio::pullable::pull_synthetic`)
/// и `capture` (реестр и снятие жетона).
pub mod pullable;
/// На фасаде: бенчи кадра RNNoise (`process_frame`, OW-2).
pub mod tract;
