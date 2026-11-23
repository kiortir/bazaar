//! Окно встречи: верхняя панель, список участников и основная область.

use crate::session::{CONNECTION_CONNECTED, Device, ParticipantRow};

/// Просьба окна встречи к приложению.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomAction {
    ToggleMicrophone,
    /// Аргумент — идентификатор устройства, `Device::id`.
    SelectMicrophone(String),
    SelectOutput(String),
    /// Копирует ссылку на текущую встречу.
    CopyLink,
    Leave,
    HideNotice,
}

/// Данные, по которым рисуется окно встречи.
pub struct RoomState<'a> {
    pub room: &'a str,
    pub connection: &'a str,
    pub participants: &'a [ParticipantRow],
    pub microphones: &'a [Device],
    pub outputs: &'a [Device],
    /// Идентификаторы выбранных устройств; `None` — системное устройство по умолчанию.
    pub microphone: Option<&'a str>,
    pub output: Option<&'a str>,
    pub notice: Option<&'a str>,
}

const DEFAULT_DEVICE: &str = "По умолчанию";

/// Рисует окно встречи и возвращает действия пользователя за этот кадр.
pub fn show(ui: &mut egui::Ui, state: RoomState<'_>) -> Vec<RoomAction> {
    let mut actions = Vec::new();
    let reconnecting = state.connection != CONNECTION_CONNECTED;
    let microphone_on = state.participants.iter().any(|row| row.is_self && row.microphone_on);

    egui::Panel::top("room_top").show(ui, |ui| {
        ui.horizontal(|ui| {
            let caption = if microphone_on { "Микрофон: вкл" } else { "Микрофон: выкл" };
            if ui.selectable_label(microphone_on, caption).clicked() {
                actions.push(RoomAction::ToggleMicrophone);
            }
            device_picker(ui, "microphone", state.microphones, state.microphone, RoomAction::SelectMicrophone, &mut actions);
            device_picker(ui, "output", state.outputs, state.output, RoomAction::SelectOutput, &mut actions);
            // Шумоподавление, эхоподавление и автогейн включены всегда: SDK не даёт их отключить.
            ui.label("ШП Вкл").on_hover_text("Шумоподавление, эхоподавление и автогейн включены");
            if reconnecting {
                ui.colored_label(egui::Color32::YELLOW, "Переподключение…");
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Пригласить").clicked() {
                actions.push(RoomAction::CopyLink);
            }
            if ui.button("Покинуть встречу").clicked() {
                actions.push(RoomAction::Leave);
            }
        });
    });

    egui::Panel::right("room_participants").resizable(false).default_size(280.0).show(ui, |ui| {
        ui.heading("Участники");
        ui.separator();
        for row in state.participants {
            ui.horizontal(|ui| {
                // Метка говорящего стоит всегда, только меняет цвет: список не прыггал бы.
                let color = if row.speaking { egui::Color32::GREEN } else { egui::Color32::TRANSPARENT };
                ui.colored_label(color, "*");
                let name = if row.is_self { format!("{} (вы)", row.name) } else { row.name.clone() };
                ui.label(name);
                if !row.microphone_on {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.weak("микр. выкл"));
                }
            });
        }
    });

    egui::CentralPanel::default().show(ui, |ui| {
        if let Some(notice) = state.notice {
            ui.horizontal(|ui| {
                ui.colored_label(egui::Color32::YELLOW, notice);
                if ui.small_button("Скрыть").clicked() {
                    actions.push(RoomAction::HideNotice);
                }
            });
            ui.separator();
        }
        // Пока это заглушка: экран показывающего появится на шаге 5.
        ui.with_layout(egui::Layout::centered_and_justified(egui::Direction::TopDown), |ui| {
            ui.heading(state.room);
        });
    });

    actions
}

/// Выпадающий список устройств. Показывает имя выбранного устройства или «По умолчанию».
fn device_picker(
    ui: &mut egui::Ui,
    id_salt: &'static str,
    devices: &[Device],
    selected: Option<&str>,
    action: fn(String) -> RoomAction,
    actions: &mut Vec<RoomAction>,
) {
    let caption = selected
        .and_then(|id| devices.iter().find(|device| device.id == id))
        .map_or(DEFAULT_DEVICE, |device| device.name.as_str());
    let mut choice = None;
    egui::ComboBox::from_id_salt(id_salt).selected_text(caption).show_ui(ui, |ui| {
        for device in devices {
            if ui.selectable_label(selected == Some(device.id.as_str()), device.name.as_str()).clicked() {
                choice = Some(device.id.clone());
            }
        }
    });
    if let Some(id) = choice {
        actions.push(action(id));
    }
}
