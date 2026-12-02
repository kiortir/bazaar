//! Экран «Вход» (У5, 5.1): адрес сервиса, логин и пароль учётной записи, строка
//! состояния и «Войти».
//!
//! Сети экран не касается: вход запускает машина состояний окна (`handle_login_action`),
//! ответ приходит в поля `status`/`error`, а экран только сообщает о намерениях
//! пользователя — `LoginAction`. Правка любого поля снимает ошибку — здесь же, в `show`.

use crate::ui::screens::{self, SIDE, TOP};
use crate::ui::theme;
use crate::ui::widgets::{field, link_button, primary_button_on, server_badge, status_row};

/// Состояние проверки формы: простаивает или «Подключаемся…» (Р7: enum-машина, не флаги).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoginStatus {
    #[default]
    Idle,
    Checking,
}

/// Действие пользователя на экране «Вход»: «Войти» — кнопкой, Enter в любом поле или
/// «Повторить» у строки «Сервер недоступен».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginAction {
    SignIn,
}

/// Состояние экрана «Вход».
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Login {
    pub service_url: String,
    pub username: String,
    pub password: String,
    pub status: LoginStatus,
    /// Отказ входа в строке состояния; `None` — строки нет.
    pub error: Option<&'static str>,
}

impl Login {
    /// Форма готова к отправке (Р9): все поля непустые (пробелы — не текст) и проверка
    /// не идёт. Одна проверка для кнопки, Enter и машины. Для пароля это только проверка
    /// пустоты: в запрос он уходит как введён, без обрезки краёв (`handle_login_action`).
    #[must_use]
    pub fn ready(&self) -> bool {
        self.status == LoginStatus::Idle
            && !self.service_url.trim().is_empty()
            && !self.username.trim().is_empty()
            && !self.password.trim().is_empty()
    }

    /// У отказа есть «Повторить»: только когда сервис не ответил (У5, 5.1).
    #[must_use]
    pub fn retryable(&self) -> bool {
        self.error == Some(NO_SERVER)
    }
}

/// Тексты экрана (У5, раздел 6).
const HEADING: &str = "Вход";
const SERVICE_LABEL: &str = "Адрес сервиса";
const SERVICE_HINT: &str = "Например, talk.example.com";
const USERNAME_LABEL: &str = "Логин";
const PASSWORD_LABEL: &str = "Пароль";
const SIGN_IN: &str = "Войти";
const CHECKING: &str = "Подключаемся…";
/// Отказ входа: логин или пароль неверны. `pub`: машина ставит ту же строку в `error`.
pub const BAD_CREDENTIALS: &str = "Неверный логин или пароль";
/// Отказ входа: сервис не ответил — единственный отказ с «Повторить». `pub`: машина
/// ставит ту же строку в `error`.
pub const NO_SERVER: &str = "Сервер недоступен";
const RETRY: &str = "Повторить";

/// Строка состояния резервирует высоту и пустой (прототип: `min-height: 20px`):
/// «Войти» не прыгает, когда строка появляется.
const STATUS_HEIGHT: f32 = 20.0;

/// Рисует экран и возвращает действия пользователя за этот кадр.
pub fn show(ui: &mut egui::Ui, state: &mut Login) -> Vec<LoginAction> {
    let mut actions = Vec::new();

    // Внизу окна — строка о шифровании (5.1); над ней — весь экран.
    screens::encryption_line(ui);

    egui::CentralPanel::default()
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            left: SIDE,
            right: SIDE,
            top: TOP,
            bottom: 0,
        }))
        .show(ui, |ui| {
            // Знак приложения и заголовок (5.1).
            server_badge(ui, kiotalk_core::APP_NAME, 44.0);
            ui.add_space(20.0); // знак отстоит от заголовка на 28 с межвиджетным интервалом
            ui.heading(HEADING);
            ui.add_space(22.0); // первое поле на 30 ниже заголовка

            let service = field(
                ui,
                SERVICE_LABEL,
                Some(SERVICE_HINT),
                "login-service",
                &mut state.service_url,
                false,
            );
            ui.add_space(14.0); // ряды полей на 22 друг от друга
            let username = field(ui, USERNAME_LABEL, None, "login-username", &mut state.username, false);
            ui.add_space(14.0);
            let password = field(ui, PASSWORD_LABEL, None, "login-password", &mut state.password, true);
            // Правка любого поля снимает ошибку (У5, 5.1).
            if service.changed() || username.changed() || password.changed() {
                state.error = None;
            }

            status_line(ui, state, &mut actions);

            ui.add_space(20.0); // «Войти» на 28 ниже строки состояния
            let ready = state.ready();
            if primary_button_on(ui, SIGN_IN, ready).clicked() {
                actions.push(LoginAction::SignIn);
            }
            // Enter в любом поле равноценен «Войти» (У5, 5.1): однострочное поле теряет
            // фокус на Enter — по этому признаку нажатие и ловится.
            let enter = [service, username, password]
                .into_iter()
                .any(|response| response.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter && ready {
                actions.push(LoginAction::SignIn);
            }
        });

    actions
}

/// Строка состояния под полями (5.1): «Подключаемся…» с спиннером, пока идёт проверка;
/// отказ — красным, у недоступного сервиса рядом «Повторить».
fn status_line(ui: &mut egui::Ui, state: &Login, actions: &mut Vec<LoginAction>) {
    ui.vertical(|ui| {
        ui.set_min_height(STATUS_HEIGHT);
        match state.status {
            LoginStatus::Checking => status_row(ui, true, CHECKING),
            LoginStatus::Idle => {
                if let Some(error) = state.error {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(error).small().color(theme::RED_TEXT));
                        if state.retryable() && link_button(ui, RETRY).clicked() {
                            actions.push(LoginAction::SignIn);
                        }
                    });
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Нарисованные тексты кадра.
    type Texts = Vec<String>;

    /// Окно «Входа» — 760×600.
    fn input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
            events,
            ..Default::default()
        }
    }

    /// Один кадр с событиями ввода: действия и тексты кадра.
    fn frame(ctx: &egui::Context, state: &mut Login, events: Vec<egui::Event>) -> (Vec<LoginAction>, Texts) {
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input(events), |ui| actions = show(ui, state));
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        let texts = shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_string()),
                _ => None,
            })
            .collect();
        (actions, texts)
    }

    /// Рисует окно без ввода: первый кадр раскладывает виджеты, смотрим второй.
    fn show_offscreen(ctx: &egui::Context, state: &mut Login) -> (Vec<LoginAction>, Texts) {
        let _ = frame(ctx, state, Vec::new());
        frame(ctx, state, Vec::new())
    }

    /// Заполненная форма: адрес запомнен, логин и пароль введены.
    fn filled() -> Login {
        Login {
            service_url: "https://<service-domain>".into(),
            username: "dima".into(),
            password: "пароль".into(),
            ..Login::default()
        }
    }

    fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        }
    }

    /// Положение подписи после прогревочного кадра (первый кадр раскладывает виджеты).
    fn label_pos(ctx: &egui::Context, state: &mut Login, label: &str) -> egui::Pos2 {
        let _ = frame(ctx, state, Vec::new());
        let mut output = ctx.run_ui(input(Vec::new()), |ui| {
            let _ = show(ui, state);
        });
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos),
                _ => None,
            })
            .unwrap_or_else(|| panic!("подпись «{label}» не нарисована"))
    }

    /// Фокус в поле под подписью: клик внутрь поля кадрами нажатия и отпускания.
    fn focus_field(ctx: &egui::Context, state: &mut Login, label: &str) {
        let at = label_pos(ctx, state, label);
        // Поле начинается под подписью (её высота и интервал 8) и тянется на всю ширину.
        let inside = egui::pos2(at.x + 40.0, at.y + 18.0 + 8.0 + 16.0);
        let _ = frame(ctx, state, vec![press(inside, true)]);
        let _ = frame(ctx, state, vec![press(inside, false)]);
    }

    #[test]
    fn first_run_shows_the_heading_fields_and_hint() {
        let ctx = egui::Context::default();
        let mut state = Login::default();
        let (actions, texts) = show_offscreen(&ctx, &mut state);
        assert!(actions.is_empty(), "без ввода действий нет");
        for text in [
            HEADING,
            SERVICE_LABEL,
            SERVICE_HINT,
            USERNAME_LABEL,
            PASSWORD_LABEL,
            SIGN_IN,
            "Соединение защищено шифрованием",
        ] {
            assert!(texts.iter().any(|t| t == text), "«{text}» не нарисован");
        }
        assert!(
            !texts.iter().any(|t| t == "Добавить сервер" || t == "Забыть"),
            "кнопок мира ссылок нет"
        );
    }

    #[test]
    fn status_line_names_checking_and_refusals() {
        let ctx = egui::Context::default();
        let mut state = filled();
        state.status = LoginStatus::Checking;
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(texts.iter().any(|t| t == CHECKING), "«Подключаемся…» нарисовано");

        let mut state = filled();
        state.error = Some(BAD_CREDENTIALS);
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(texts.iter().any(|t| t == BAD_CREDENTIALS));
        assert!(!texts.iter().any(|t| t == RETRY), "у неверного логина «Повторить» нет");

        let mut state = filled();
        state.error = Some(NO_SERVER);
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(texts.iter().any(|t| t == NO_SERVER));
        assert!(
            texts.iter().any(|t| t == RETRY),
            "у недоступного сервиса есть «Повторить»"
        );

        let mut state = filled();
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(
            !texts
                .iter()
                .any(|t| t == CHECKING || t == BAD_CREDENTIALS || t == NO_SERVER || t == RETRY),
            "без состояний строка состояния пуста"
        );
    }

    #[test]
    fn ready_needs_every_field_and_no_check_in_flight() {
        assert!(!Login::default().ready(), "пустая форма не готова");
        let mut state = filled();
        assert!(state.ready(), "заполненная форма готова");
        state.username = "   ".into();
        assert!(!state.ready(), "пробелы — не текст");
        state.username = "dima".into();
        state.status = LoginStatus::Checking;
        assert!(!state.ready(), "пока идёт проверка — не готова");
    }

    #[test]
    fn enter_in_any_field_signs_in_when_ready() {
        let ctx = egui::Context::default();
        let enter = egui::Event::Key {
            key: egui::Key::Enter,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
            physical_key: None,
        };
        for label in [SERVICE_LABEL, USERNAME_LABEL, PASSWORD_LABEL] {
            let mut state = filled();
            focus_field(&ctx, &mut state, label);
            let (actions, _) = frame(&ctx, &mut state, vec![enter.clone()]);
            assert_eq!(actions, [LoginAction::SignIn], "Enter в поле «{label}» — «Войти»");
        }
        // Форма не готова — Enter молчит.
        let mut state = filled();
        state.password.clear();
        focus_field(&ctx, &mut state, USERNAME_LABEL);
        let (actions, _) = frame(&ctx, &mut state, vec![enter]);
        assert!(actions.is_empty(), "с пустым паролем Enter ничего не отправляет");
    }

    #[test]
    fn password_is_masked() {
        let ctx = egui::Context::default();
        let mut state = filled();
        let (_, texts) = show_offscreen(&ctx, &mut state);
        assert!(
            !texts.iter().any(|t| t == "пароль"),
            "пароль открытым текстом не рисуется"
        );
        assert!(texts.iter().any(|t| t.starts_with('•')), "пароль маскируется точками");
    }
}
