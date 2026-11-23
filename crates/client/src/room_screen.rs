//! Окно встречи: верхняя панель, список участников и основная область.

use crate::session::{CONNECTION_CONNECTED, Device, ParticipantRow, RecordingState};

/// Просьба окна встречи к приложению.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomAction {
    ToggleMicrophone,
    /// Аргумент — идентификатор устройства, `Device::id`.
    SelectMicrophone(String),
    SelectOutput(String),
    /// Открывает выбор папки для новой записи.
    StartRecording,
    StopRecording,
    /// Копирует ссылку на текущую встречу.
    CopyLink,
    Leave,
    HideNotice,
}

/// Действие в вопросе о выходе во время записи.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitAction {
    /// Остановить запись и закрыть окно.
    Leave,
    /// Остаться во встрече.
    Cancel,
}

/// Данные, по которым рисуется окно встречи.
#[derive(Clone, Copy)]
pub struct RoomState<'a> {
    pub room: &'a str,
    pub connection: &'a str,
    pub participants: &'a [ParticipantRow],
    pub microphones: &'a [Device],
    pub outputs: &'a [Device],
    /// Идентификаторы выбранных устройств; `None` — системное устройство по умолчанию.
    pub microphone: Option<&'a str>,
    pub output: Option<&'a str>,
    /// Запись на этом компьютере.
    pub recording: &'a RecordingState,
    /// Кто из остальных участников пишет встречу.
    pub recorders: &'a [String],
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
            recording_controls(ui, state.recording, &mut actions);
            if ui.button("Пригласить").clicked() {
                actions.push(RoomAction::CopyLink);
            }
            if ui.button("Покинуть встречу").clicked() {
                actions.push(RoomAction::Leave);
            }
        });
        if let RecordingState::Active(folder) = state.recording {
            ui.add(
                egui::Label::new(egui::RichText::new(format!("Пишется в {}", folder.display())).weak()).truncate(),
            );
        }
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
        // Раздел «Пишут» стоит внизу панели, как в макете окна встречи.
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.label(recorders_line(state.recorders)).on_hover_text(
                "Эти участники сохраняют встречу на свой компьютер",
            );
            ui.separator();
        });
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

/// Рисует вопрос о выходе во время записи и возвращает действие за этот кадр.
pub fn show_exit_confirmation(ctx: &egui::Context) -> Vec<ExitAction> {
    let mut actions = Vec::new();
    egui::Window::new("Идёт запись")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.label("Закрыть окно? Запись будет остановлена и сохранена.");
            ui.horizontal(|ui| {
                if ui.button("Остановить запись и выйти").clicked() {
                    actions.push(ExitAction::Leave);
                }
                if ui.button("Отмена").clicked() {
                    actions.push(ExitAction::Cancel);
                }
            });
        });
    actions
}

/// Кнопка «Запись», а пока идёт запись — индикатор и кнопка «Остановить запись».
fn recording_controls(ui: &mut egui::Ui, recording: &RecordingState, actions: &mut Vec<RoomAction>) {
    match recording {
        RecordingState::Idle | RecordingState::Finished(_) => {
            if ui.button("Запись").clicked() {
                actions.push(RoomAction::StartRecording);
            }
        }
        RecordingState::Active(_) => {
            ui.colored_label(egui::Color32::RED, "● Идёт запись");
            if ui.button("Остановить запись").clicked() {
                actions.push(RoomAction::StopRecording);
            }
        }
    }
}

/// Строка «Пишут»: имена через запятую или прочерк, когда не пишет никто.
fn recorders_line(recorders: &[String]) -> String {
    if recorders.is_empty() {
        "Пишут: —".to_string()
    } else {
        format!("Пишут: {}", recorders.join(", "))
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn row(identity: &str, name: &str) -> ParticipantRow {
        ParticipantRow {
            identity: identity.to_string(),
            name: name.to_string(),
            is_self: false,
            speaking: false,
            microphone_on: false,
        }
    }

    /// Нарисованные тексты кадра с их положением.
    type Texts = Vec<(String, egui::Pos2)>;

    /// Рисует окно без экрана и возвращает действия пользователя и нарисованные тексты.
    /// Подпись попадает в тексты, только если она не обрезана: так проверяется видимость.
    fn show_offscreen(state: RoomState<'_>) -> (Vec<RoomAction>, Texts) {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0, 600.0))),
            ..Default::default()
        };
        // Первым кадром верхняя панель узнаёт свою высоту и обрезает нижние ряды; смотрим второй.
        ctx.run_ui(input.clone(), |ui| {
            show(ui, state);
        })
        .drop_without_applying_deltas();
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input, |ui| actions = show(ui, state));
        let texts = output
            .shapes
            .drain(..)
            .filter_map(|clipped| match clipped.shape {
                egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.pos)),
                _ => None,
            })
            .collect();
        output.drop_without_applying_deltas();
        (actions, texts)
    }

    /// Положение текста, который начинается с `prefix`.
    fn position(texts: &Texts, prefix: &str) -> Option<egui::Pos2> {
        texts.iter().find(|(text, _)| text.starts_with(prefix)).map(|(_, pos)| *pos)
    }

    #[test]
    fn recorders_line_lists_names_or_a_dash() {
        assert_eq!(recorders_line(&[]), "Пишут: —");
        let names = ["Анна".to_string(), "Борис".to_string()];
        assert_eq!(recorders_line(&names), "Пишут: Анна, Борис");
    }

    #[test]
    fn recorders_are_shown_at_the_bottom_of_the_side_panel() {
        let participants = [row("me", "Я"), row("a", "Анна")];
        let names = ["Анна".to_string()];
        let (_, texts) = show_offscreen(RoomState {
            room: "room1",
            connection: CONNECTION_CONNECTED,
            participants: &participants,
            microphones: &[],
            outputs: &[],
            microphone: None,
            output: None,
            recording: &RecordingState::Idle,
            recorders: &names,
            notice: None,
        });
        let recorders = position(&texts, "Пишут: Анна").expect("строка «Пишут» нарисована");
        let heading = position(&texts, "Участники").expect("заголовок нарисован");
        assert!(recorders.x > 600.0, "раздел в правой панели: {recorders:?}");
        assert!(recorders.y > 540.0, "раздел прижат к низу окна: {recorders:?}");
        assert!(heading.y < 60.0, "участники начинаются сверху: {heading:?}");
    }

    #[test]
    fn idle_recording_offers_to_start_and_active_to_stop() {
        let participants = [row("me", "Я")];
        let base = RoomState {
            room: "room1",
            connection: CONNECTION_CONNECTED,
            participants: &participants,
            microphones: &[],
            outputs: &[],
            microphone: None,
            output: None,
            recording: &RecordingState::Idle,
            recorders: &[],
            notice: None,
        };
        let (actions, texts) = show_offscreen(base);
        assert!(actions.is_empty(), "без кликов действий нет");
        assert!(position(&texts, "Запись").is_some(), "есть кнопка «Запись»");
        assert!(position(&texts, "Пишется в").is_none());

        let active = RecordingState::Active(std::path::PathBuf::from("C:/Записи/встреча"));
        let (_, texts) = show_offscreen(RoomState { recording: &active, ..base });
        assert!(position(&texts, "● Идёт запись").is_some());
        assert!(position(&texts, "Остановить запись").is_some());
        assert!(position(&texts, "Пишется в C:/Записи/встреча").is_some());
        assert!(position(&texts, "Запись").is_none(), "кнопки «Запись» больше нет");
    }
}
