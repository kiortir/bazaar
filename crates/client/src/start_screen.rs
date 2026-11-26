//! Стартовый экран старого интерфейса: имя, ссылка на сервер, «Войти».

use kiotalk_core::link::Link;
use kiotalk_core::APP_NAME;

pub const UNREADABLE_LINK: &str =
    "Не получилось прочитать ссылку. Вставьте ссылку, которую вам прислали.";

/// Состояние стартового экрана.
pub struct StartForm {
    pub name: String,
    pub link: String,
    pub error: Option<StartError>,
}

impl StartForm {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            link: String::new(),
            error: None,
        }
    }
}

/// Сообщение об ошибке на стартовом экране. Для `retryable` рисуется кнопка «Повторить».
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartError {
    pub text: String,
    pub retryable: bool,
}

/// Действие на стартовом экране.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartAction {
    Join,
    /// Войти с теми же именем и ссылкой после ошибки.
    Retry,
}

/// Проверяет форму входа и обрезает пробелы. Имя — не длиннее 64 символов, как требует сервис.
/// Ссылка должна читаться: тогда её проверит сервис, а не разбирается ли она — видно сразу.
pub fn validate_join_form(name: &str, link: &str) -> Result<(String, Link), &'static str> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("Введите имя");
    }
    if name.chars().count() > 64 {
        return Err("Имя длиннее 64 символов");
    }
    let link = Link::parse(link).map_err(|_| UNREADABLE_LINK)?;
    Ok((name, link))
}

/// Рисует стартовый экран и возвращает действия пользователя за этот кадр.
pub fn show(ui: &mut egui::Ui, form: &mut StartForm) -> Vec<StartAction> {
    let mut actions = Vec::new();
    egui::CentralPanel::default().show(ui, |ui| {
        ui.heading(APP_NAME);
        ui.horizontal(|ui| {
            ui.label("Имя");
            ui.add(egui::TextEdit::singleline(&mut form.name).desired_width(240.0));
        });
        ui.horizontal(|ui| {
            ui.label("Ссылка");
            ui.add(egui::TextEdit::singleline(&mut form.link).desired_width(460.0));
        });
        if let Some(error) = &form.error {
            ui.horizontal(|ui| {
                ui.colored_label(egui::Color32::RED, error.text.as_str());
                if error.retryable && ui.small_button("Повторить").clicked() {
                    actions.push(StartAction::Retry);
                }
            });
        }
        if ui.add(egui::Button::new("Войти")).clicked() {
            actions.push(StartAction::Join);
        }
    });
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "http://x.example/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";

    #[test]
    fn name_and_link_are_trimmed() {
        let (name, link) = validate_join_form("  Анна ", &format!(" {URL} ")).unwrap();
        assert_eq!(name, "Анна");
        assert_eq!(link.url(), URL);
    }

    #[test]
    fn empty_fields_are_reported_in_order() {
        assert_eq!(validate_join_form("   ", ""), Err("Введите имя"));
        assert_eq!(validate_join_form("Анна", "  "), Err(UNREADABLE_LINK));
    }

    #[test]
    fn long_name_is_rejected() {
        assert_eq!(validate_join_form(&"я".repeat(65), URL), Err("Имя длиннее 64 символов"));
        assert!(validate_join_form(&"я".repeat(64), URL).is_ok());
    }

    #[test]
    fn old_link_format_is_unreadable() {
        // Ссылка прежних встреч — с комнатой, сроком, подписью и ключом — больше не читается:
        // второго пути проверки в клиенте нет.
        let old = "http://x.example/j#r=room1&e=2000&s=signature&k=key";
        assert_eq!(validate_join_form("Анна", old), Err(UNREADABLE_LINK));
        assert_eq!(UNREADABLE_LINK, "Не получилось прочитать ссылку. Вставьте ссылку, которую вам прислали.");
    }
}
