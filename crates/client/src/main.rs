// В тестах разворачивать ошибки — норма (conventions.md, раздел 11).
#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "тесты намеренно разворачивают ошибки и паникуют на ожидаемом"
    )
)]

mod api;
mod app;
mod capture;
mod connect_screen;
mod cursor_sender;
mod dialogs;
mod devices;
mod dfn;
mod link_check;
mod lobby_screen;
mod mic_tract;
mod audio_stats;
mod recording_indicator;
mod recorder;
mod room_screen;
mod screen_capture;
mod screen_cursor;
mod screen_view;
mod session;
mod servers_screen;
mod shell;
mod theme;
mod toasts;
mod widgets;

fn main() -> eframe::Result<()> {
    env_logger::init();
    let options = eframe::NativeOptions {
        // Вход всегда открывается на «Ваших серверах»: окно 760×600 и уменьшать его нельзя;
        // окно сервера 1280×800 (минимум 960×600) ставится командой при открытии лобби.
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([760.0, 600.0])
            .with_min_inner_size([760.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        kiotalk_core::APP_NAME,
        options,
        Box::new(|cc| {
            // Стандартное Ctrl+Q закрывало бы окно в обход вопроса о записи.
            cc.egui_ctx.options_mut(|options| options.quit_shortcuts.clear());
            Ok(Box::new(app::App::new(cc.egui_ctx.clone())))
        }),
    )
}
