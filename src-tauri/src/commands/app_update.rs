//! Signed desktop updates. The frontend never chooses a feed, file, or install path.

use super::error::CommandResult;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/app_update/")
)]
pub enum UpdateChannel {
    Stable,
    Nightly,
}

impl UpdateChannel {
    #[cfg(desktop)]
    fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/app_update/")
)]
pub struct AppUpdatePreferences {
    pub channel: UpdateChannel,
    pub supported: bool,
}

const CHANNEL_SETTING: &str = "updates.channel";

async fn saved_channel(pool: &sqlx::SqlitePool) -> Result<UpdateChannel, sqlx::Error> {
    let saved = satchel_core::db::app_settings::get(pool, CHANNEL_SETTING).await?;
    Ok(
        match saved.as_deref().or(option_env!("SATCHEL_RELEASE_CHANNEL")) {
            Some("nightly") => UpdateChannel::Nightly,
            _ => UpdateChannel::Stable,
        },
    )
}

#[cfg(desktop)]
async fn save_channel(pool: &sqlx::SqlitePool, channel: UpdateChannel) -> Result<(), sqlx::Error> {
    satchel_core::db::app_settings::set(
        pool,
        CHANNEL_SETTING,
        channel.as_str(),
        &chrono::Utc::now().to_rfc3339(),
    )
    .await
}

fn updates_supported(app: &tauri::AppHandle) -> bool {
    cfg!(desktop)
        && !cfg!(debug_assertions)
        && option_env!("SATCHEL_RELEASE_CHANNEL").is_some()
        && app.config().identifier == "de.tbuck.satchel"
}

#[tauri::command]
pub async fn get_app_update_preferences(
    app: tauri::AppHandle,
    pool: tauri::State<'_, sqlx::SqlitePool>,
) -> CommandResult<AppUpdatePreferences> {
    Ok(AppUpdatePreferences {
        channel: saved_channel(pool.inner())
            .await
            .map_err(|_| "backend.errors.updateCheckFailed")?,
        supported: updates_supported(&app),
    })
}

#[tauri::command]
pub async fn set_app_update_channel(
    app: tauri::AppHandle,
    pool: tauri::State<'_, sqlx::SqlitePool>,
    channel: UpdateChannel,
) -> CommandResult<()> {
    if !updates_supported(&app) {
        return Err("backend.errors.updateUnavailable".into());
    }
    #[cfg(desktop)]
    {
        use std::sync::atomic::Ordering::Relaxed;
        let state = app.state::<UpdateState>();
        let mut pending = state.pending.lock().await;
        if state.installing.load(Relaxed) {
            return Err("backend.errors.updateUnavailable".into());
        }
        save_channel(pool.inner(), channel)
            .await
            .map_err(|_| "backend.errors.updateCheckFailed")?;
        // Never install a downloaded package from the channel the user just left.
        *pending = None;
        state.ready.store(false, Relaxed);
        state.progress.store(0, Relaxed);
    }
    #[cfg(mobile)]
    let _ = (pool, channel);
    Ok(())
}

#[cfg(any(target_os = "macos", all(test, unix)))]
mod macos;

#[cfg(desktop)]
use std::sync::{
    atomic::{AtomicBool, AtomicU8},
    Mutex,
};
#[cfg(desktop)]
use tauri::{Emitter, Manager};

#[derive(serde::Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/app_update/")
)]
pub struct AppUpdateCheck {
    pub channel: Option<String>,
    pub version: Option<String>,
}

#[cfg(desktop)]
#[derive(Default)]
pub struct UpdateState {
    pending: tokio::sync::Mutex<Option<PendingUpdate>>,
    progress: AtomicU8,
    ready: AtomicBool,
    installing: AtomicBool,
    exit_prepared: AtomicBool,
    gate: ReplaceGate,
    flush: Mutex<Option<FlushRound>>,
    notify: tokio::sync::Notify,
}

#[cfg(desktop)]
impl UpdateState {
    /// Lets the one exit request an install issues pass without another draft round.
    fn authorize_exit(&self) {
        self.exit_prepared
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn take_exit_authorization(&self) -> bool {
        self.exit_prepared
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// A system shutdown has started: no replacement begins from here on.
    #[cfg(target_os = "macos")]
    pub(crate) fn bar_replacement(&self) {
        self.gate.bar();
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn replacing(&self) -> bool {
        self.gate.replacing()
    }
}

/// Replacing the bundle and starting a system shutdown exclude each other.
#[cfg(desktop)]
#[derive(Default)]
struct ReplaceGate(AtomicU8);

#[cfg(desktop)]
const REPLACING: u8 = 1;
#[cfg(any(target_os = "macos", all(test, desktop)))]
const BARRED: u8 = 2;

#[cfg(desktop)]
impl ReplaceGate {
    /// `None` once barred.
    fn enter(&self) -> Option<Replacing<'_>> {
        use std::sync::atomic::Ordering::SeqCst;
        self.0
            .compare_exchange(0, REPLACING, SeqCst, SeqCst)
            .ok()
            .map(|_| Replacing(self))
    }

    #[cfg(any(target_os = "macos", test))]
    fn bar(&self) {
        self.0.fetch_or(BARRED, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(any(target_os = "macos", test))]
    fn replacing(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst) & REPLACING != 0
    }
}

#[cfg(desktop)]
struct Replacing<'a>(&'a ReplaceGate);

#[cfg(desktop)]
impl Drop for Replacing<'_> {
    fn drop(&mut self) {
        self.0
             .0
            .fetch_and(!REPLACING, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(desktop)]
struct PendingUpdate {
    update: tauri_plugin_updater::Update,
    bytes: Option<Vec<u8>>,
    installed: bool,
    #[cfg(target_os = "macos")]
    installed_bundle: Option<std::path::PathBuf>,
}

#[cfg(desktop)]
struct FlushRound {
    id: String,
    windows: std::collections::BTreeSet<String>,
    failed: bool,
}

#[cfg(desktop)]
impl FlushRound {
    fn acknowledge(&mut self, window: &str, request_id: &str, saved: bool) -> bool {
        if self.id != request_id || !self.windows.remove(window) {
            return false;
        }
        self.failed |= !saved;
        true
    }
}

#[cfg(desktop)]
fn feed_url(channel: &str) -> &'static str {
    if channel == "nightly" {
        // The former Daily app keeps its old latest.json feed. Sharing that
        // feed would change its bundle identity and strand its separate profile.
        "https://github.com/tbuck-software/satchel/releases/download/nightly/satchel.json"
    } else {
        "https://github.com/tbuck-software/satchel/releases/latest/download/latest.json"
    }
}

#[cfg(desktop)]
fn permitted_release(
    channel: &str,
    version: &str,
    manifest: &serde_json::Value,
    url: &reqwest::Url,
) -> bool {
    let tag = format!("v{version}");
    // These are the stable/nightly forms ordered by compareReleaseVersions in
    // scripts/release-model.mjs. Their ordering is ordinary SemVer ordering.
    let valid_version = semver::Version::parse(version).is_ok_and(|version| {
        version.build.is_empty()
            && match channel {
                "stable" => version.pre.is_empty(),
                "nightly" => version
                    .pre
                    .as_str()
                    .strip_prefix("nightly.")
                    .is_some_and(|run| run.parse::<u64>().is_ok()),
                _ => false,
            }
    });
    valid_version
        && manifest
            .get("app_identifier")
            .and_then(serde_json::Value::as_str)
            == Some("de.tbuck.satchel")
        && manifest.get("channel").and_then(serde_json::Value::as_str) == Some(channel)
        && manifest
            .get("release_tag")
            .and_then(serde_json::Value::as_str)
            == Some(tag.as_str())
        && url.scheme() == "https"
        && url.host_str() == Some("github.com")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url
            .path()
            .starts_with(&format!("/tbuck-software/satchel/releases/download/{tag}/"))
}

// Keep feed selection independent of transport so failures and version ordering
// can be tested without network access or a running desktop app.
#[cfg(desktop)]
async fn check_release_feeds<T, F, Fut>(
    channel: UpdateChannel,
    check_feed: F,
    version: impl Fn(&T) -> semver::Version,
) -> Result<Option<T>, &'static str>
where
    F: Fn(UpdateChannel) -> Fut,
    Fut: std::future::Future<Output = Result<Option<T>, &'static str>>,
{
    if channel == UpdateChannel::Stable {
        return check_feed(UpdateChannel::Stable).await;
    }
    // Updater endpoint lists are failover lists, not a search for the newest
    // release. Check independently so a stale nightly cannot hide a stable.
    let (stable, nightly) = tokio::join!(
        check_feed(UpdateChannel::Stable),
        check_feed(UpdateChannel::Nightly)
    );
    match (stable, nightly) {
        (Ok(Some(stable)), Ok(Some(nightly))) => {
            Ok(Some(if version(&nightly) > version(&stable) {
                nightly
            } else {
                stable
            }))
        }
        (Ok(Some(update)), _) | (_, Ok(Some(update))) => Ok(Some(update)),
        (Ok(None), _) | (_, Ok(None)) => Ok(None),
        (Err(error), Err(_)) => Err(error),
    }
}

#[cfg(desktop)]
async fn check_feed(
    app: &tauri::AppHandle,
    channel: UpdateChannel,
) -> Result<Option<tauri_plugin_updater::Update>, &'static str> {
    use tauri_plugin_updater::UpdaterExt;
    let channel = channel.as_str();
    let updater = app
        .updater_builder()
        .endpoints(vec![feed_url(channel).parse().expect("static update URL")])
        .map_err(|_| "backend.errors.updateCheckFailed")?
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|_| "backend.errors.updateCheckFailed")?;
    let update = updater.check().await.map_err(|error| {
        tracing::debug!(%error, "update feed unavailable");
        "backend.errors.updateCheckFailed"
    })?;
    if update.as_ref().is_some_and(|update| {
        !permitted_release(
            channel,
            &update.version,
            &update.raw_json,
            &update.download_url,
        )
    }) {
        return Err("backend.errors.updateCheckFailed");
    }
    Ok(update)
}

#[tauri::command]
pub async fn check_app_update(
    app: tauri::AppHandle,
    pool: tauri::State<'_, sqlx::SqlitePool>,
) -> CommandResult<AppUpdateCheck> {
    #[cfg(desktop)]
    {
        if !updates_supported(&app) {
            return Ok(AppUpdateCheck {
                channel: None,
                version: None,
            });
        }
        let state = app.state::<UpdateState>();
        let mut pending = state.pending.lock().await;
        // Serialize reading the choice with channel changes and offer creation.
        let channel = saved_channel(pool.inner())
            .await
            .map_err(|_| "backend.errors.updateCheckFailed")?;
        // A periodic check must not discard a downloaded update or race installation.
        if let Some(pending) = pending.as_ref() {
            return Ok(AppUpdateCheck {
                channel: Some(channel.as_str().into()),
                version: Some(pending.update.version.clone()),
            });
        }
        let update = check_release_feeds(
            channel,
            |feed| check_feed(&app, feed),
            |update| {
                update
                    .version
                    .parse()
                    .expect("updater parses release versions")
            },
        )
        .await?;
        if update.is_some() {
            // A first nightly install can inherit its channel from the build.
            // Keep that choice when the offered package is a stable build.
            save_channel(pool.inner(), channel)
                .await
                .map_err(|_| "backend.errors.updateCheckFailed")?;
        }
        let version = update.as_ref().map(|update| update.version.clone());
        *pending = update.map(|update| PendingUpdate {
            update,
            bytes: None,
            installed: false,
            #[cfg(target_os = "macos")]
            installed_bundle: None,
        });
        Ok(AppUpdateCheck {
            channel: Some(channel.as_str().into()),
            version,
        })
    }
    #[cfg(mobile)]
    {
        let _ = (app, pool);
        Ok(AppUpdateCheck {
            channel: None,
            version: None,
        })
    }
}

#[tauri::command]
pub fn app_update_progress(app: tauri::AppHandle) -> CommandResult<u8> {
    #[cfg(desktop)]
    {
        Ok(app
            .state::<UpdateState>()
            .progress
            .load(std::sync::atomic::Ordering::Relaxed))
    }
    #[cfg(mobile)]
    {
        let _ = app;
        Ok(0)
    }
}

#[tauri::command]
pub async fn download_app_update(app: tauri::AppHandle) -> CommandResult<()> {
    #[cfg(desktop)]
    {
        use std::sync::atomic::Ordering::Relaxed;
        let state = app.state::<UpdateState>();
        let mut pending = state.pending.lock().await;
        let pending = pending.as_mut().ok_or("backend.errors.updateUnavailable")?;
        if pending.bytes.is_some() || pending.installed {
            return Ok(());
        }
        state.progress.store(0, Relaxed);
        let mut downloaded = 0_u64;
        let bytes = pending
            .update
            .download(
                |chunk, total| {
                    downloaded = downloaded.saturating_add(chunk as u64);
                    if let Some(total) = total.filter(|total| *total > 0) {
                        state.progress.store(
                            ((downloaded.saturating_mul(100) / total).min(99)) as u8,
                            Relaxed,
                        );
                    }
                },
                || {},
            )
            .await
            .map_err(|error| {
                tracing::warn!(%error, "signed update download failed");
                "backend.errors.updateDownloadFailed"
            })?;
        // The plugin verifies the signature before returning any bytes.
        pending.bytes = Some(bytes);
        state.progress.store(100, Relaxed);
        state.ready.store(true, Relaxed);
        Ok(())
    }
    #[cfg(mobile)]
    {
        let _ = app;
        Err("backend.errors.updateUnavailable".into())
    }
}

#[tauri::command]
pub fn acknowledge_app_update_flush(
    window: tauri::WebviewWindow,
    request_id: String,
    saved: bool,
) -> CommandResult<()> {
    #[cfg(desktop)]
    {
        let state = window.state::<UpdateState>();
        let mut flush = state.flush.lock().expect("update flush lock");
        if let Some(round) = flush.as_mut() {
            if round.acknowledge(window.label(), &request_id, saved) {
                state.notify.notify_one();
            }
        }
    }
    #[cfg(mobile)]
    let _ = (window, request_id, saved);
    Ok(())
}

#[cfg(desktop)]
async fn flush_composers(app: &tauri::AppHandle, state: &UpdateState) -> Result<(), String> {
    let windows = app
        .webview_windows()
        .into_keys()
        .filter(|label| label == "main" || label.starts_with("compose-"))
        .collect::<std::collections::BTreeSet<_>>();
    let id = uuid::Uuid::new_v4().to_string();
    *state.flush.lock().expect("update flush lock") = Some(FlushRound {
        id: id.clone(),
        windows,
        failed: false,
    });
    let result = async {
        app.emit("app-update:flush", &id)
            .map_err(|_| "backend.errors.updateDraftsUnsaved")?;
        loop {
            {
                let flush = state.flush.lock().expect("update flush lock");
                let round = flush.as_ref().expect("active flush round");
                if round.failed {
                    return Err("backend.errors.updateDraftsUnsaved");
                }
                if round.windows.is_empty() {
                    return Ok(());
                }
            }
            state.notify.notified().await;
        }
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(15), result).await;
    *state.flush.lock().expect("update flush lock") = None;
    result
        .unwrap_or(Err("backend.errors.updateDraftsUnsaved"))
        .map_err(str::to_string)
}

#[cfg(desktop)]
async fn install_pending_update(app: &tauri::AppHandle, drafts_flushed: bool) -> CommandResult<()> {
    use std::sync::atomic::Ordering::Relaxed;
    let state = app.state::<UpdateState>();
    let mut pending = state.pending.lock().await;
    let pending = pending.as_mut().ok_or("backend.errors.updateUnavailable")?;
    let flush = async {
        if drafts_flushed {
            Ok(())
        } else {
            flush_composers(app, &state).await
        }
    };
    flush_then_replace(&state.gate, flush, || replace_bundle(pending)).await?;
    state.ready.store(false, Relaxed);
    Ok(())
}

/// The gate is entered after every await, so a shutdown that began meanwhile wins.
#[cfg(desktop)]
async fn flush_then_replace(
    gate: &ReplaceGate,
    flush: impl std::future::Future<Output = Result<(), String>>,
    replace: impl FnOnce() -> CommandResult<()>,
) -> CommandResult<()> {
    flush.await?;
    let _replacing = gate.enter().ok_or("backend.errors.updateUnavailable")?;
    replace()
}

#[cfg(desktop)]
fn replace_bundle(pending: &mut PendingUpdate) -> CommandResult<()> {
    if !pending.installed {
        let bytes = pending
            .bytes
            .as_ref()
            .ok_or("backend.errors.updateUnavailable")?;
        #[cfg(target_os = "macos")]
        let bundle = tauri::utils::platform::current_exe()
            .and_then(|executable| macos::own_bundle_path(&executable))
            .map_err(|error| {
                tracing::warn!(%error, "update requires a normally installed app bundle");
                "backend.errors.updateInstallLocationRequired"
            })?;
        pending.update.install(bytes).map_err(|error| {
            tracing::warn!(%error, "signed update installation failed");
            "backend.errors.updateInstallFailed"
        })?;
        pending.installed = true;
        pending.bytes = None;
        #[cfg(target_os = "macos")]
        {
            pending.installed_bundle = Some(bundle);
        }
    }
    #[cfg(target_os = "macos")]
    macos::clear_update_quarantine(
        pending
            .installed_bundle
            .as_deref()
            .expect("installed bundle"),
    )
    .map_err(|error| {
        tracing::warn!(%error, "verified update installed but quarantine cleanup failed");
        "backend.errors.updateRestartPreparationFailed"
    })?;
    Ok(())
}

#[tauri::command]
pub async fn install_app_update(app: tauri::AppHandle) -> CommandResult<()> {
    #[cfg(desktop)]
    {
        use std::sync::atomic::Ordering::Relaxed;
        let state = app.state::<UpdateState>();
        if crate::system_shutting_down() || state.installing.swap(true, Relaxed) {
            return Err("backend.errors.updateUnavailable".into());
        }
        let result = install_pending_update(&app, false).await;
        state.installing.store(false, Relaxed);
        let installed = result.is_ok();
        let handle = app.clone();
        // Decided on the main thread, where a shutdown starts.
        let _ = app.run_on_main_thread(move || {
            match after_install(installed, crate::system_shutting_down()) {
                AfterInstall::Finish => {
                    handle.state::<UpdateState>().authorize_exit();
                    handle.request_restart();
                }
                AfterInstall::StayOpen => crate::resume_after_refused_quit(&handle),
                AfterInstall::LeaveToSystem => {}
            }
        });
        result
    }
    #[cfg(mobile)]
    {
        let _ = app;
        Err("backend.errors.updateUnavailable".into())
    }
}

/// Whether this exit request is the one an install saved the drafts for.
#[cfg(desktop)]
pub(crate) fn take_prepared_exit(app: &tauri::AppHandle) -> bool {
    app.state::<UpdateState>().take_exit_authorization()
}

#[cfg(desktop)]
pub(crate) fn installation_in_progress(app: &tauri::AppHandle) -> bool {
    app.state::<UpdateState>()
        .installing
        .load(std::sync::atomic::Ordering::Relaxed)
}

/// What follows an install.
#[cfg(desktop)]
#[derive(Debug, PartialEq, Eq)]
enum AfterInstall {
    /// Restart or quit, as the install was asked for.
    Finish,
    StayOpen,
    /// A logout or shutdown ends the app; a restart would relaunch into it.
    LeaveToSystem,
}

#[cfg(desktop)]
fn after_install(installed: bool, system_shutting_down: bool) -> AfterInstall {
    match (system_shutting_down, installed) {
        (true, _) => AfterInstall::LeaveToSystem,
        (false, true) => AfterInstall::Finish,
        (false, false) => AfterInstall::StayOpen,
    }
}

/// The regular quit has already flushed drafts. Install only a complete,
/// signature-verified download and leave the app open if installation fails.
#[cfg(desktop)]
pub(crate) fn install_on_exit(app: &tauri::AppHandle) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let state = app.state::<UpdateState>();
    if state.installing.load(Relaxed) {
        return true;
    }
    if !state.ready.load(Relaxed) {
        return false;
    }
    if state.installing.swap(true, Relaxed) {
        return true;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = install_pending_update(&app, true).await;
        app.state::<UpdateState>().installing.store(false, Relaxed);
        let installed = result.is_ok();
        if let Err(error) = result {
            tracing::warn!(%error, "update on quit was stopped");
            let _ = app.emit("app-update:failed", error.encoded());
        }
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            match after_install(installed, crate::system_shutting_down()) {
                AfterInstall::Finish => {
                    handle.state::<UpdateState>().authorize_exit();
                    handle.exit(0);
                }
                AfterInstall::StayOpen => crate::resume_after_refused_quit(&handle),
                AfterInstall::LeaveToSystem => {}
            }
        });
    });
    true
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_shutdown_that_starts_during_the_draft_save_keeps_the_bundle() {
        let gate = ReplaceGate::default();
        let (acknowledge, acknowledged) = tokio::sync::oneshot::channel::<()>();
        let mut replaced = false;
        let install = flush_then_replace(
            &gate,
            async { acknowledged.await.map_err(|error| error.to_string()) },
            || {
                replaced = true;
                Ok(())
            },
        );
        let shutdown = async {
            gate.bar();
            acknowledge.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(install, shutdown);
        assert!(result.is_err());
        assert!(!replaced);
    }

    #[tokio::test]
    async fn a_shutdown_sees_a_replacement_that_got_there_first() {
        let gate = ReplaceGate::default();
        let result = flush_then_replace(&gate, std::future::ready(Ok(())), || {
            gate.bar();
            assert!(gate.replacing(), "the shutdown has to wait for this one");
            Ok(())
        })
        .await;
        assert!(result.is_ok());
        assert!(!gate.replacing());
        assert!(gate.enter().is_none());
    }

    #[test]
    fn an_install_authorizes_a_single_exit_request() {
        let state = UpdateState::default();
        assert!(!state.take_exit_authorization());
        state.authorize_exit();
        assert!(state.take_exit_authorization());
        // That exit can still be refused; the next one asks the composers again.
        assert!(!state.take_exit_authorization());
    }

    async fn offered(
        channel: UpdateChannel,
        installed: &str,
        stable: Result<&str, &'static str>,
        nightly: Result<&str, &'static str>,
    ) -> Result<Option<String>, &'static str> {
        let installed: semver::Version = installed.parse().unwrap();
        check_release_feeds(
            channel,
            |feed| {
                let result = match feed {
                    UpdateChannel::Stable => stable,
                    UpdateChannel::Nightly => nightly,
                };
                let installed = &installed;
                async move {
                    result.map(|candidate| {
                        (candidate.parse::<semver::Version>().unwrap() > *installed)
                            .then(|| candidate.to_owned())
                    })
                }
            },
            |version| version.parse().unwrap(),
        )
        .await
    }

    #[test]
    fn an_install_never_restarts_into_a_shutdown() {
        assert_eq!(after_install(true, false), AfterInstall::Finish);
        assert_eq!(after_install(false, false), AfterInstall::StayOpen);
        for installed in [true, false] {
            assert_eq!(after_install(installed, true), AfterInstall::LeaveToSystem);
        }
    }

    #[tokio::test]
    async fn nightly_offers_stable_when_the_rolling_nightly_is_older() {
        assert_eq!(
            offered(
                UpdateChannel::Nightly,
                "0.1.11-nightly.26",
                Ok("0.1.14"),
                Ok("0.1.11-nightly.26")
            )
            .await,
            Ok(Some("0.1.14".into()))
        );
    }

    #[tokio::test]
    async fn nightly_offers_the_newer_nightly_and_orders_run_numbers_numerically() {
        assert_eq!(
            offered(
                UpdateChannel::Nightly,
                "0.1.11-nightly.26",
                Ok("0.1.14"),
                Ok("0.1.15-nightly.27")
            )
            .await,
            Ok(Some("0.1.15-nightly.27".into()))
        );
        assert_eq!(
            offered(
                UpdateChannel::Nightly,
                "0.1.15-nightly.9",
                Ok("0.1.14"),
                Ok("0.1.15-nightly.10")
            )
            .await,
            Ok(Some("0.1.15-nightly.10".into()))
        );
    }

    #[tokio::test]
    async fn stable_supersedes_a_nightly_of_the_same_base_version() {
        assert_eq!(
            offered(
                UpdateChannel::Nightly,
                "0.1.14-nightly.26",
                Ok("0.1.14"),
                Ok("0.1.14-nightly.27")
            )
            .await,
            Ok(Some("0.1.14".into()))
        );
    }

    #[tokio::test]
    async fn equal_and_older_releases_are_not_offered() {
        for installed in ["0.1.14", "0.1.15-nightly.27"] {
            assert_eq!(
                offered(
                    UpdateChannel::Nightly,
                    installed,
                    Ok("0.1.14"),
                    Ok("0.1.11-nightly.26")
                )
                .await,
                Ok(None)
            );
        }
    }

    #[tokio::test]
    async fn stable_never_checks_the_nightly_feed() {
        let result = check_release_feeds(
            UpdateChannel::Stable,
            |feed| async move {
                assert_eq!(feed, UpdateChannel::Stable);
                Ok(Some("0.1.14".to_owned()))
            },
            |version| version.parse().unwrap(),
        )
        .await;
        assert_eq!(result, Ok(Some("0.1.14".into())));
        assert_eq!(
            offered(
                UpdateChannel::Stable,
                "0.1.14",
                Ok("0.1.14"),
                Ok("0.1.15-nightly.27")
            )
            .await,
            Ok(None)
        );
    }

    #[tokio::test]
    async fn either_feed_can_fail_without_hiding_an_available_update() {
        assert_eq!(
            offered(
                UpdateChannel::Nightly,
                "0.1.11-nightly.26",
                Err("unreachable"),
                Ok("0.1.15-nightly.27")
            )
            .await,
            Ok(Some("0.1.15-nightly.27".into()))
        );
        assert_eq!(
            offered(
                UpdateChannel::Nightly,
                "0.1.11-nightly.26",
                Ok("0.1.14"),
                Err("unreachable")
            )
            .await,
            Ok(Some("0.1.14".into()))
        );
        assert_eq!(
            offered(
                UpdateChannel::Nightly,
                "0.1.15-nightly.27",
                Err("unreachable"),
                Ok("0.1.15-nightly.27")
            )
            .await,
            Ok(None)
        );
        assert_eq!(
            offered(
                UpdateChannel::Nightly,
                "0.1.14",
                Err("unreachable"),
                Err("unreachable")
            )
            .await,
            Err("unreachable")
        );
    }

    #[tokio::test]
    async fn equal_candidates_prefer_the_stable_feed() {
        let result = check_release_feeds(
            UpdateChannel::Nightly,
            |feed| async move { Ok(Some((feed, "0.1.14"))) },
            |(_, version)| version.parse().unwrap(),
        )
        .await;
        assert_eq!(result, Ok(Some((UpdateChannel::Stable, "0.1.14"))));
    }

    #[test]
    fn only_expected_windows_in_the_current_round_can_acknowledge() {
        let mut round = FlushRound {
            id: "current".into(),
            windows: std::collections::BTreeSet::from(["main".into(), "compose-1".into()]),
            failed: false,
        };
        assert!(!round.acknowledge("main", "old", true));
        assert!(!round.acknowledge("message-file-1", "current", false));
        assert!(round.acknowledge("main", "current", true));
        assert!(!round.acknowledge("main", "current", false));
        assert!(!round.failed);
        assert!(round.acknowledge("compose-1", "current", false));
        assert!(round.failed);
        assert!(round.windows.is_empty());
    }

    #[test]
    fn refuses_another_channel_or_version_even_at_the_trusted_host() {
        let manifest = serde_json::json!({ "channel": "stable", "release_tag": "v0.1.1", "app_identifier": "de.tbuck.satchel" });
        let url = reqwest::Url::parse(
            "https://github.com/tbuck-software/satchel/releases/download/v0.1.1/app.tar.gz",
        )
        .unwrap();
        assert!(permitted_release("stable", "0.1.1", &manifest, &url));
        assert!(!permitted_release("nightly", "0.1.1", &manifest, &url));
        assert!(!permitted_release("stable", "0.1.2", &manifest, &url));
        let mut foreign = url.clone();
        foreign
            .set_host(Some("github.com.attacker.example"))
            .unwrap();
        assert!(!permitted_release("stable", "0.1.1", &manifest, &foreign));
        foreign = url.clone();
        foreign.set_query(Some("token=fixture"));
        assert!(!permitted_release("stable", "0.1.1", &manifest, &foreign));
    }

    #[test]
    fn feed_metadata_cannot_relabel_a_prerelease_as_stable() {
        for (channel, version) in [
            ("stable", "0.1.15-nightly.27"),
            ("nightly", "0.1.14"),
            ("nightly", "0.1.15-beta.1"),
            ("nightly", "0.1.15-nightly.27+other"),
        ] {
            let manifest = serde_json::json!({
                "channel": channel,
                "release_tag": format!("v{version}"),
                "app_identifier": "de.tbuck.satchel"
            });
            let url = reqwest::Url::parse(&format!(
                "https://github.com/tbuck-software/satchel/releases/download/v{version}/app.tar.gz"
            ))
            .unwrap();
            assert!(!permitted_release(channel, version, &manifest, &url));
        }
    }

    #[test]
    fn channels_have_separate_feeds() {
        assert!(feed_url("stable").contains("/releases/latest/download/"));
        assert!(feed_url("nightly").contains("/releases/download/nightly/"));
        assert!(feed_url("nightly").ends_with("/satchel.json"));
    }

    #[tokio::test]
    async fn channel_choice_survives_a_new_connection_without_changing_mail() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let url = format!("sqlite:{}", file.path().display());
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        sqlx::query(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT, updated_at TEXT)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO app_settings VALUES ('fixture.mail', 'unchanged', '')")
            .execute(&pool)
            .await
            .unwrap();
        save_channel(&pool, UpdateChannel::Nightly).await.unwrap();
        pool.close().await;
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        assert_eq!(saved_channel(&pool).await.unwrap(), UpdateChannel::Nightly);
        save_channel(&pool, UpdateChannel::Stable).await.unwrap();
        assert_eq!(saved_channel(&pool).await.unwrap(), UpdateChannel::Stable);
        let value: String =
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'fixture.mail'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(value, "unchanged");
        pool.close().await;
    }

    #[test]
    fn a_daily_bundle_cannot_be_offered_to_the_regular_app() {
        let url = reqwest::Url::parse("https://github.com/tbuck-software/satchel/releases/download/v0.1.1-nightly.42/app.tar.gz").unwrap();
        let mut manifest = serde_json::json!({"channel": "nightly", "release_tag": "v0.1.1-nightly.42", "app_identifier": "de.tbuck.satchel.daily"});
        assert!(!permitted_release(
            "nightly",
            "0.1.1-nightly.42",
            &manifest,
            &url
        ));
        manifest["app_identifier"] = "de.tbuck.satchel".into();
        assert!(permitted_release(
            "nightly",
            "0.1.1-nightly.42",
            &manifest,
            &url
        ));
    }
}
