//! `satchel --pre-install-backup`: the installers ask the installed app for the
//! backup, since only it may read the key unasked. It takes no path and no key
//! leaves the keychain, so running it gives a caller nothing new.

use std::path::{Path, PathBuf};

use satchel_core::backup::pre_install::create_pre_install_backup;
use satchel_core::utils::crypto::{self, OsKeyEntries};

pub const ARGUMENT: &str = "--pre-install-backup";

/// Prints one JSON line for the installer and returns the exit code.
pub fn run(identifier: &str) -> i32 {
    let result = profile(identifier).and_then(|profile| {
        tauri::async_runtime::block_on(create_pre_install_backup(
            &profile,
            chrono::Utc::now(),
            || crypto::load_or_create_master_key(&profile),
            &OsKeyEntries,
        ))
    });
    let (line, code) = report(result);
    println!("{line}");
    code
}

fn profile(identifier: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(Path::new(&home)
        .join("Library/Application Support")
        .join(identifier)
        .join("satchel"))
}

fn report(result: Result<Option<PathBuf>, String>) -> (serde_json::Value, i32) {
    match result {
        Ok(Some(path)) => (serde_json::json!({"status": "ok", "path": path}), 0),
        Ok(None) => (serde_json::json!({"status": "empty"}), 0),
        Err(error) => (serde_json::json!({"status": "error", "error": error}), 1),
    }
}
