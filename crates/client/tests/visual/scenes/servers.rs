//! Сцены экрана «Ваши серверы» (У5 5.1): список с сервиса и строка состояния.
use crate::scenes::{Scene, Settle};
use kiotalk_client::api::ServerBrief;
use kiotalk_client::ui::screens::servers::{self, Servers, ServersStatus};

/// Список из пар (идентификатор, имя), как у прототипа: три сервера.
fn list(servers: &[(&str, &str)]) -> Vec<ServerBrief> {
    servers
        .iter()
        .map(|(id, name)| ServerBrief {
            id: (*id).to_string(),
            name: (*name).to_string(),
        })
        .collect()
}

/// Один кадр экрана: тот же вызов `show`, что у машины состояний окна. Состояние
/// вынесено из замыкания: экран без внутреннего состояния между кадрами, но единый
/// стиль с остальными сценами дешевле в сопровождении.
fn draw_screen(ui: &mut egui::Ui, state: &mut Servers) {
    let _ = servers::show(ui, state);
}

/// Готовый список: строки со знаком и именем, последняя открытая — «Штаб» (5.1, Р10).
fn servers_list_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = Servers {
        status: ServersStatus::Ready,
        list: list(&[
            ("id-штаб", "Штаб"),
            ("id-кладовка", "Кладовка"),
            ("id-переговорка", "Переговорка"),
        ]),
    };
    Box::new(move |ui| draw_screen(ui, &mut state))
}

/// «Получаем список…»: загрузка рисует только строку состояния (5.1).
fn servers_loading_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = Servers {
        status: ServersStatus::Loading,
        list: Vec::new(),
    };
    Box::new(move |ui| draw_screen(ui, &mut state))
}

pub fn inventory() -> Vec<Scene> {
    vec![
        Scene {
            name: "servers_list",
            ui: servers_list_ui,
            settle: Settle::Run,
            allowed_overlaps: &[],
        },
        // Строка «Получаем список…» рисуется со спиннером: он просит перерисовку каждый
        // кадр, поэтому кадр для снапшота — фиксированным числом шагов.
        Scene {
            name: "servers_loading",
            ui: servers_loading_ui,
            settle: Settle::Steps(12),
            allowed_overlaps: &[],
        },
    ]
}
