// Консольное окно — только в debug-сборках: при cargo run логи env_logger видны в терминале.
// Запуск готового приложения (release) открывает окно без терминала.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Тонкий запуск (conventions.md §8): logger, окно, `App` из фасада `lib.rs`.

fn main() -> eframe::Result<()> {
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--mcp")) {
        // У адаптера отдельный режим без окна, журналирования и запуска звонка.
        if let Some(dir) = dirs::data_local_dir() {
            let id = std::env::args_os()
                .nth(2)
                .and_then(|s| s.into_string().ok())
                .unwrap_or_default();
            let _ = kiotalk_client::meetings::agents::mcp::run(
                &dir.join(kiotalk_core::APP_NAME),
                &id,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            );
        }
        return Ok(());
    }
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
            Ok(Box::new(kiotalk_client::app::App::new(cc.egui_ctx.clone())))
        }),
    )
}
