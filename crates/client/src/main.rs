mod api;
mod app;
mod recording_indicator;
mod recorder;
mod room_screen;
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
        Box::new(|_cc| Ok(Box::new(app::App::new()))),
    )
}
