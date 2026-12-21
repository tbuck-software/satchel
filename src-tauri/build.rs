//! Build script. Beyond the usual `tauri_build`, this declares the app's own
//! commands so Tauri writes an app ACL manifest.
//!
//! Without one, Tauri checks the ACL for plugin commands only — see
//! `tauri::webview`: `if (plugin_command.is_some() || has_app_acl_manifest)`.
//! Every `#[tauri::command]` was therefore reachable from every window,
//! including the one that renders a stranger's `.eml`. The capability files
//! claimed otherwise.
//!
//! The list has to match `generate_handler!` in `src/lib.rs`; a command missing
//! here has no permission to grant and cannot be called from anywhere.
//! `tests/app_acl.rs` compares the two.

use std::fs;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
use std::process::Command;

/// Every command registered with `generate_handler!`.
const COMMANDS: &[&str] = &[
    "check_app_update",
    "get_app_update_preferences",
    "set_app_update_channel",
    "download_app_update",
    "app_update_progress",
    "install_app_update",
    "acknowledge_app_update_flush",
    "account_transfer",
    "list_accounts",
    "get_account_visibility",
    "list_account_quotas",
    "list_local_only_workflow_accounts",
    "set_account_visibility",
    "get_account_sent_copy_mode",
    "set_account_sent_copy_mode",
    "add_account",
    "deactivate_account",
    "delete_account",
    "test_imap_account_connection",
    "update_account_password",
    "get_account_connection_security",
    "update_account_connection_security",
    "clear_account_oauth_error",
    "dismiss_permission_hint",
    "set_account_color",
    "set_account_avatar",
    "set_account_names",
    "list_mailboxes",
    "create_folder",
    "rename_folder",
    "delete_folder",
    "list_messages_preview",
    "transition_threads",
    "take_pending_open_with",
    "acknowledge_draft_flush", // Each reply carries its quit round ID.
    "stage_recovery_attachment",
    "read_recovery_attachment",
    "release_recovery_attachments",
    "missing_recovery_attachments",
    "sweep_recovery_attachments",
    "abort_oauth_flow",
    "pending_permission_step",
    "finish_permission_step",
    "list_open_oauth_flows",
    "list_message_bodies",
    "load_thread_messages",
    "get_message_source",
    "thread_eml_attachments",
    "message_eml_attachments",
    "search_message_hits",
    "server_search",
    "cancel_server_search",
    "fetch_server_search_hit",
    "send_message",
    "list_contacts",
    "search_contacts",
    "sync_contact_avatars",
    "sync_local_contact_avatars",
    "upsert_contact",
    "set_contact_avatar",
    "delete_contact",
    "list_contact_cards",
    "get_contact_card",
    "list_contact_destinations",
    "save_contact_card",
    "delete_contact_card",
    "resolve_contact_card_conflict",
    "retry_contact_card",
    "import_contacts_vcard",
    "list_contact_groups",
    "create_contact_group",
    "rename_contact_group",
    "delete_contact_group",
    "export_contacts",
    "record_frontend_diagnostic",
    "open_external_url",
    "show_in_folder",
    "write_rich_clipboard",
    "list_cached_threads",
    "list_threads",
    "list_smart_inbox_summary",
    "get_thread",
    "get_threads",
    "message_link_target",
    "resolve_message_link",
    "update_thread_organization",
    "trash_threads",
    "undo_trash",
    "set_threads_read",
    "undo_threads_read",
    "run_imap_sync",
    "test_imap_connection",
    "discover_account",
    "detect_mail_provider",
    "autoconfigure_groupware",
    "start_oauth_flow",
    "poll_oauth_flow",
    "complete_oauth_flow",
    "oauth_status",
    "list_pgp_keys",
    "pgp_engine_status",
    "import_pgp_keys",
    "validate_pgp_bundle_passphrase",
    "generate_pgp_key",
    "unlock_pgp_keys",
    "delete_pgp_key",
    "export_pgp_public_key",
    "list_default_pgp_keys",
    "list_pgp_sender_identities",
    "resolve_pgp_identities",
    "set_default_pgp_key",
    "list_smime_certificates",
    "add_smime_certificate",
    "import_smime_pkcs12",
    "generate_smime_keypair",
    "unlock_smime_certificates",
    "delete_smime_certificate",
    "list_rules",
    "upsert_rule",
    "delete_rule",
    "run_rules_for_thread",
    "run_rules_for_threads",
    "resume_rule_forwarding",
    "get_source_capabilities",
    "list_sources",
    "create_source",
    "delete_source",
    "poll_source",
    "import_opml",
    "export_opml",
    "update_source",
    "preview_feed",
    "list_plugins",
    "open_plugins_folder",
    "set_plugin_permission",
    "set_plugin_enabled",
    "execute_plugin_command",
    "list_plugin_audit_log",
    "list_plugin_metrics",
    "save_draft",
    "list_drafts",
    "load_draft",
    "delete_draft",
    "list_signatures",
    "upsert_signature",
    "delete_signature",
    "list_signature_assignments",
    "upsert_signature_assignment",
    "resolve_signature",
    "discover_signature_suggestions",
    "list_signature_suggestions",
    "set_signature_suggestion_status",
    "list_aliases",
    "upsert_alias",
    "delete_alias",
    "list_templates",
    "upsert_template",
    "delete_template",
    "render_template",
    "list_follow_ups",
    "upsert_follow_up",
    "cancel_follow_up",
    "set_thread_category",
    "set_thread_priority",
    "set_sender_preference",
    "get_sender_preference",
    "respond_to_invite",
    "list_invites",
    "list_calendar_events",
    "list_calendar_sources",
    "confirm_calendar_reminder_shown",
    "notification_permission_status",
    "open_notification_settings",
    "open_exact_alarm_settings",
    "calendar_reminder_limit",
    "create_calendar_event",
    "delete_calendar_event",
    "take_calendar_split_notices",
    "list_calendar_series_splits",
    "stop_calendar_series_split",
    "dismiss_calendar_series_split",
    "respond_to_calendar_event",
    "sync_google_calendar",
    "sync_outlook_calendar",
    "query_free_busy",
    "find_free_slots",
    "import_ics",
    "import_ics_path",
    "configure_groupware",
    "sync_groupware",
    "list_task_lists",
    "list_tasks",
    "create_task",
    "update_task",
    "set_task_completed",
    "delete_task",
    "restore_task",
    "undo_task_advance",
    "create_task_list",
    "rename_task_list",
    "delete_task_list",
    "sync_tasks",
    "list_outbox",
    "retry_outbox_action",
    "retry_failed_sync_actions",
    "cancel_outbox_action",
    "undo_outbox_send",
    "list_failed_sync_actions",
    "discard_failed_sync_action",
    "set_quit_on_close",
    "set_autostart",
    "set_start_minimized",
    "choose_save_path",
    "choose_directory",
    "choose_open_file",
    "tray_preferences",
    "tray_snapshot",
    "open_tray_thread",
    "open_tray_destination",
    "act_on_tray_thread",
    "set_threads_muted",
    "mark_threads_spam",
    "mark_threads_not_spam",
    "undo_not_spam",
    "get_spam_filter_status",
    "set_spam_filter_mode",
    "set_threads_starred",
    "list_blocked_senders",
    "block_sender",
    "unblock_sender",
    "list_cleanup_senders",
    "list_sender_sweep_targets",
    "archive_sender_sweep_batch",
    "trash_sender_sweep_batch",
    "sender_sweep_summary",
    "thread_sweep_sender",
    "list_sweep_rules",
    "upsert_sweep_rule",
    "delete_sweep_rule",
    "list_certificate_exceptions",
    "trust_expired_certificate",
    "revoke_certificate_exception",
    "trust_local_certificate",
    "undo_certificate_pin",
    "discard_certificate_setup",
    "list_certificate_pins",
    "remove_certificate_pin",
    "list_smart_folders",
    "upsert_smart_folder",
    "delete_smart_folder",
    "list_labs_flags",
    "set_labs_flag",
    "get_chat_meta",
    "send_chat_message",
    "discard_chat_reply_drafts",
    "list_topics",
    "upsert_topic",
    "delete_topic",
    "add_topic_items",
    "remove_topic_item",
    "undo_topic_memberships",
    "list_topic_memberships",
    "get_topic_timeline",
    "upsert_topic_note",
    "delete_topic_note",
    "add_topic_file",
    "list_topic_files",
    "download_topic_file",
    "delete_topic_file",
    "export_mailbox",
    "export_message",
    "import_mbox",
    "export_platform_data",
    "import_platform_data",
    "cancel_import",
    "create_backup",
    "list_backups",
    "restore_backup",
    "cancel_pending_restore",
    "prune_backups",
    "credentials_status",
    "unlock_credential_key",
    "reset_stored_credentials",
    "list_provider_labels",
    "refresh_provider_labels",
    "create_provider_label",
    "get_vacation",
    "set_vacation",
    "get_server_rules_overview",
    "detect_server_rules",
    "set_server_rules_endpoint",
    "enable_server_rules",
    "disable_server_rules",
    "enable_api_server_rules",
    "disable_api_server_rules",
    "sync_api_server_rules",
    "resolve_api_server_rule",
    "confirm_server_forward",
    "acknowledge_gmail_matching",
    "list_webhooks",
    "upsert_webhook",
    "delete_webhook",
    "list_webhook_deliveries",
    "test_webhook",
    "unsubscribe",
    "list_attachments_for_messages",
    "download_attachment",
    "download_attachment_within",
    "open_attachment_default",
    "toggle_attachment_quick_look",
    "list_attachment_archive",
    "read_attachment_archive_entry",
    "inline_image_cache_status",
    "start_inline_image_backfill",
    "stop_inline_image_backfill",
    "move_threads_to_folder",
    "set_notification_preferences",
    "get_notification_preferences",
    "get_notification_overrides",
    "set_notification_override",
    "list_vip_senders",
    "set_vip_sender",
    "open_compose_window",
    "claim_draft_editor",
    "release_draft_editor",
    "focus_draft_editor",
    "set_ui_strings",
    "current_connection_state",
    "diagnostics_overview",
    "diagnostics_report",
    "app_build_info",
    "open_logs_folder",
    "pending_crash_reports",
    "open_message_file",
    "read_message_file_attachment",
    "open_message_file_in_window",
    "runtime_capabilities",
    "set_background_sync",
    "background_sync_status",
    "push_devices",
    "relay_push",
    "open_background_sync_settings",
    "load_message_body",
    "take_pending_notification_thread",
    "notification_reply_target",
    "consume_pending_mobile_notification",
    "dismiss_mobile_notifications",
    "mobile_notifications_frontend_ready",
    "mobile_notification_response_handled",
    "take_pending_share",
    "ack_pending_share",
];

/// Permission set covering all of [`COMMANDS`].
///
/// The main window, the composer popouts and the mobile shell all run the full
/// client bundle, so narrowing them would be fiction. Generated rather than
/// kept by hand: a set that drifts from the command list is how a command
/// becomes silently unreachable.
fn write_full_command_set() {
    let permissions = COMMANDS
        .iter()
        .map(|command| format!("  \"allow-{}\"", command.replace('_', "-")))
        .collect::<Vec<_>>()
        .join(",\n");
    let contents = format!(
        "# Automatically generated by build.rs - DO NOT EDIT!\n\
         [[set]]\n\
         identifier = \"allow-app-commands\"\n\
         description = \"Every Satchel command. For windows that run the full client.\"\n\
         permissions = [\n{permissions}\n]\n"
    );
    let path = Path::new("permissions/allow-app-commands.toml");
    fs::create_dir_all("permissions").expect("create permissions directory");
    if fs::read_to_string(path).ok().as_deref() != Some(contents.as_str()) {
        fs::write(path, contents).expect("write the full command set");
    }
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// Embeds the commit as `SATCHEL_GIT_SHA` for crash entries, the log and the
/// Diagnostics pane. A build without git (source archive) may set the variable.
fn emit_git_revision() {
    println!("cargo:rerun-if-env-changed=SATCHEL_GIT_SHA");
    let commit = std::env::var("SATCHEL_GIT_SHA")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| git(&["rev-parse", "--short=12", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=SATCHEL_GIT_SHA={commit}");

    // Only paths that exist: Cargo treats a missing one as always stale.
    let mut watched = vec!["HEAD".to_string(), "packed-refs".to_string()];
    if let Some(head_ref) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watched.push(head_ref);
    }
    for entry in watched {
        if let Some(path) = git(&["rev-parse", "--git-path", &entry]) {
            if Path::new(&path).exists() {
                println!("cargo:rerun-if-changed={path}");
            }
        }
    }
}

/// Builds the iOS notification plugin's Swift package and links it into the
/// app library.
///
/// The plugin imports the `Tauri` Swift module, which exists only in the Rust
/// build: tauri's own build script links it into the app library. The Xcode
/// target `tauri ios init` generates has no such module, so a Swift file there
/// fails with "no such module 'Tauri'". Plugin crates link their Swift code
/// this way through `tauri_plugin::Builder::ios_path`, which an app crate
/// cannot use without generating plugin permissions for itself.
///
/// Nothing in Rust references the package's entry points (they are resolved at
/// runtime), so the hook table that `scripts/apply-ios-integration.mjs` writes
/// into `main.mm` is what makes the final link load them from the archive.
#[cfg(target_os = "macos")]
fn link_ios_integration() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("ios") {
        return;
    }
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets the manifest dir"));
    let package = manifest_dir.join("ios");
    println!(
        "cargo:rerun-if-changed={}",
        package.join("Package.swift").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        package.join("Sources").display()
    );
    // `tauri` declares `links = "Tauri"` and publishes its Swift package to the
    // build scripts of crates that depend on it directly.
    println!("cargo:rerun-if-env-changed=DEP_TAURI_IOS_LIBRARY_PATH");
    let tauri_api = std::env::var_os("DEP_TAURI_IOS_LIBRARY_PATH")
        .expect("tauri publishes its iOS Swift package as DEP_TAURI_IOS_LIBRARY_PATH");
    // Package.swift resolves `Tauri` here, where a plugin finds its own copy.
    let copy = manifest_dir.join(".tauri").join("tauri-api");
    let _ = fs::remove_dir_all(&copy);
    copy_swift_package(Path::new(&tauri_api), &copy, true).expect("copy tauri's Swift package");
    tauri_utils::build::link_apple_library("SatchelIOS", &package);
}

/// Copies a Swift package without what tauri-plugin leaves behind as well: build
/// output, the dependency lock and the test target.
#[cfg(target_os = "macos")]
fn copy_swift_package(source: &Path, target: &Path, top_level: bool) -> std::io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if top_level
            && [".build", "Package.resolved", "Tests"]
                .iter()
                .any(|skip| name == *skip)
        {
            continue;
        }
        let destination = target.join(&name);
        if entry.file_type()?.is_dir() {
            copy_swift_package(&entry.path(), &destination, false)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

fn main() {
    println!("cargo:rerun-if-env-changed=SATCHEL_RELEASE_CHANNEL");
    if let Ok(channel) = std::env::var("SATCHEL_RELEASE_CHANNEL") {
        assert!(
            matches!(channel.as_str(), "stable" | "nightly"),
            "invalid release channel"
        );
        println!("cargo:rustc-env=SATCHEL_RELEASE_CHANNEL={channel}");
    }
    emit_git_revision();
    write_full_command_set();
    #[cfg(target_os = "macos")]
    link_ios_integration();
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("tauri build");
}
