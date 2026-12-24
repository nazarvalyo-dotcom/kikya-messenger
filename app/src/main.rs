// Release and debug builds on Windows are GUI apps: never show a console window when launched.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> Result<(), slint::PlatformError> {
    kikya_app::run()
}
