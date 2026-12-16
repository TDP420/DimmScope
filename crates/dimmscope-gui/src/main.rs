//! DimmScope desktop GUI.

// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("DimmScope")
            .with_inner_size([820.0, 640.0])
            .with_min_inner_size([560.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "DimmScope",
        options,
        Box::new(|cc| Ok(Box::new(dimmscope_gui::DimmScopeApp::new(cc)))),
    )
}
