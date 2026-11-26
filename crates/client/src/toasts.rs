//! Тосты: короткие уведомления внизу слева, до трёх штук, 3,6 с.
//!
//! Экраны вызывают `push` при событиях («Сервер недоступен», «Ссылка скопирована»)
//! и `show` раз за кадр; появление — через прозрачность, если движение разрешено.

use std::time::{Duration, Instant};

use crate::theme;

/// Тост живёт на экране, потом исчезает.
const LIVE: Duration = Duration::from_millis(3600);
/// Одновременно не больше трёх: старейший вытесняется.
const MAX: usize = 3;
/// Появление через прозрачность: 160 мс (вилка 140–180 мс из плана).
const FADE_SECS: f32 = 0.16;
/// Отступ стопки тостов от левого нижнего угла окна.
const MARGIN: f32 = 16.0;

#[derive(Debug, Default)]
pub struct Toasts {
    /// Текст и момент появления, старейший первым.
    entries: Vec<(String, Instant)>,
}

impl Toasts {
    /// Добавить тост сейчас.
    pub fn push(&mut self, text: String) {
        self.push_at(text, Instant::now());
    }

    /// Добавить тост в заданный момент: тестовый интерфейс без окна.
    pub fn push_at(&mut self, text: String, now: Instant) {
        self.entries.push((text, now));
        if self.entries.len() > MAX {
            let extra = self.entries.len() - MAX;
            self.entries.drain(..extra);
        }
    }

    /// Живые тексты на момент `now`, старейший первым. Тестовый интерфейс: окно рисует
    /// тосты само (`show`), читать список ему незачем.
    #[allow(dead_code)] // тестовый интерфейс (контракт шага 2)
    pub fn texts(&self, now: Instant) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|(_, at)| now.duration_since(*at) < LIVE)
            .map(|(text, _)| text.as_str())
            .collect()
    }

    /// Нарисовать живые тосты внизу слева; старейший внизу стопки.
    pub fn show(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let now = Instant::now();
        self.entries.retain(|(_, at)| now.duration_since(*at) < LIVE);
        if self.entries.is_empty() {
            return;
        }
        // Перез рисовка к моменту, когда старейший уйдёт: иначе тост висит,
        // пока не придёт следующее событие ввода.
        let delay = self
            .entries
            .iter()
            .map(|(_, at)| LIVE.saturating_sub(now.duration_since(*at)))
            .min();
        if let Some(delay) = delay {
            ui.ctx().request_repaint_after(delay);
        }
        let animate = !theme::reduced_motion();
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(MARGIN, -MARGIN))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    for (text, at) in &self.entries {
                        // Прозрачность поднимается от нуля к единице за время появления;
                        // id по тексту и моменту появления — стопка не перемешивает анимации.
                        let alpha = if animate {
                            let id = egui::Id::unique(("toast", text.as_str(), *at));
                            ctx.animate_value_with_time(id, 1.0, FADE_SECS)
                        } else {
                            1.0
                        };
                        egui::Frame::new()
                            .fill(theme::RAISED.gamma_multiply(alpha))
                            .corner_radius(14.0)
                            .stroke(egui::Stroke::new(1.0, theme::LINE_STRONG.gamma_multiply(alpha)))
                            .inner_margin(egui::Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(text.as_str())
                                        .color(theme::TEXT.gamma_multiply(alpha)),
                                );
                            });
                    }
                });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toasts_keep_three_and_expire() {
        let mut toasts = Toasts::default();
        let now = std::time::Instant::now();
        for text in ["один", "два", "три", "четыре"] {
            toasts.push_at(text.to_string(), now);
        }
        assert_eq!(toasts.texts(now), ["два", "три", "четыре"], "старейший вытеснен");
        // Краткий план писал `[""] as [&str; 0]`: приведение массивов не primitive и не собирается.
        let gone: [&str; 0] = [];
        assert_eq!(toasts.texts(now + std::time::Duration::from_millis(3601)), gone, "3,6 с — все ушли");
    }
}
