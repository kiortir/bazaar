//! Офскрин-харнесс сцены: `egui_kittest` поверх темы приложения (спека, раздел 4).
//!
//! Известный риск (задокументирован, OW-4): при первом полном параллельном
//! прогоне (десятки wgpu-процессов nextest) возможен единичный fail-fast
//! `0xc0000409` в wgpu-рендере; в повторных прогонах не воспроизводится.
//! Сериализация визуальных тестов вслепую не делается — риск принят: перезапустить
//! прогон, если единичный fail-fast случился на первом полном параллельном.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Вьюпорт всех сцен (спека, раздел 6).
pub const VIEWPORT: egui::Vec2 = egui::vec2(1280.0, 800.0);
/// Вьюпорт окон входа — «Вход» и «Ваши серверы» (У5 5.1): снапшоты login-сцен в нём же.
pub const LOGIN_VIEWPORT: egui::Vec2 = egui::vec2(760.0, 600.0);
/// Узкий вьюпорт приёмки v2: все сцены дополнительно прогоняются в нём — правила
/// вёрстки ловят сломанную раскладку на маленьком окне (снапшоты только на 1280×800).
pub const NARROW_VIEWPORT: egui::Vec2 = egui::vec2(800.0, 600.0);

/// Золотые PNG — от корня крейта (спека, раздел 5).
fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets").join("golden")
}

/// Артефакты падения — только temp (conventions, §5).
fn artifact_dir(scene: &str) -> PathBuf {
    std::env::temp_dir().join("kiotalk-visual").join(scene)
}

/// Переносит файл, переезд через диски — копией с удалением.
/// (`&Path`, не `&PathBuf` — `clippy::ptr_arg`.)
fn move_file(from: &Path, to: &Path) {
    if !from.exists() || std::fs::rename(from, to).is_ok() {
        return;
    }
    if std::fs::copy(from, to).is_ok() {
        let _ = std::fs::remove_file(from);
    }
}

/// Харнесс визуальной приёмки одной сцены.
pub struct VisualHarness {
    inner: egui_kittest::Harness<'static>,
    scene: &'static str,
}

impl VisualHarness {
    /// Собирает харнесс сцены: вьюпорт, DPI 1.0, тема. Отрисовка — `draw`.
    // «почему»: тема ставится через `context_setup`, а не после сборки: харнесс
    // прогоняет кадр инициализации ещё до возврата из билдера, и тема, поставленная
    // после, опаздывала бы — первый кадр рисуется с запасными шрифтами egui, где
    // фирменных семейств нет вовсе (явный `FontId` с ними падает на глифе).
    pub fn scene(scene: &'static str, draw: Box<dyn FnMut(&mut egui::Ui) + 'static>) -> Self {
        Self::scene_at(scene, draw, VIEWPORT)
    }

    /// Сцена на заданном вьюпорте: узкий прогон приёмки v2 (800×600) и будущие.
    pub fn scene_at(scene: &'static str, draw: Box<dyn FnMut(&mut egui::Ui) + 'static>, size: egui::Vec2) -> Self {
        let inner = egui_kittest::Harness::builder()
            .with_size(size)
            .with_pixels_per_point(1.0)
            .with_context_setup(kiotalk_client::ui::theme::install)
            .build_ui(draw);
        Self { inner, scene }
    }

    /// Прогоняет кадры до остановки анимаций (детерминизм — спека, раздел 8).
    pub fn run(&mut self) {
        self.inner.run();
    }

    /// Фигуры последнего кадра.
    pub fn shapes(&self) -> Vec<egui::epaint::ClippedShape> {
        self.inner.output().shapes.clone()
    }

    /// Доступ к киттесту для запросов AccessKit (`get_by_label`, спека, раздел 4).
    pub fn inner(&mut self) -> &mut egui_kittest::Harness<'static> {
        &mut self.inner
    }

    /// Снапшот сцены: строгое сравнение с эталоном (спека, раздел 8). При расхождении
    /// артефакты уходят в temp, тест падает с диагнозом и путями.
    pub fn snapshot(&mut self) {
        // `SnapshotOptions` помечен `#[non_exhaustive]` — struct-literal с тремя полями
        // из чужого крейта не собирается; семантика из брифа (порог 0, ноль терпимых
        // пикселей, эталон в assets/golden) воспроизводится билдером.
        let options = egui_kittest::SnapshotOptions::new()
            .threshold(0.0)
            .max_failed_pixels(0)
            .output_path(golden_dir());
        let mut report = String::new();
        if let Err(error) = self.inner.try_snapshot_options(self.scene, &options) {
            let dir = artifact_dir(self.scene);
            let _ = std::fs::create_dir_all(&dir);
            let mut actual = golden_dir();
            actual.push(format!("{}.new.png", self.scene));
            let mut diff = golden_dir();
            diff.push(format!("{}.diff.png", self.scene));
            let mut to_actual = dir.clone();
            to_actual.push("actual.png");
            let mut to_diff = dir.clone();
            to_diff.push("diff.png");
            move_file(&actual, &to_actual);
            move_file(&diff, &to_diff);
            // Запись в String не может не удасться — `let _ =` законно (conventions, §11).
            let _ = write!(
                report,
                "снапшот `{}` разошёлся с эталоном: {error:?}\nэталон: {}\nфактический кадр: {}\nдиф: {}\n",
                self.scene,
                golden_dir().join(format!("{}.png", self.scene)).display(),
                to_actual.display(),
                to_diff.display(),
            );
        }
        let mut old = golden_dir();
        old.push(format!("{}.old.png", self.scene));
        let _ = std::fs::remove_file(&old);
        // Bless-режим после перезаписи эталона возвращает Ok, но может оставить
        // диф рядом с ним: мусор рядом с эталонами не храним (в ветке ошибки эти
        // файлы уже переехали в temp, так что удаление повторно безопасно).
        let mut stray_new = golden_dir();
        stray_new.push(format!("{}.new.png", self.scene));
        let _ = std::fs::remove_file(&stray_new);
        let mut stray_diff = golden_dir();
        stray_diff.push(format!("{}.diff.png", self.scene));
        let _ = std::fs::remove_file(&stray_diff);
        assert!(report.is_empty(), "{report}");
    }
}

/// Прямоугольник вьюпорта.
pub fn viewport_rect() -> egui::Rect {
    egui::Rect::from_min_size(egui::Pos2::ZERO, VIEWPORT)
}

/// Прямоугольник вьюпорта окон входа.
pub fn login_viewport_rect() -> egui::Rect {
    egui::Rect::from_min_size(egui::Pos2::ZERO, LOGIN_VIEWPORT)
}

/// Прямоугольник узкого вьюпорта.
pub fn narrow_viewport_rect() -> egui::Rect {
    egui::Rect::from_min_size(egui::Pos2::ZERO, NARROW_VIEWPORT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smoke: сцена рисуется, кадр непустой и с фигурами (спека, раздел 12).
    #[test]
    fn smoke_scene_renders_pixels_and_shapes() {
        let mut harness = VisualHarness::scene(
            "smoke_scene",
            Box::new(|ui| {
                ui.label("привет, приёмка");
                // Явный `FontId` с фирменным семейством: тема обязана стоять ещё до
                // кадра инициализации харнесса, иначе глифов Golos не будет.
                ui.label(
                    egui::RichText::new("Тяжёлая проверка шрифта")
                        .font(egui::FontId::new(18.0, kiotalk_client::ui::theme::heavy_family())),
                );
                ui.heading("Хединг на главном слое");
            }),
        );
        harness.run();
        let shapes = harness.shapes();
        assert!(!shapes.is_empty(), "кадр без фигур");
        let pixels = harness.inner().render();
        assert!(pixels.is_ok(), "рендер не удался: {pixels:?}");
    }
}
