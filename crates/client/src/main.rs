struct Skeleton;

impl eframe::App for Skeleton {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| ui.label("kiotalk: скелет"));
    }
}

fn main() -> eframe::Result<()> {
    env_logger::init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        kiotalk_core::APP_NAME,
        options,
        Box::new(|_cc| Ok(Box::new(Skeleton))),
    )
}
