//! Тосты: короткие уведомления внизу слева, до трёх штук, 3,6 с.
//!
//! Окно вызывает `push` при событиях («Пароль изменён», конец чужого показа),
//! `push_folder` при тостах о записи — с кнопкой «Перейти» в папку с файлами, — и
//! `show_at` раз за кадр; появление — через прозрачность, если движение разрешено.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::ui::theme;

/// Тост живёт на экране, потом исчезает.
const LIVE: Duration = Duration::from_millis(3600);
/// Одновременно не больше трёх: старейший вытесняется.
const MAX: usize = 3;
/// Появление через прозрачность: 160 мс (вилка 140–180 мс из плана).
const FADE_SECS: f32 = 0.16;
/// Отступ стопки тостов от левого нижнего угла окна.
pub const MARGIN: f32 = 16.0;
/// В комнате тосты стоят над панелью управления (6.4): столько от нижнего края.
pub const ABOVE_DOCK: f32 = 98.0;
/// Кнопка тоста о записи: открывает папку с файлами (решение 23).
const JUMP: &str = "Перейти";

/// Прозрачность появления тоста: 0 → 1 за `FADE_SECS`; выключенная анимация
/// (reduced motion) — сразу единица. Первый кадр тоста сеет анимацию нулём:
/// egui при первом обращении вставляет `from = to = цель` и возвращает цель
/// сразу, без посева затухание не начиналось бы вовсе (egui 0.37,
/// `AnimationManager::animate_value`). id по тексту и моменту появления —
/// стопка не перемешивает анимации.
fn appearance_alpha(ctx: &egui::Context, text: &str, at: Instant, animate: bool) -> f32 {
    if !animate {
        return 1.0;
    }
    let seen = egui::Id::unique(("toast-seen", text, at));
    let first_frame = ctx.data(|d| d.get_temp::<bool>(seen)).is_none();
    if first_frame {
        ctx.data_mut(|d| d.insert_temp(seen, true));
    }
    let id = egui::Id::unique(("toast", text, at));
    let target = if first_frame { 0.0 } else { 1.0 };
    ctx.animate_value_with_time(id, target, FADE_SECS)
}

#[derive(Debug, Default)]
pub struct Toasts {
    /// Текст, момент появления и папка, в которую ведёт «Перейти», старейший первым.
    entries: Vec<(String, Instant, Option<PathBuf>)>,
}

impl Toasts {
    /// Добавить тост сейчас.
    pub fn push(&mut self, text: String) {
        self.push_at(text, Instant::now());
    }

    /// Добавить тост в заданный момент: тестовый интерфейс без окна.
    pub fn push_at(&mut self, text: String, now: Instant) {
        self.push_folder_at(text, None, now);
    }

    /// Добавить тост с кнопкой «Перейти» в папку `folder`.
    pub fn push_folder(&mut self, text: String, folder: PathBuf) {
        self.push_folder_at(text, Some(folder), Instant::now());
    }

    /// Добавить тост (с папкой или без) в заданный момент: тестовый интерфейс без окна.
    pub fn push_folder_at(&mut self, text: String, folder: Option<PathBuf>, now: Instant) {
        self.entries.push((text, now, folder));
        if self.entries.len() > MAX {
            let extra = self.entries.len() - MAX;
            self.entries.drain(..extra);
        }
    }

    /// Живые тексты на момент `now`, старейший первым. Тестовый интерфейс: окно рисует
    /// тосты само (`show_at`), читать список ему незачем.
    #[must_use]
    pub fn texts(&self, now: Instant) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|(_, at, _)| now.duration_since(*at) < LIVE)
            .map(|(text, _, _)| text.as_str())
            .collect()
    }

    /// Живые тосты с папкой: текст и папка. Тестовый интерфейс.
    #[must_use]
    pub fn folders(&self, now: Instant) -> Vec<(String, PathBuf)> {
        self.entries
            .iter()
            .filter(|(_, at, _)| now.duration_since(*at) < LIVE)
            .filter_map(|(text, _, folder)| folder.clone().map(|folder| (text.clone(), folder)))
            .collect()
    }

    /// Нарисовать живые тосты с отступом `bottom` от нижнего края; старейший внизу стопки.
    /// Возвращает папки, чьи «Перейти» нажаты в этом кадре.
    pub fn show_at(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, bottom: f32) -> Vec<PathBuf> {
        let now = Instant::now();
        self.entries.retain(|(_, at, _)| now.duration_since(*at) < LIVE);
        if self.entries.is_empty() {
            return Vec::new();
        }
        // Перезрисовка к моменту, когда старейший уйдёт: иначе тост висит,
        // пока не придёт следующее событие ввода.
        let delay = self
            .entries
            .iter()
            .map(|(_, at, _)| LIVE.saturating_sub(now.duration_since(*at)))
            .min();
        if let Some(delay) = delay {
            ui.ctx().request_repaint_after(delay);
        }
        let animate = !theme::reduced_motion();
        let mut opened = Vec::new();
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(MARGIN, -bottom))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    for (text, at, folder) in &self.entries {
                        // Прозрачность поднимается от нуля к единице за время появления.
                        let alpha = appearance_alpha(ctx, text.as_str(), *at, animate);
                        let mut jump = None;
                        egui::Frame::new()
                            .fill(theme::RAISED.gamma_multiply(alpha))
                            .corner_radius(14.0)
                            .stroke(egui::Stroke::new(1.0, theme::LINE_STRONG.gamma_multiply(alpha)))
                            .inner_margin(egui::Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                // Длинный путь к папке переносится; тост не шире 420 px.
                                ui.set_max_width(420.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        egui::RichText::new(text.as_str()).color(theme::TEXT.gamma_multiply(alpha)),
                                    );
                                    // «Перейти» — только у тостов с папкой (решение 23).
                                    if folder.is_some() && crate::ui::widgets::link_button(ui, JUMP).clicked() {
                                        jump.clone_from(folder);
                                    }
                                });
                            });
                        if let Some(folder) = jump {
                            opened.push(folder);
                        }
                    }
                });
            });
        opened
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Затухание тоста: первый кадр прозрачный, дальше анимация ведёт к единице,
    /// 160 мс — полная непрозрачность. Время кадров задано явно: анимация egui
    /// идёт по `RawInput::time`, прогон детерминирован. Функция зовётся внутри
    /// каждого кадра — как в реальном `show_at`.
    #[test]
    #[expect(clippy::float_cmp, reason = "прозрачность на границах равна ровно 0 или 1")]
    fn toast_fades_in_from_zero_on_its_first_frame() {
        let ctx = egui::Context::default();
        let at = Instant::now();
        let frame = |t: f64| {
            let mut alpha = 1.0;
            let output = ctx.run_ui(
                egui::RawInput {
                    time: Some(t),
                    ..Default::default()
                },
                |_| {
                    alpha = appearance_alpha(&ctx, "тост", at, true);
                },
            );
            output.drop_without_applying_deltas();
            alpha
        };
        assert_eq!(frame(0.0), 0.0, "первый кадр — тост прозрачный");
        // Со второго кадра (t = 0,38) анимация стартует; на кадре переключения
        // egui возвращает старую позицию, прогресс виден с третьего.
        assert_eq!(frame(0.38), 0.0, "кадр старта анимации");
        let mid = frame(0.5);
        assert!(mid > 0.0 && mid < 1.0, "анимация между нулем и единицей: {mid}");
        assert_eq!(frame(0.6), 1.0, "160 мс — тост непрозрачный");
        // С выключенной анимацией (reduced motion) прозрачность полная сразу.
        assert_eq!(
            appearance_alpha(&ctx, "тост", at, false),
            1.0,
            "reduced motion — без анимации"
        );
    }

    #[test]
    fn toasts_with_a_folder_remember_it_and_expire_with_the_toast() {
        let mut toasts = Toasts::default();
        let now = Instant::now();
        let folder = PathBuf::from("C:/Записи/встреча");
        let text = "Запись остановлена. Файлы: C:/Записи/встреча";
        toasts.push_folder_at(text.to_string(), Some(folder.clone()), now);
        toasts.push_folder_at("Пароль изменён".to_string(), None, now);
        assert_eq!(
            toasts.folders(now),
            [(text.to_string(), folder)],
            "папку знает только тост о записи"
        );
        let gone: [(String, PathBuf); 0] = [];
        assert_eq!(
            toasts.folders(now + Duration::from_millis(3601)),
            gone,
            "3,6 с — тост с кнопкой ушёл"
        );
    }

    #[test]
    fn toasts_keep_three_and_expire() {
        let mut toasts = Toasts::default();
        let now = Instant::now();
        for text in ["один", "два", "три", "четыре"] {
            toasts.push_at(text.to_string(), now);
        }
        assert_eq!(toasts.texts(now), ["два", "три", "четыре"], "старейший вытеснен");
        // Краткий план писал `[""] as [&str; 0]`: приведение массивов не primitive и не собирается.
        let gone: [&str; 0] = [];
        assert_eq!(
            toasts.texts(now + Duration::from_millis(3601)),
            gone,
            "3,6 с — все ушли"
        );
    }
}
