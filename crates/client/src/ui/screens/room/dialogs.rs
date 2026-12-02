//! Диалоги и поповеры комнаты (5.6, 6.2, 6.5): поповер устройств, модальный «Что показать»
//! и вопросы о выходе во время записи.
//!
//! Каждый диалог — чистая машина состояния плюс рисование: состояние хранит экран
//! (`room_screen::Room`), машину двигают события сессии и действия пользователя.

use crate::session::Device;
use crate::ui::theme;
use crate::ui::widgets::{self, check_mark, checkbox, level_bar, primary_button_on};

pub(crate) const CANCEL: &str = "Отмена";
/// Галочка улучшенного шумоподавления в поповере устройств (решение 20).
const ENHANCED: &str = "Улучшенное шумоподавление";

/// Данные поповера устройств (5.6); `level` — f32, поэтому без `Eq`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Devices<'a> {
    pub microphones: &'a [Device],
    pub outputs: &'a [Device],
    /// Идентификаторы выбранных; `None` — системное устройство по умолчанию.
    pub microphone: Option<&'a str>,
    pub output: Option<&'a str>,
    /// Включено ли улучшенное шумоподавление (`DeepFilterNet` 3).
    pub enhanced: bool,
    /// Уровень сигнала своего микрофона 0…1.
    pub level: f32,
    /// Опубликован ли микрофон: без него галочка неактивна, индикатор пуст.
    pub microphone_on: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogAction {
    SelectMicrophone(String),
    SelectOutput(String),
    ToggleEnhanced,
}

/// Подпись индикатора уровня: что он показывает.
#[must_use]
pub fn level_caption(microphone_on: bool) -> &'static str {
    if microphone_on {
        "Уровень сигнала"
    } else {
        crate::ui::screens::MICROPHONE_OFF
    }
}

/// Вопрос о выходе во время записи: что именно пользователь собирается сделать (6.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitQuestion {
    /// «Выйти»: комната → лобби.
    LeaveRoom,
    /// «К серверам» в меню: комната → «Ваши серверы» (решение 11).
    ToServers,
    /// «Покинуть сервер» в меню: комната → лобби → удаление из состава (Р16).
    LeaveServer,
    /// «Выйти из учётной записи» в поповере: комната → «Вход» (Р16).
    SignOut,
    /// Закрытие окна (MVP 7.5).
    CloseWindow,
}

impl ExitQuestion {
    /// Текст вопроса — один на все случаи (решение 21), поэтому без `self`.
    #[must_use]
    pub fn ask() -> &'static str {
        "Остановить запись и выйти из комнаты?"
    }

    /// Подпись подтверждающей кнопки.
    #[must_use]
    pub fn confirm(self) -> &'static str {
        match self {
            Self::CloseWindow => "Остановить запись и выйти",
            Self::LeaveRoom | Self::ToServers | Self::LeaveServer | Self::SignOut => "Выйти",
        }
    }
}

/// Пункт списка поповера и диалога: строка 34 px, текст слева, галочка справа у выбранного.
pub(crate) fn item(ui: &mut egui::Ui, id: egui::Id, text: &str, chosen: bool) -> bool {
    let (rect, hover) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::hover());
    // Подсветка наведения по ответу выделения строки: rect прошлого кадра отставал
    // при сдвиге списка. Содержимое не прилипает к краям строки.
    if hover.hovered() {
        ui.painter()
            .rect_filled(rect, 8.0, egui::Color32::from_white_alpha(0x0F));
    }
    let mut line = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(widgets::ROW_INSET, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let color = if chosen { theme::TEXT } else { theme::TEXT_SECONDARY };
    line.add(egui::Label::new(egui::RichText::new(text).size(13.0).color(color)).truncate());
    line.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if chosen {
            let (mark, _) = ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
            check_mark(ui.painter(), mark.center(), theme::IVORY);
        }
    });
    // Строка регистрируется последней: хит-тест egui отдаёт клик нарисованному позже,
    // и клик по любому месту строки, включая текст, доходит до неё, а не мимо.
    ui.interact(rect, id, egui::Sense::click()).clicked()
}

/// Заголовок раздела поповера: 13 px 600, вторым цветом.
pub(crate) fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(
        egui::RichText::new(title)
            .font(egui::FontId::new(13.0, theme::heavy_family()))
            .color(theme::TEXT_SECONDARY),
    );
    ui.add_space(2.0);
}

/// Поповер устройств над «▾», пока `open`; клик мимо и Esc закрывают.
pub fn show_devices(anchor: &egui::Response, open: &mut bool, devices: Devices<'_>) -> Vec<DialogAction> {
    let mut actions = Vec::new();
    if !*open {
        return actions;
    }
    let frame = egui::Frame::new()
        .fill(theme::RAISED)
        .stroke(egui::Stroke::new(1.0, theme::LINE_STRONG))
        .corner_radius(14.0)
        .inner_margin(egui::Margin::same(8))
        .shadow(egui::epaint::Shadow {
            offset: [0, 22],
            blur: 36,
            spread: 0,
            color: egui::Color32::from_black_alpha(0x8C),
        });
    egui::Popup::from_response(anchor)
        .open_bool(open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(egui::RectAlign::TOP_END)
        .align_alternatives(&[egui::RectAlign::BOTTOM_END])
        .gap(10.0)
        .width(300.0)
        .frame(frame)
        .show(|ui| {
            section(ui, "Микрофон");
            for device in devices.microphones {
                let chosen = devices.microphone == Some(device.id.as_str());
                if item(
                    ui,
                    egui::Id::unique(("device", "microphone", &device.id)),
                    &device.name,
                    chosen,
                ) {
                    actions.push(DialogAction::SelectMicrophone(device.id.clone()));
                }
            }
            // Уровень сигнала своего микрофона; выключенный микрофон — пустая шкала.
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(level_caption(devices.microphone_on))
                    .size(12.0)
                    .color(theme::TEXT_TERTIARY_RAISED),
            );
            ui.add_space(6.0);
            level_bar(ui, devices.level, devices.microphone_on);
            ui.add_space(4.0);
            section(ui, "Выход");
            for device in devices.outputs {
                let chosen = devices.output == Some(device.id.as_str());
                if item(
                    ui,
                    egui::Id::unique(("device", "output", &device.id)),
                    &device.name,
                    chosen,
                ) {
                    actions.push(DialogAction::SelectOutput(device.id.clone()));
                }
            }
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            // Одна галочка (решение 20): снята — RNNoise, поставлена — DeepFilterNet 3;
            // при выключенном микрофоне неактивна.
            if checkbox(ui, devices.enhanced, ENHANCED, devices.microphone_on) {
                actions.push(DialogAction::ToggleEnhanced);
            }
        });
    actions
}

/// Рисует вопрос о выходе. `Some(true)` — подтверждено, `Some(false)` — «Отмена», фон или Esc,
/// `None` — решения в этом кадре нет.
#[must_use]
pub fn show_exit_question(ctx: &egui::Context, question: ExitQuestion) -> Option<bool> {
    let mut answer = None;
    let response = egui::Modal::new(egui::Id::unique("room-exit-question")).show(ctx, |ui| {
        // «Узкий» диалог: 460 px, как у вопроса о выходе; кнопки — «Отмена» и
        // подтверждающая (основная).
        ui.set_min_width(460.0);
        ui.label(egui::RichText::new(ExitQuestion::ask()).font(egui::FontId::new(18.0, theme::heavy_family())));
        ui.add_space(14.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if primary_button_on(ui, question.confirm(), true).clicked() {
                answer = Some(true);
            }
            if widgets::button(ui, CANCEL).clicked() {
                answer = Some(false);
            }
        });
    });
    // Фон или Esc — то же, что «Отмена».
    answer.or_else(|| response.should_close().then_some(false))
}

#[cfg(test)]
mod tests;
