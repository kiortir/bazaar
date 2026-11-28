//! Сцены экрана «Добавить сервер» и проверки ссылки (спека, раздел 6).
use std::time::{Duration, Instant};

use crate::scenes::Scene;
use kiotalk_client::api::{ApiError, RoomInfo, ServerBrief, ServerInfo};
use kiotalk_client::ui::screens::connect::check::LinkCheck;
use kiotalk_client::ui::screens::connect::{self, Connect};
use kiotalk_core::settings::Settings;

/// Ссылка-образец из тестов экрана (`mod tests`): валидный адрес сервиса ссылок.
const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";

/// Данные сервера за валидной ссылкой — копия хелпера `mod tests` экрана.
/// («почему»: тестовые хелперы экрана наружу не видны; дублирование фикстур
/// принято префлайт-решением.)
fn server(name: &str) -> ServerInfo {
    ServerInfo {
        server: ServerBrief {
            id: "Ab3xYzQwEr12".into(),
            name: name.into(),
        },
        rooms: vec![RoomInfo {
            id: "default".into(),
            name: "Default".into(),
        }],
    }
}

/// Состояние экрана как у хелпера `connect()` из `mod tests`: имя заполнено,
/// ссылка пуста, диалог закрыт.
fn state() -> Connect {
    Connect {
        link_text: String::new(),
        check: LinkCheck::default(),
        name: "Анна".into(),
        name_error: None,
        create: None,
    }
}

/// Приводит проверку ссылки к заданному исходу тем же путём, что и тесты экрана
/// (хелпер `checked`): правка поля, пауза 400 мс, ответ сервиса.
// «почему»: `if let` вместо `expect` — §19 запрещает разворачивание даже в
/// тестах; ссылка-образец всегда разбирается, ветка всегда срабатывает.
fn checked(mut screen: Connect, result: &Result<ServerInfo, ApiError>) -> Connect {
    screen.link_text = URL.into();
    screen.check.on_edit(URL, Instant::now());
    if let Some(link) = screen.check.due(Instant::now() + Duration::from_millis(400)) {
        screen.check.set_result(&link, result);
    }
    screen
}

/// Один кадр экрана: тот же вызов `show`, что у машины состояний приложения.
// «почему»: `show` принимает `Context` отдельно от `Ui`, а `ui.ctx()` занимает
// `ui` иммутабельно — контекст клонируется (`Context` — дуговой указатель).
fn draw(ui: &mut egui::Ui, screen: &mut Connect, settings: &Settings) {
    let ctx = ui.ctx().clone();
    let _ = connect::show(ui, &ctx, screen, settings);
}

/// Ввод валидной ссылки по мере ввода: сервер признан, под полем его имя (5.1, 8.2).
// «почему»: состояние вынесено из замыкания и живёт между кадрами харнесса;
// запрос проверки уже выдан (`issued`), поэтому кадры не меняют её исход.
fn connect_link_typing_valid_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut screen = checked(state(), &Ok(server("Штаб")));
    let settings = Settings::default();
    Box::new(move |ui| draw(ui, &mut screen, &settings))
}

/// Ввод невалидной ссылки: сервис ответил 403, отказ под полем (5.1, 8.2).
// «почему»: состояние вынесено из замыкания — как у `connect_link_typing_valid`.
fn connect_link_typing_invalid_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut screen = checked(state(), &Err(ApiError::InvalidLink));
    let settings = Settings::default();
    Box::new(move |ui| draw(ui, &mut screen, &settings))
}

/// Экран «Создать сервер» (5.6): диалог открыт с предзаполнением из настроек.
// «почему»: состояние с открытым диалогом вынесено из замыкания: первый кадр
// модала — sizing-pass с надписями-заглушками, по-настоящему диалог рисует
// только следующий кадр (`run` харнесса дожидается его сам), поэтому
// `Some(create)` обязан жить между кадрами. Открытие — прямым `open_create`,
// как в тестах диалога: клик-хореография `show_offscreen` служит проверке
// действий экрана, сцене она не нужна.
fn connect_create_screen_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut screen = state();
    let settings = Settings {
        organizer_secret: "organizer".into(),
        server_url: "https://<service-domain>".into(),
        ..Settings::default()
    };
    screen.open_create(&settings);
    Box::new(move |ui| draw(ui, &mut screen, &settings))
}

/// Ошибка стадии проверки: сервис не ответил — «Сервер недоступен» и «Повторить» (8.2).
// «почему»: состояние вынесено из замыкания — как у `connect_link_typing_valid`.
fn connect_check_error_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut screen = checked(state(), &Err(ApiError::ServerUnavailable));
    let settings = Settings::default();
    Box::new(move |ui| draw(ui, &mut screen, &settings))
}

pub fn inventory() -> Vec<Scene> {
    vec![
        Scene {
            name: "connect_link_typing_valid",
            ui: connect_link_typing_valid_ui,
            allowed_overlaps: &[],
        },
        Scene {
            name: "connect_link_typing_invalid",
            ui: connect_link_typing_invalid_ui,
            allowed_overlaps: &[],
        },
        Scene {
            name: "connect_create_screen",
            ui: connect_create_screen_ui,
            allowed_overlaps: &[],
        },
        Scene {
            name: "connect_check_error",
            ui: connect_check_error_ui,
            allowed_overlaps: &[],
        },
    ]
}
