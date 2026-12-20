#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Application entrypoint
fn main() -> iced::Result {
    iridium::init_logging();
    iridium::run()
}
