//! Сцены экрана «Ваши серверы» (спека, раздел 6).
use crate::ui::screens::servers::{self, Servers};
use crate::ui::visual::scenes::Scene;
use kiotalk_core::settings::{RememberedServer, Settings};

/// Секрет ссылки-пустышки для сцен: экран ссылку не разбирает, сети нет (§5).
/// Строка взята из тестов экрана (`mod tests`), чтобы сцена выглядела как реальный список.
const SECRET: &str = "Ab3xYzQwEr12Cd5LmNo9Pq";

/// Настройки с серверами из пар (идентификатор, имя) — минимальная копия хелпера
/// `mod tests` экрана: тестовые хелперы экрана наружу не видны.
fn settings_with(servers: &[(&str, &str)]) -> Settings {
    Settings {
        servers: servers
            .iter()
            .map(|(id, name)| RememberedServer {
                id: (*id).to_string(),
                name: (*name).to_string(),
                url: format!("https://<service-domain>/j#s={SECRET}"),
            })
            .collect(),
        ..Settings::default()
    }
}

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

/// Список с тремя серверами: строки со знаком, именем и «Забыть» (5.1).
// «почему»: состояние пересоздаётся на каждый кадр — как у `servers_empty`; строки
// списка без внутреннего состояния, подсветка наведения в тестах не возникает.
fn servers_list_with_three_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    Box::new(move |ui| {
        let mut state = Servers::default();
        let settings = settings_with(&[
            ("id-штаб", "Штаб"),
            ("id-кладовка", "Кладовка"),
            ("id-переговорка", "Переговорка"),
        ]);
        let _ = servers::show(ui, &mut state, &settings);
    })
}

pub(crate) fn inventory() -> Vec<Scene> {
    vec![
        Scene {
            name: "servers_empty",
            ui: servers_empty_ui,
            allowed_overlaps: &[],
        },
        Scene {
            name: "servers_list_with_three",
            ui: servers_list_with_three_ui,
            allowed_overlaps: &[],
        },
        // меню сервера («Пригласить по ссылке») — сцена shell (задача 8)
        // popover пользователя — сцена shell (задача 8)
    ]
}
