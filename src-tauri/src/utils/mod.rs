//! Platform glue that stays in the app: the macOS AppKit bridges and the
//! tracing setup. The portable helpers live in `satchel_core::utils`.
pub use satchel_core::utils::*;

pub mod build_info;

#[cfg(target_os = "macos")]
pub mod mac_app_menu;
#[cfg(target_os = "macos")]
pub mod mac_dock_menu;
#[cfg(target_os = "macos")]
pub mod mac_notify;
#[cfg(target_os = "macos")]
pub mod mac_pasteboard;
#[cfg(target_os = "macos")]
pub mod mac_quick_look;
#[cfg(target_os = "macos")]
pub mod mac_terminate;
pub mod redact;
#[cfg(target_os = "macos")]
pub mod restore_permission;
pub mod telemetry;

/// `<AppData>/satchel` — the profile directory holding the database and the
/// fallback master key. Core takes the path; only this crate can ask Tauri for
/// it.
pub fn profile_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    use tauri::Manager;
    app.path()
        .resolve("satchel", tauri::path::BaseDirectory::AppData)
        .map_err(|err| err.to_string())
}
pub mod navigation;

/// Device name advertised to peers (mDNS, push links): control characters
/// stripped, 50 characters at most. whoami can fail, so fall back to the
/// hostname and then a fixed label rather than failing the feature.
#[cfg(desktop)]
pub fn device_name() -> String {
    let raw = whoami::devicename()
        .or_else(|_| whoami::hostname())
        .unwrap_or_default();
    let name: String = raw.chars().filter(|c| !c.is_control()).take(50).collect();
    if name.trim().is_empty() {
        "Satchel".to_owned()
    } else {
        name
    }
}
