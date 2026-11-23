//! Стартовый экран и окно настроек.

use kiotalk_core::{APP_NAME, settings::Settings};

pub const HINT_FIRST_RUN: &str =
    "Задайте секрет организатора: с ним можно создавать встречи. Можно пропустить и указать позже в настройках.";
pub const HINT_NO_SERVER: &str =
    "Укажите адрес сервера, чтобы создавать встречи. Например: http://127.0.0.1:8080";
pub const HINT_NO_SECRET: &str = "Введите секрет организатора, чтобы создавать встречи";
pub const HINT_BAD_SECRET: &str = "Секрет организатора неверен. Проверьте его и сохраните настройки";
pub const BAD_SERVER_URL: &str = "Адрес сервера должен начинаться с http:// или https://";

const SERVER_EXAMPLE: &str = "http://127.0.0.1:8080";

/// Состояние стартового экрана.
pub struct StartForm {
    pub name: String,
    pub link: String,
    pub error: Option<StartError>,
    /// Срок ссылки, которую только что создали.
    pub created_until: Option<String>,
    /// Ждём ответа сервиса на «Создать встречу».
    pub busy: bool,
}

impl StartForm {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            link: String::new(),
            error: None,
            created_until: None,
            busy: false,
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
    OpenSettings,
    CreateMeeting,
}

/// Действие в окне настроек.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsAction {
    Save,
    /// Закрыть окно, не сохраняя.
    Close,
}

/// Проверяет форму входа и обрезает пробелы. Имя — не длиннее 64 символов, как требует сервис.
pub fn validate_join_form(name: &str, link: &str) -> Result<(String, String), &'static str> {
    let (name, link) = (name.trim().to_string(), link.trim().to_string());
    if name.is_empty() {
        return Err("Введите имя");
    }
    if name.chars().count() > 64 {
        return Err("Имя длиннее 64 символов");
    }
    if link.is_empty() {
        return Err("Вставьте ссылку на встречу");
    }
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
            if ui.small_button("Скопировать").clicked() && !form.link.trim().is_empty() {
                ui.ctx().copy_text(form.link.trim().to_string());
            }
        });
        if let Some(error) = &form.error {
            ui.horizontal(|ui| {
                ui.colored_label(egui::Color32::RED, error.text.as_str());
                if error.retryable && ui.small_button("Повторить").clicked() {
                    actions.push(StartAction::Retry);
                }
            });
        }
        if let Some(until) = &form.created_until {
            ui.label(format!("Встреча создана. Ссылка действует до {until} (время UTC)"));
        }
        if form.busy {
            ui.label("Создание встречи…");
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(!form.busy, egui::Button::new("Войти")).clicked() {
                actions.push(StartAction::Join);
            }
            if ui.add_enabled(!form.busy, egui::Button::new("Создать встречу")).clicked() {
                actions.push(StartAction::CreateMeeting);
            }
            if ui.button("Настройки").clicked() {
                actions.push(StartAction::OpenSettings);
            }
        });
    });
    actions
}

/// Рисует окно настроек и возвращает действия пользователя за этот кадр.
pub fn show_settings(
    ctx: &egui::Context,
    draft: &mut Settings,
    hint: Option<&'static str>,
    error: Option<&str>,
    first_run: bool,
) -> Vec<SettingsAction> {
    let mut actions = Vec::new();
    egui::Window::new("Настройки")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            if let Some(hint) = hint {
                ui.label(hint);
            }
            ui.horizontal(|ui| {
                ui.label("Адрес сервера");
                ui.add(egui::TextEdit::singleline(&mut draft.server_url).desired_width(280.0).hint_text(SERVER_EXAMPLE));
            });
            ui.horizontal(|ui| {
                ui.label("Секрет организатора");
                ui.add(egui::TextEdit::singleline(&mut draft.organizer_secret).desired_width(280.0));
            });
            ui.small("Секрет хранится открытым текстом: он только разрешает создавать встречи.");
            if let Some(error) = error {
                ui.colored_label(egui::Color32::RED, error);
            }
            ui.horizontal(|ui| {
                if ui.button("Сохранить").clicked() {
                    actions.push(SettingsAction::Save);
                }
                let close = if first_run { "Пропустить" } else { "Отмена" };
                if ui.button(close).clicked() {
                    actions.push(SettingsAction::Close);
                }
            });
        });
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_and_link_are_trimmed() {
        let expected = Ok(("Анна".to_string(), "http://x.example/j#r=1".to_string()));
        assert_eq!(validate_join_form("  Анна ", " http://x.example/j#r=1 "), expected);
    }

    #[test]
    fn empty_fields_are_reported_in_order() {
        assert_eq!(validate_join_form("   ", ""), Err("Введите имя"));
        assert_eq!(validate_join_form("Анна", "  "), Err("Вставьте ссылку на встречу"));
    }

    #[test]
    fn long_name_is_rejected() {
        assert_eq!(validate_join_form(&"я".repeat(65), "http://x.example"), Err("Имя длиннее 64 символов"));
        assert!(validate_join_form(&"я".repeat(64), "http://x.example").is_ok());
    }
}
