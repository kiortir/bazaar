//! Сцены экрана «Добавить сервер» (спека, раздел 6): честный отказ входа по ссылке
//! и диалог «Создать сервер» (спека У2, раздел 7 — снято в У6).
use crate::scenes::Scene;
use kiotalk_client::ui::screens::connect::Connect;
use kiotalk_core::settings::Settings;

/// Ссылка-образец из тестов экрана (`mod tests`): непустой ввод для честного отказа.
const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";

/// Состояние экрана как у хелпера `connect()` из `mod tests`: имя заполнено,
/// ссылка пуста, диалог закрыт.
fn state() -> Connect {
    Connect {
        link_text: String::new(),
        check: kiotalk_client::ui::screens::connect::check::LinkCheck::default(),
        name: "Анна".into(),
        name_error: None,
        create: None,
    }
}

/// Один кадр экрана: тот же вызов `show`, что у машины состояний приложения.
// «почему»: `show` принимает `Context` отдельно от `Ui`, а `ui.ctx()` занимает
// `ui` иммутабельно — контекст клонируется (`Context` — дуговой указатель).
fn draw(ui: &mut egui::Ui, screen: &mut Connect, settings: &Settings) {
    let ctx = ui.ctx().clone();
    let _ = kiotalk_client::ui::screens::connect::show(ui, &ctx, screen, settings);
}

/// Ввод ссылки на экране «Добавить сервер»: под полем честный отказ — вход по ссылке
/// выключен (спека У2, раздел 7). Закрепляет вид единственного статуса ввода.
// «почему»: состояние вынесено из замыкания и живёт между кадрами харнесса; экран
// без сетевого состояния, ввод переводится в отказ один раз до первого кадра.
fn connect_link_entry_disabled_ui() -> Box<dyn FnMut(&mut egui::Ui) + 'static> {
    let mut screen = state();
    screen.link_text = URL.into();
    screen.check.on_edit(URL);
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

pub fn inventory() -> Vec<Scene> {
    vec![
        Scene {
            name: "connect_link_entry_disabled",
            ui: connect_link_entry_disabled_ui,
            allowed_overlaps: &[],
        },
        Scene {
            name: "connect_create_screen",
            ui: connect_create_screen_ui,
            allowed_overlaps: &[],
        },
    ]
}
