//! Сцены экрана «Ваши серверы» (спека, раздел 6).
use crate::ui::screens::servers::{self, Servers};
use crate::ui::visual::scenes::Scene;
use kiotalk_core::settings::Settings;

/// Пустой список серверов.
// «почему»: состояние пересоздаётся на каждый кадр — экран без внутреннего
// анимационного состояния, для пустого списка этого достаточно (egui immediate-mode).
fn servers_empty_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    Box::new(move |ui| {
        let mut state = Servers::default();
        let settings = Settings::default();
        let _ = servers::show(ui, &mut state, &settings);
    })
}

pub(crate) fn inventory() -> Vec<Scene> {
    vec![Scene {
        name: "servers_empty",
        ui: servers_empty_ui,
        allowed_overlaps: &[],
    }]
}
