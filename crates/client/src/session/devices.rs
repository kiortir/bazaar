//! Устройства во встрече: списки микрофонов и вывода из платформенного аудио,
//! описание для окна.

use crate::audio::capture::{EndpointFlow, default_endpoint_id};
use livekit::prelude::*;
use tokio::sync::mpsc::UnboundedSender;

use super::{Device, UiEvent};

/// Списки устройств и системные дефолты. Дефолты — идентификаторы устройств, с которыми
/// де-факто работает звук, пока явный выбор не сделан; отчёт отмечает их в комнате.
pub(crate) fn device_lists(
    audio: Option<&PlatformAudio>,
) -> (Vec<Device>, Vec<Device>, Option<String>, Option<String>) {
    let Some(audio) = audio else {
        return (Vec::new(), Vec::new(), None, None);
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
    let defaults = (
        default_endpoint_id(EndpointFlow::Capture),
        default_endpoint_id(EndpointFlow::Render),
    );
    (microphones, outputs, defaults.0, defaults.1)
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

/// Последний отправленный отчёт об устройствах: состав списков и выбор. Отчёт уходит
/// окну, когда изменился хоть один из компонентов: сравнение только по составу теряло
/// смену выбора — устройство де-факто переключалось, но галочка в поповере не двигалась,
/// а после входа в комнату текущий выбор не показывался.
#[derive(Default)]
pub(crate) struct DevicesReport {
    lists: (Vec<Device>, Vec<Device>),
    microphone: Option<String>,
    output: Option<String>,
}

impl DevicesReport {
    /// Отправляет `UiEvent::Devices`, если полный отчёт (состав списков и выбор) изменился
    /// с прошлой отправки; плановые опросы с тем же результатом молчат.
    pub(crate) fn send_if_changed(
        &mut self,
        tx: &UnboundedSender<UiEvent>,
        lists: &(Vec<Device>, Vec<Device>),
        microphone: Option<&str>,
        output: Option<&str>,
    ) {
        if self.lists == *lists && self.microphone.as_deref() == microphone && self.output.as_deref() == output {
            return;
        }
        self.lists = lists.clone();
        self.microphone = microphone.map(str::to_string);
        self.output = output.map(str::to_string);
        let _ = tx.send(devices_event(lists, microphone, output));
    }
}
