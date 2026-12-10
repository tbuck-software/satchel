//! A staged restore is applied before the database opens, so its keychain
//! question is asked in a native dialog. A start into the tray asks nothing and
//! relaunches into the dialog once the window is wanted.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use satchel_core::backup::{blocks_open, consent_for_restore, recovery_in_progress, StagedRestore};
use satchel_core::utils::crypto::{self, OsKeyEntries};
use tauri::AppHandle;

use crate::commands::{tray, ui_strings};

/// Left for the relaunch: show the window and ask.
const ASK_MARKER: &str = "satchel.restore-ask";

/// The profile of a question waiting for the window.
static DEFERRED: Mutex<Option<PathBuf>> = Mutex::new(None);

fn deferred() -> std::sync::MutexGuard<'static, Option<PathBuf>> {
    DEFERRED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Call before the pool opens, and open it with the decision. The flag is
/// `true` when this launch was made to ask, so the window must not be hidden.
pub fn before_database(profile: &Path) -> (bool, StagedRestore) {
    let wanted = std::fs::remove_file(profile.join(ASK_MARKER)).is_ok();
    let live = || crypto::load_or_create_master_key(profile);
    // The first call that finds nothing to ask ends here.
    let mut tray_start = false;
    let restore = consent_for_restore(
        profile,
        &OsKeyEntries,
        &live,
        &mut || {
            let hidden = tauri::async_runtime::block_on(prepare(profile));
            // An interrupted swap keeps the database shut until it is finished.
            tray_start = !wanted && hidden && !blocks_open(profile);
            !tray_start && ask()
        },
        &crypto::consent_to_keychain_prompts,
    );
    if restore == StagedRestore::Defer && tray_start {
        *deferred() = Some(profile.to_path_buf());
    }
    (wanted, restore)
}

/// Loads the strings of the last applied language and tells whether this start
/// stays in the tray. Reads the database only when no recovery is under way.
async fn prepare(profile: &Path) -> bool {
    let database = profile.join("satchel.db");
    if recovery_in_progress(profile) || !database.is_file() {
        return false;
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(database)
        .read_only(true);
    let Ok(pool) = sqlx::SqlitePool::connect_with(options).await else {
        return false;
    };
    ui_strings::restore(&pool).await;
    let hidden =
        tray::launched_by_autostart(std::env::args()) && tray::start_minimized_enabled(&pool).await;
    pool.close().await;
    hidden
}

/// Explains why macOS is about to ask. `false` for Cancel.
fn ask() -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSApplication};
    use objc2_foundation::NSString;

    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let strings = ui_strings::current();
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&strings.keychain_restore_title));
    alert.setInformativeText(&NSString::from_str(&strings.keychain_restore_message));
    for button in [
        &strings.keychain_restore_continue,
        &strings.draft_quit_cancel,
    ] {
        alert.addButtonWithTitle(&NSString::from_str(button));
    }
    alert.runModal() == NSAlertFirstButtonReturn
}

/// The window is about to be shown: relaunch if a question waited for it.
pub fn window_opened(app: &AppHandle) {
    let Some(profile) = deferred().take() else {
        return;
    };
    if let Err(error) = std::fs::write(profile.join(ASK_MARKER), []) {
        tracing::warn!(%error, "restore question left for the next start");
        return;
    }
    // Or the new process would hand over to this one and quit.
    tauri_plugin_single_instance::destroy(app);
    app.restart();
}
