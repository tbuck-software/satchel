//! Dock Quit and a system logout, restart or shutdown end in AppKit's
//! `terminate:`, which never raises `ExitRequested`. Tao's app delegate does not
//! answer `applicationShouldTerminate:`, so Satchel adds the method.

use std::{
    collections::BTreeSet,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Imp, ProtocolObject, Sel};
use objc2::{msg_send, sel, MainThreadMarker};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSApplicationDelegate,
    NSApplicationTerminateReply, NSModalResponse, NSWindow,
};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer,
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio::sync::oneshot;

use crate::commands::{
    app_update, draft_flush,
    system_quit::{self, Acks, Shutdown, Steps, BUDGET},
};
use crate::sync::idle::{IdleControl, QUIT_LOGOUT_BUDGET};

/// Answers AppKit if the preparation itself never reports back.
const BACKSTOP: Duration = BUDGET.saturating_add(Duration::from_secs(1));

static APP: OnceLock<AppHandle> = OnceLock::new();
static SHUTDOWN: Shutdown = Shutdown::new();
static ROUND: Mutex<Option<(Acks, Option<oneshot::Sender<()>>)>> = Mutex::new(None);

/// Add `applicationShouldTerminate:` to Tao's delegate. Main thread only.
pub fn init(app: AppHandle) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::error!("quit hook must be installed on the main thread");
        return;
    };
    if APP.set(app).is_err() {
        return;
    }
    let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() else {
        tracing::error!("no application delegate; Dock Quit and logout save no drafts");
        debug_assert!(false, "no application delegate for the quit hook");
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
        tracing::error!("the delegate already decides termination; logout saves no drafts");
    }
    debug_assert!(
        added.as_bool(),
        "Tao implements applicationShouldTerminate:"
    );
}

/// A logout or shutdown has started. It alone ends the app from here on.
pub(crate) fn shutting_down() -> bool {
    SHUTDOWN.started()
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
    if SHUTDOWN.replied() {
        return NSApplicationTerminateReply::TerminateNow;
    }
    if SHUTDOWN.started() || system_is_ending() {
        prepare_for_shutdown(app);
        return NSApplicationTerminateReply::TerminateLater;
    }
    // Dock, App Switcher, AppleScript: cancel and do exactly what Cmd-Q does.
    tracing::info!("terminate without a quit reason: quitting like Cmd-Q");
    app.exit(0);
    NSApplicationTerminateReply::TerminateCancel
}

/// loginwindow's quit event carries a reason (`kAEQuitReason`); others do not.
fn system_is_ending() -> bool {
    const QUIT_REASON: u32 = u32::from_be_bytes(*b"why?");
    let Some(event) = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent() else {
        return false;
    };
    // SAFETY: both are four byte codes; the typed bindings need CoreServices.
    let reason: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![&event, attributeDescriptorForKeyword: QUIT_REASON] };
    reason.is_some_and(|reason| {
        let code: u32 = unsafe { msg_send![&reason, enumCodeValue] };
        system_quit::is_system_quit_reason(code)
    })
}

fn prepare_for_shutdown(app: &AppHandle) {
    if !SHUTDOWN.begin() {
        return;
    }
    tracing::info!("preparing for logout or shutdown");
    app.state::<app_update::UpdateState>().bar_replacement();
    draft_flush::abandon_round();
    arm_backstop();

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(window) = system_quit::prepare(&AppSteps(app.clone()), BUDGET).await {
            tracing::warn!(%window, "draft not saved before shutdown; its local copy stays");
        }
        if composer_silent() {
            tracing::warn!("a composer did not answer before shutdown");
        }
        let _ = app.run_on_main_thread(answer);
    });
}

fn composer_silent() -> bool {
    let round = ROUND.lock().expect("system quit lock");
    round.as_ref().is_some_and(|(acks, _)| !acks.complete())
}

/// A run loop timer, because it fires while AppKit waits whatever else stalls.
fn arm_backstop() {
    let block = RcBlock::new(|_| {
        tracing::warn!("shutdown preparation did not finish");
        answer();
    });
    // SAFETY: the block only runs on the main run loop it is scheduled on.
    unsafe {
        let timer =
            NSTimer::timerWithTimeInterval_repeats_block(BACKSTOP.as_secs_f64(), false, &block);
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
    }
}

/// Let AppKit terminate. Main thread only.
fn answer() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if SHUTDOWN.claim_reply() {
        NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(true);
    }
}

/// The quit warning as a sheet a logout gets past; the dialog plugin's cannot be
/// configured. `answered` gets the button's index, and 0 (the first) when AppKit
/// ends the sheet to terminate. Returns how to take it down again (main thread),
/// or `None` when there is no window to attach to.
pub(crate) fn quit_sheet(
    window: &WebviewWindow,
    title: &str,
    message: &str,
    buttons: [&str; 3],
    answered: impl Fn(isize) + 'static,
) -> Option<Box<dyn FnOnce() + Send>> {
    let (Some(mtm), Ok(parent)) = (MainThreadMarker::new(), window.ns_window()) else {
        return None;
    };
    // SAFETY: Tauri's pointer to the live window, used on the main thread.
    let parent = unsafe { Retained::retain(parent.cast::<NSWindow>()) }?;
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    for button in buttons {
        alert.addButtonWithTitle(&NSString::from_str(button));
    }
    // The buttons' target is the alert, so the handler keeps it alive.
    let alive = alert.clone();
    let handler = RcBlock::new(move |response: NSModalResponse| {
        let _ = &alive;
        answered(response - NSAlertFirstButtonReturn);
    });
    alert.beginSheetModalForWindow_completionHandler(&parent, Some(&handler));
    let sheet = alert.window();
    // Otherwise AppKit may refuse `terminate:` without asking the delegate.
    sheet.setPreventsApplicationTerminationWhenModal(false);
    let shown = MainThreadBound::new((parent, sheet), mtm);
    Some(Box::new(move || {
        if let Some(mtm) = MainThreadMarker::new() {
            let (parent, sheet) = shown.get(mtm);
            parent.endSheet(sheet);
        }
    }))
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

    async fn log_out(&self) {
        if let Some(idle) = self.0.try_state::<IdleControl>() {
            if !idle.log_out_within(QUIT_LOGOUT_BUDGET).await {
                tracing::debug!("shutdown before every IDLE connection logged out");
            }
        }
    }

    async fn finish_install(&self) {
        while self.0.state::<app_update::UpdateState>().replacing() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
