//! Сантехника звукового тракта: захват микрофона, своя передача, устройства
//! до входа в комнату и улучшенное шумоподавление (`DeepFilterNet` 3).

pub(crate) mod capture;
pub(crate) mod devices;
pub(crate) mod enhance;
pub(crate) mod tract;
