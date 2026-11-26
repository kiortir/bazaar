mod api;
mod app;
mod capture;
// Временно, до задачи 10: экран «Добавить сервер» ещё не подключён.
#[allow(dead_code)]
mod connect_screen;
mod cursor_sender;
// Временно, до задачи 10: лобби ещё не подключено.
#[allow(dead_code)]
mod devices;
mod dfn;
// Временно, до задачи 10: экран «Добавить сервер» ещё не подключён.
#[allow(dead_code)]
mod link_check;
// Временно, до задачи 10: лобби ещё не подключено.
#[allow(dead_code)]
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
// Временно, до задачи 10: экран «Ваши серверы» ещё не подключён.
#[allow(dead_code)]
mod servers_screen;
// Временно, до задачи 10: лобби ещё не подключено.
#[allow(dead_code)]
mod shell;
mod start_screen;
// Временно, до задачи 10: тема и виджеты ещё не подключены к экранам.
#[allow(dead_code)]
mod theme;
#[allow(dead_code)]
mod toasts;
#[allow(dead_code)]
mod widgets;

fn main() -> eframe::Result<()> {
    env_logger::init();
    let options = eframe::NativeOptions {
        // Окно просторнее, чем до показа экрана: основная площадь должна быть близка к кадру 1080p,
        // иначе текст на чужом экране мелкий.
        viewport: egui::ViewportBuilder::default().with_inner_size([1280.0, 800.0]),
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
