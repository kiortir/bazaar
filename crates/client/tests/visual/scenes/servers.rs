//! Сцены экрана «Ваши серверы» (У5 5.1): список с сервиса, строка состояния и
//! строка пользователя внизу (Р14).
use crate::scenes::{Scene, Settle};
use kiotalk_client::api::{Account, ServerBrief};
use kiotalk_client::ui::screens::servers::{self, Servers, ServersStatus};
use kiotalk_client::ui::screens::shell;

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

/// Учётная запись пользователя — копия фикстур тестов окна (`testkit::account`):
/// «Дима» с логином «dima». Строка пользователя красится по `Account.id` (Р18).
fn account() -> Account {
    Account {
        id: "me-id".into(),
        username: "dima".into(),
        display_name: "Дима".into(),
        is_admin: false,
    }
}

/// Один кадр экрана: тот же вызов `show`, что у машины состояний окна. Строка
/// пользователя — по учётной записи (Р14). Состояние вынесено из замыкания: поповер
/// строки живёт между кадрами, но единый стиль с остальными сценами дешевле
/// в сопровождении.
fn draw_screen(ui: &mut egui::Ui, state: &mut Servers) {
    let _ = servers::show(ui, state, Some(&account()));
}

/// Готовый список: строки со знаком и именем, последняя открытая — «Штаб» (5.1, Р10);
/// внизу — строка пользователя «Дима · @dima» с «Выйти».
fn servers_list_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = Servers {
        status: ServersStatus::Ready,
        list: list(&[
            ("id-штаб", "Штаб"),
            ("id-кладовка", "Кладовка"),
            ("id-переговорка", "Переговорка"),
        ]),
        chrome: shell::Chrome::default(),
    };
    Box::new(move |ui| draw_screen(ui, &mut state))
}

/// «Получаем список…»: загрузка рисует только строку состояния (5.1). Учётной записи
/// ещё нет — молчаливая проверка `/api/me` идёт, и строки пользователя тоже нет (Р8).
fn servers_loading_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut state = Servers {
        status: ServersStatus::Loading,
        list: Vec::new(),
        chrome: shell::Chrome::default(),
    };
    Box::new(move |ui| {
        let _ = servers::show(ui, &mut state, None);
    })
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
