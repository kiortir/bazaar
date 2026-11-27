//! Устройства во встрече: списки микрофонов и вывода из платформенного аудио,
//! описание для окна.

use livekit::prelude::*;

use super::{Device, UiEvent};

pub(crate) fn device_lists(audio: Option<&PlatformAudio>) -> (Vec<Device>, Vec<Device>) {
    let Some(audio) = audio else {
        return (Vec::new(), Vec::new());
    };
    let microphones = audio
        .recording_devices()
        .map(|device| Device {
            id: device.id.as_str().to_string(),
            name: device.name,
        })
        .collect();
    let outputs = audio
        .playout_devices()
        .map(|device| Device {
            id: device.id.as_str().to_string(),
            name: device.name,
        })
        .collect();
    (microphones, outputs)
}

/// Описывает устройства окну: список и идентификаторы выбранных. Выбранное устройство,
/// которого уже нет в списке, считается сброшенным на системное.
pub(crate) fn devices_event(
    lists: &(Vec<Device>, Vec<Device>),
    microphone: Option<&str>,
    output: Option<&str>,
) -> UiEvent {
    let (microphones, outputs) = lists;
    let present = |devices: &[Device], id: Option<&str>| {
        id.filter(|id| devices.iter().any(|device| device.id == *id))
            .map(str::to_string)
    };
    UiEvent::Devices {
        microphones: microphones.clone(),
        outputs: outputs.clone(),
        microphone: present(microphones, microphone),
        output: present(outputs, output),
    }
}
