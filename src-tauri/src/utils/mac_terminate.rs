//! Dock Quit and a system logout, restart or shutdown end in AppKit's
//! `terminate:`, which never raises `ExitRequested`. Tao's app delegate does not
//! answer `applicationShouldTerminate:`, so Satchel adds the method.

use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Imp, ProtocolObject, Sel};
use objc2::{msg_send, sel, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationDelegate, NSApplicationTerminateReply};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSRunLoop, NSRunLoopCommonModes, NSTimer,
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::oneshot;

use crate::commands::{
    app_update, draft_editors, draft_flush,
    system_quit::{self, Acks, Steps, Verdict, BUDGET},
};
use crate::sync::idle::{IdleControl, QUIT_LOGOUT_BUDGET};

/// Answers AppKit if the preparation itself never reports back.
const BACKSTOP: Duration = BUDGET.saturating_add(Duration::from_secs(1));

static APP: OnceLock<AppHandle> = OnceLock::new();
/// AppKit is waiting for our reply; every other quit request is held.
static PENDING: AtomicBool = AtomicBool::new(false);
/// Tells a backstop timer from an earlier, refused shutdown apart.
static ATTEMPT: AtomicU64 = AtomicU64::new(0);
static ROUND: Mutex<Option<(Acks, Option<oneshot::Sender<()>>)>> = Mutex::new(None);
static REFUSED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Add `applicationShouldTerminate:` to Tao's delegate. Main thread only.
pub fn init(app: AppHandle) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("quit hook must be installed on the main thread");
        return;
    };
    if APP.set(app).is_err() {
        return;
    }
    let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() else {
        tracing::warn!("macOS application delegate unavailable; Dock Quit saves no drafts");
        return;
    };
    let delegate: &ProtocolObject<dyn NSApplicationDelegate> = &delegate;
    let delegate: &AnyObject = delegate.as_ref();

    type ShouldTerminate =
        unsafe extern "C-unwind" fn(&AnyObject, Sel, &NSApplication) -> NSApplicationTerminateReply;
    let implementation: Imp = unsafe {
        std::mem::transmute::<ShouldTerminate, Imp>(application_should_terminate as ShouldTerminate)
    };
    // `Q@:@` = NSUInteger return, object self, selector, object argument.
    let added = unsafe {
        objc2::ffi::class_addMethod(
            delegate.class() as *const _ as *mut _,
            sel!(applicationShouldTerminate:),
            implementation,
            c"Q@:@".as_ptr(),
        )
    };
    if !added.as_bool() {
        tracing::warn!("macOS application delegate already decides termination");
    }
}

pub(crate) fn pending() -> bool {
    PENDING.load(SeqCst)
}

/// A composer's answer; ids of other rounds are ignored.
pub(crate) fn acknowledge(window: &str, id: &str, saved: bool) {
    if let Some((acks, done)) = ROUND.lock().expect("system quit lock").as_mut() {
        acks.acknowledge(id, window, saved);
        if acks.complete() {
            if let Some(done) = done.take() {
                let _ = done.send(());
            }
        }
    }
}

unsafe extern "C-unwind" fn application_should_terminate(
    _delegate: &AnyObject,
    _selector: Sel,
    _application: &NSApplication,
) -> NSApplicationTerminateReply {
    let Some(app) = APP.get() else {
        return NSApplicationTerminateReply::TerminateNow;
    };
    if pending() {
        return NSApplicationTerminateReply::TerminateLater;
    }
    // The updater saved every draft and is leaving.
    if app_update::exit_is_prepared(app) {
        return NSApplicationTerminateReply::TerminateNow;
    }
    // Dock, App Switcher, AppleScript: cancel and do exactly what Cmd-Q does.
    if !system_is_ending() {
        tracing::info!("terminate without a quit reason: quitting like Cmd-Q");
        app.exit(0);
        return NSApplicationTerminateReply::TerminateCancel;
    }
    prepare_for_shutdown(app);
    NSApplicationTerminateReply::TerminateLater
}

/// loginwindow's quit event carries a reason (`kAEQuitReason`); others do not.
fn system_is_ending() -> bool {
    const QUIT_REASON: u32 = u32::from_be_bytes(*b"why?");
    let Some(event) = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent() else {
        return false;
    };
    // SAFETY: `AEKeyword` is a four byte code; the typed binding needs CoreServices.
    let reason: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![&event, attributeDescriptorForKeyword: QUIT_REASON] };
    reason.is_some()
}

fn prepare_for_shutdown(app: &AppHandle) {
    tracing::info!("preparing for logout or shutdown");
    PENDING.store(true, SeqCst);
    draft_flush::abandon_round();
    let attempt = ATTEMPT.fetch_add(1, SeqCst) + 1;
    arm_backstop(app.clone(), attempt);

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let refused = *REFUSED_AT.lock().expect("system quit lock");
        let may_refuse = system_quit::may_refuse(refused, Instant::now());
        let verdict = system_quit::prepare(&AppSteps(app.clone()), may_refuse, BUDGET).await;
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || answer(&handle, attempt, verdict));
    });
}

/// A run loop timer, because it fires while AppKit waits whatever else stalls.
fn arm_backstop(app: AppHandle, attempt: u64) {
    let block = RcBlock::new(move |_| {
        tracing::warn!("shutdown preparation did not finish");
        answer(&app, attempt, Verdict::Leave);
    });
    // SAFETY: the block only runs on the main run loop it is scheduled on.
    unsafe {
        let timer =
            NSTimer::timerWithTimeInterval_repeats_block(BACKSTOP.as_secs_f64(), false, &block);
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
    }
}

/// Reply to AppKit once per attempt. Main thread only.
fn answer(app: &AppHandle, attempt: u64, verdict: Verdict) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if ATTEMPT.load(SeqCst) != attempt || !PENDING.swap(false, SeqCst) {
        return;
    }
    let leave = match verdict {
        Verdict::Leave => true,
        Verdict::Stay(window) => {
            *REFUSED_AT.lock().expect("system quit lock") = Some(Instant::now());
            draft_editors::focus_window(app, &window);
            false
        }
    };
    NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(leave);
}

struct AppSteps(AppHandle);

impl Steps for AppSteps {
    async fn flush(&self) {
        let windows: BTreeSet<_> = draft_flush::composer_windows(&self.0);
        if windows.is_empty() {
            *ROUND.lock().expect("system quit lock") = None;
            return;
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (done, answered) = oneshot::channel();
        *ROUND.lock().expect("system quit lock") =
            Some((Acks::new(id.clone(), windows), Some(done)));
        let _ = self.0.emit("app:flush-drafts", &id);
        let _ = answered.await;
    }

    fn unsaved(&self) -> Option<String> {
        let round = ROUND.lock().expect("system quit lock");
        round
            .as_ref()
            .and_then(|(acks, _)| acks.failed())
            .map(Into::into)
    }

    async fn wind_down(&self) {
        if let Some(idle) = self.0.try_state::<IdleControl>() {
            if !idle.log_out_within(QUIT_LOGOUT_BUDGET).await {
                tracing::debug!("shutdown before every IDLE connection logged out");
            }
        }
        // Replacing the bundle must not be cut short. No update starts here.
        while app_update::installation_in_progress(&self.0) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
