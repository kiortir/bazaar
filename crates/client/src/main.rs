mod api;
mod app;
mod recording_indicator;
mod recorder;
mod room_screen;
mod screen_capture;
mod session;
mod start_screen;

fn main() -> eframe::Result<()> {
    env_logger::init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        kiotalk_core::APP_NAME,
        options,
        Box::new(|cc| {
            // Стандартное Ctrl+Q закрывало бы окно в обход вопроса о записи.
            cc.egui_ctx.options_mut(|options| options.quit_shortcuts.clear());
            Ok(Box::new(app::App::new()))
        }),
    )
}
