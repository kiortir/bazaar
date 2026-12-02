//! Диалог подтверждения «Покинуть сервер?» (У5 5.6): выход из состава сервера
//! необратим без администратора, поэтому клик по пункту меню (Р16) спрашивает
//! подтверждение прежде `DELETE /api/my/servers/<id>`.
//!
//! Сети диалог не касается: кнопки отдают действия (`LeaveAskAction`), запрос шлёт и
//! ответ применяет машина состояний окна. Открывается поверх любого экрана сервера
//! (`window.rs`), как вопрос о выходе и «Профиль».

use crate::ui::theme;
use crate::ui::widgets::{self, primary_button_on};

/// Тексты диалога (У5 5.6).
const ASK: &str = "Покинуть сервер?";
const CANCEL: &str = "Отмена";
const CONFIRM: &str = "Покинуть сервер";

/// Состояние диалога: имя сервера, из состава которого пользователь выходит.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaveAsk {
    pub server: String,
}

/// Действие пользователя в диалоге.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaveAskAction {
    /// «Покинуть сервер»: подтвердить удаление из состава.
    Confirm,
    /// «Отмена», фон или Esc: остаёмся на сервере.
    Cancel,
}

/// Рисует «узкий» диалог 460 px (У5 5.6) и возвращает действия пользователя за этот
/// кадр; пустой вектор — решения в этом кадре нет. Фон или Esc закрывают, как «Отмена».
#[must_use]
pub fn show(ui: &mut egui::Ui, state: &LeaveAsk) -> Vec<LeaveAskAction> {
    let mut actions = Vec::new();
    let response = egui::Modal::new(egui::Id::unique("leave-server-ask")).show(ui.ctx(), |ui| {
        ui.set_min_width(460.0);
        ui.label(egui::RichText::new(ASK).font(egui::FontId::new(18.0, theme::heavy_family())));
        ui.add_space(8.0);
        ui.label(egui::RichText::new(format!(
            "Вы выйдете из состава «{}». Обратно вас сможет вернуть только администратор.",
            state.server
        )));
        ui.add_space(14.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if primary_button_on(ui, CONFIRM, true).clicked() {
                actions.push(LeaveAskAction::Confirm);
            }
            if widgets::button(ui, CANCEL).clicked() {
                actions.push(LeaveAskAction::Cancel);
            }
        });
    });
    // Фон или Esc — то же, что «Отмена».
    if response.should_close() {
        actions.push(LeaveAskAction::Cancel);
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Диалог называет сервер и оба действия (У5 5.6): вопрос, объяснение и кнопки.
    #[test]
    fn leave_ask_names_the_server_and_both_buttons() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
            ..Default::default()
        };
        let state = LeaveAsk {
            server: "Штаб".into()
        };
        let mut texts = Vec::new();
        // Первый кадр знакомит модал с размером; смотрим второй.
        for _ in 0..2 {
            let mut output = ctx.run_ui(input.clone(), |ui| {
                let _ = show(ui, &state);
            });
            let shapes = std::mem::take(&mut output.shapes);
            output.drop_without_applying_deltas();
            texts = shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_string()),
                    _ => None,
                })
                .collect();
        }
        let text = |s: &str| texts.iter().any(|t| t == s);
        assert!(text(ASK), "заголовок — «Покинуть сервер?»");
        assert!(
            text("Вы выйдете из состава «Штаб». Обратно вас сможет вернуть только администратор."),
            "текст У5 5.6 называет сервер: {texts:?}"
        );
        assert!(text(CONFIRM), "подтверждающая кнопка — «Покинуть сервер»");
        assert!(text(CANCEL), "«Отмена» на месте");
    }
}
