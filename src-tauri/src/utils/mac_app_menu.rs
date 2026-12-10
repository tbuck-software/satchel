//! The macOS menu bar: Tauri's default with a Quit that Satchel hears about.

use tauri::menu::{Menu, MenuEvent, MenuItem, MenuItemKind};
use tauri::AppHandle;

const QUIT_ID: &str = "app-quit";

pub fn build(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::default(app)?;
    if let Some(MenuItemKind::Submenu(application)) = menu.items()?.first() {
        // The default ends this submenu with the predefined Quit.
        let count = application.items()?.len();
        if count > 0 {
            application.remove_at(count - 1)?;
        }
        let title = crate::commands::ui_strings::current().tray_quit;
        application.append(&MenuItem::with_id(
            app,
            QUIT_ID,
            title,
            true,
            Some("CmdOrCtrl+Q"),
        )?)?;
        crate::utils::mac_terminate::quit_under_panels(app, &menu, true);
    }
    Ok(menu)
}

/// Drafts are saved and IDLE logs out before the app leaves.
pub fn on_event(app: &AppHandle, event: MenuEvent) {
    if event.id.as_ref() == QUIT_ID {
        crate::utils::mac_terminate::quit_interactively(app);
    }
}
