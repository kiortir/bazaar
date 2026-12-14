//! Экраны приложения: «Вход» (`login`), «Ваши серверы» (`servers`), лобби комнаты
//! (`lobby`), комната (`room`) и общий каркас окна (`shell`).

// Экраны на фасаде: визуальная приёмка в `tests/` собирает их состояния.
#[cfg(windows)]
pub(crate) mod devices;
pub mod leave_ask;
pub mod lobby;
pub mod login;
#[cfg(windows)]
pub mod meetings;
pub mod profile;
#[cfg(windows)]
pub(crate) mod queue;
#[cfg(windows)]
pub(crate) mod recognition;
pub mod room;
pub mod servers;
pub mod shell;

use crate::ui::theme;

/// Строка выключенного микрофона: одна на все места — строка устройств лобби,
/// строка пользователя сайдбара и подпись индикатора уровня в комнате.
pub(crate) const MICROPHONE_OFF: &str = "Микрофон выключен";

/// Поля окон входа («Вход», «Ваши серверы») по прототипу: 40 сверху, 72 по бокам.
pub(crate) const SIDE: i8 = 72;
pub(crate) const TOP: i8 = 40;

/// Строка о шифровании внизу обоих окон входа (У5, 5.1).
const ENCRYPTION: &str = "Соединение защищено шифрованием";

/// Строка о шифровании внизу окна: рисуется первой, чтобы весь экран стоял над ней.
pub(crate) fn encryption_line(ui: &mut egui::Ui) {
    egui::Panel::bottom("encryption-line")
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            left: SIDE,
            right: SIDE,
            top: 12,
            bottom: 20,
        }))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(ENCRYPTION).small().color(theme::TEXT_TERTIARY));
        });
}
