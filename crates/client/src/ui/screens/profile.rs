//! Диалог «Профиль» (У5 5.5): отображаемое имя и смена пароля — две независимые
//! секции, ошибки сервиса — под полем своей секции.
//!
//! Сети диалог не касается: кнопки отдают действия (`ProfileAction`), запросы шлёт и
//! ответы применяет машина состояний окна. Формулировки отказа приходят готовыми
//! константами (`&'static str`): сервис шлёт только коды (Р17); правка полей снимает
//! ошибку своей секции здесь же, в `show` (как на «Входе»).

use crate::ui::theme;
use crate::ui::widgets::{self, field};

/// Тексты диалога (У5 5.5, раздел 6).
const PROFILE: &str = "Профиль";
const NAME_SECTION: &str = "Отображаемое имя";
const SAVE: &str = "Сохранить";
const NAME_NOTE: &str = "Новое имя появится при следующем входе в комнату.";
const PASSWORD_SECTION: &str = "Смена пароля";
const OLD_PASSWORD: &str = "Старый пароль";
const NEW_PASSWORD: &str = "Новый пароль";
const CHANGE_PASSWORD: &str = "Сменить пароль";
const CLOSE: &str = "Закрыть";
#[cfg(windows)]
const DEVICES: &str = "Устройства";
#[cfg(windows)]
const RECOGNITION: &str = "Распознавание";

/// Формулировки отказа (Р17) — клиентские, сервис шлёт только коды. `pub(crate)`:
/// машина состояний ставит те же строки в ошибки секций.
pub(crate) const WRONG_OLD_PASSWORD: &str = "Старый пароль неверен";
pub(crate) const NAME_NOT_SAVED: &str = "Не удалось сохранить имя";
/// Тост после смены пароля (У5 6): перелогин прошел, новый токен сохранён.
pub(crate) const PASSWORD_CHANGED: &str = "Пароль изменён";

/// Границы имени и пароля (Р15; уточнение У5 Р26): имя до 64 скаляров, пароль 8–128.
/// Верхняя граница имени приходит от сервиса, парольные — локальная проверка кнопки.
pub(crate) const NAME_MAX: usize = 64;
const PASSWORD_MIN: usize = 8;
const PASSWORD_MAX: usize = 128;

/// Действие пользователя в диалоге.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileAction {
    #[cfg(windows)]
    Recognition,
    #[cfg(windows)]
    Devices,
    /// «Сохранить» в секции имени.
    SaveName,
    /// «Сменить пароль» в секции пароля.
    ChangePassword,
    /// «Закрыть», фон или Esc.
    Close,
}

/// Состояние диалога «Профиль» между кадрами: черновики полей и ошибки секций.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "доступность двух диалогов, правка имени и занятость формы независимы"
)]
pub struct Profile {
    /// Номер сборки, отображаемый в нижней части окна.
    pub version: &'static str,
    #[cfg(windows)]
    pub recognition_available: bool,
    #[cfg(windows)]
    pub devices_available: bool,
    /// Черновик отображаемого имени; стартует с текущего имени учётной записи.
    pub name: String,
    /// Поле имени менялось: «Сохранить» неактивна, пока нет.
    pub name_dirty: bool,
    pub old_password: String,
    pub new_password: String,
    /// Отказ секции имени; `None` — строки нет.
    pub name_error: Option<&'static str>,
    /// Отказ секции пароля; `None` — строки нет.
    pub password_error: Option<&'static str>,
    /// Запрос в полёте: кнопки обеих секций неактивны до ответа.
    pub busy: bool,
}

impl Profile {
    /// Диалог с черновиком имени из учётной записи; поля пароля пусты, ошибок нет.
    #[must_use]
    pub fn new(display_name: String) -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            #[cfg(windows)]
            devices_available: false,
            #[cfg(windows)]
            recognition_available: false,
            name: display_name,
            name_dirty: false,
            old_password: String::new(),
            new_password: String::new(),
            name_error: None,
            password_error: None,
            busy: false,
        }
    }

    /// «Сохранить» активна: поле менялось и имя в скалярах 1–64 (`chars().count()`).
    /// Пробелы внутри допустимы; одни пробелы — не имя (сервис отбрасывает края).
    #[must_use]
    pub fn name_ready(&self) -> bool {
        let len = self.name.trim().chars().count();
        self.name_dirty && (1..=NAME_MAX).contains(&len)
    }

    /// «Сменить пароль» активна: оба поля непусты и новый пароль 8–128 скаляров (Р15).
    #[must_use]
    pub fn password_ready(&self) -> bool {
        let len = self.new_password.chars().count();
        !self.old_password.is_empty() && (PASSWORD_MIN..=PASSWORD_MAX).contains(&len)
    }
}

/// Рисует диалог поверх экрана и возвращает действия пользователя за этот кадр.
/// «Узкий» диалог 460 px (У5 5.5); фон или Esc закрывают, как «Закрыть».
pub fn show(ui: &mut egui::Ui, state: &mut Profile) -> Vec<ProfileAction> {
    let mut actions = Vec::new();
    let response = egui::Modal::new(egui::Id::unique("profile-dialog")).show(ui.ctx(), |ui| {
        ui.set_min_width(460.0);
        ui.label(egui::RichText::new(PROFILE).font(egui::FontId::new(18.0, theme::heavy_family())));
        ui.add_space(8.0);

        // Секция имени: подпись — доступное имя поля (как на «Входе»).
        let name = field(ui, NAME_SECTION, None, "profile-name", &mut state.name, false);
        // Правка поля снимает ошибку секции (Р17) и включает «Сохранить» (Р15).
        if name.changed() {
            state.name_dirty = true;
            state.name_error = None;
        }
        ui.label(egui::RichText::new(NAME_NOTE).size(12.0).color(theme::TEXT_TERTIARY));
        if let Some(error) = state.name_error {
            ui.label(egui::RichText::new(error).small().color(theme::RED_TEXT));
        }
        ui.add_space(6.0);
        // Кнопка секции — на всей ширине секции, как «Войти» на «Входе».
        if ui
            .add_enabled(
                state.name_ready() && !state.busy,
                egui::Button::new(egui::WidgetText::from(SAVE).size(13.0))
                    .fill(theme::SURFACE)
                    .corner_radius(10.0),
            )
            .clicked()
        {
            actions.push(ProfileAction::SaveName);
        }

        ui.add_space(10.0);
        // Секция пароля: два поля с подписями, ошибки — под секцией (У5 5.5).
        ui.label(
            egui::RichText::new(PASSWORD_SECTION)
                .small()
                .color(theme::TEXT_TERTIARY),
        );
        ui.add_space(4.0);
        let old = field(
            ui,
            OLD_PASSWORD,
            None,
            "profile-old-password",
            &mut state.old_password,
            true,
        );
        ui.add_space(6.0);
        let new = field(
            ui,
            NEW_PASSWORD,
            None,
            "profile-new-password",
            &mut state.new_password,
            true,
        );
        if old.changed() || new.changed() {
            state.password_error = None;
        }
        if let Some(error) = state.password_error {
            ui.label(egui::RichText::new(error).small().color(theme::RED_TEXT));
        }
        ui.add_space(6.0);
        if ui
            .add_enabled(
                state.password_ready() && !state.busy,
                egui::Button::new(egui::WidgetText::from(CHANGE_PASSWORD).size(13.0))
                    .fill(theme::SURFACE)
                    .corner_radius(10.0),
            )
            .clicked()
        {
            actions.push(ProfileAction::ChangePassword);
        }

        ui.add_space(8.0);
        // «Закрыть» — справа внизу (У5 5.5); доступна и при запросе в полёте:
        // поздний ответ применяется машиной и без открытого диалога.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::button(ui, CLOSE).clicked() {
                actions.push(ProfileAction::Close);
            }
            #[cfg(windows)]
            if state.devices_available && !state.busy && widgets::button(ui, DEVICES).clicked() {
                actions.push(ProfileAction::Devices);
            }
            #[cfg(windows)]
            if state.recognition_available && !state.busy && widgets::button(ui, RECOGNITION).clicked() {
                actions.push(ProfileAction::Recognition);
            }
        });
        // Версия клиента — в самом низу диалога (§6); мелкая, чтобы диалог и на
        // узком окне (800×600) оставался в пределах вьюпорта.
        ui.separator();
        ui.label(egui::RichText::new(format!("Версия {}", state.version)).small().weak());
    });
    // Фон или Esc — то же, что «Закрыть».
    if response.should_close() {
        actions.push(ProfileAction::Close);
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_displays_the_current_package_version_with_recognition_available() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut profile = Profile::new("Дима".into());
        #[cfg(windows)]
        {
            profile.recognition_available = true;
            profile.devices_available = true;
        }
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut labels = Vec::new();
        for _ in 0..4 {
            let frame = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let _ = show(ui, &mut profile);
                },
            );
            labels.clear();
            for shape in &frame.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                    if screen.contains_rect(rect) && shape.clip_rect.contains_rect(rect) {
                        labels.push(text.galley.text().to_owned());
                    }
                }
            }
            frame.drop_without_applying_deltas();
        }
        assert!(
            labels
                .iter()
                .any(|s| s == concat!("Версия ", env!("CARGO_PKG_VERSION"))),
            "{labels:?}"
        );
        #[cfg(windows)]
        assert!(labels.iter().any(|s| s == RECOGNITION), "{labels:?}");
    }

    /// Секция имени (Р15): «Сохранить» активна, пока поле менялось и имя в скалярах
    /// 1–64. 64 «я» ок, 65 отклоняет; юникод и пробелы внутри допустимы.
    #[test]
    fn profile_save_blocked_outside_1_to_64_scalars() {
        let mut state = Profile::new("Дима".into());
        assert!(!state.name_ready(), "поле не менялось — кнопка неактивна");
        // Поле менялось, но пусто.
        state.name = String::new();
        state.name_dirty = true;
        assert!(!state.name_ready(), "пустое имя не сохраняется");
        // Одни пробелы: после trim имени нет.
        state.name = "   ".into();
        assert!(!state.name_ready(), "имя из одних пробелов — не имя");
        // Границы в скалярах (`chars().count()`), юникод и пробелы внутри допустимы.
        state.name = "я".repeat(64);
        assert!(state.name_ready(), "64 «я» — граница, сохраняется");
        state.name = "я".repeat(65);
        assert!(!state.name_ready(), "65 скаляров — отклоняется");
        state.name = "Дима Петров-Смирновский 😀 — 40".into();
        assert!(state.name_ready(), "юникод, пробелы и значки внутри допустимы");
    }

    /// Секция пароля (Р15): «Сменить пароль» активна при непустых полях и новом
    /// пароле 8–128 скаляров. Review Focus 4: «пароль ёЁ sys deutsch 😀» длиной 10
    /// активен; 7 и 129 символов — нет.
    #[test]
    fn password_button_allows_unicode_and_spaces_but_blocks_length() {
        let mut state = Profile::new("Дима".into());
        assert!(!state.password_ready(), "пустые поля — кнопка неактивна");
        let password = "пароль ёЁ😀";
        // Фикстура: ровно 10 скаляров (значок — один скаляр, пробелы внутри допустимы).
        assert_eq!(password.chars().count(), 10, "фикстура: 10 скаляров");
        state.old_password = "старый-пароль".into();
        state.new_password = password.into();
        assert!(state.password_ready(), "юникод и пробелы внутри, 10 скаляров — активна");
        state.new_password = "пароль1".into();
        assert_eq!(state.new_password.chars().count(), 7, "фикстура: 7 скаляров");
        assert!(!state.password_ready(), "короче 8 — неактивна");
        state.new_password = "п".repeat(129);
        assert!(!state.password_ready(), "длиннее 128 — неактивна");
        state.new_password = "п".repeat(128);
        assert!(state.password_ready(), "128 — верхняя граница, активна");
        // Старый пароль пуст при годном новом — кнопка неактивна.
        state.old_password = String::new();
        assert!(!state.password_ready(), "пустой старый пароль блокирует кнопку");
    }
}
