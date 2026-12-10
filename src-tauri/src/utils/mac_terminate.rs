//! Dock Quit, AppleScript `quit` and a system logout, restart or shutdown send
//! a quit Apple Event. AppKit would answer it with `terminate:`, which never
//! raises `ExitRequested`, refuses a second event while one is pending and does
//! not ask at all under a modal save panel or alert. So Satchel handles the
//! event itself: it suspends it and answers when the outcome is known.

use std::{
    cell::RefCell,
    collections::BTreeSet,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Imp, NSObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, ClassType, Encoding, MainThreadMarker, RefEncode};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSApplicationDelegate,
    NSApplicationTerminateReply, NSModalResponse, NSModalResponseAbort, NSWindow,
};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer,
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio::sync::oneshot;

use crate::commands::{
    app_update, draft_flush,
    system_quit::{self, Acks, Held, QuitEvent, Shutdown, Steps, BUDGET},
};
use crate::sync::idle::{IdleControl, QUIT_LOGOUT_BUDGET};

/// Answers AppKit if the preparation itself never reports back.
const BACKSTOP: Duration = BUDGET.saturating_add(Duration::from_secs(1));

static APP: OnceLock<AppHandle> = OnceLock::new();
static SHUTDOWN: Shutdown = Shutdown::new();
static ROUND: Mutex<Option<(Acks, Option<oneshot::Sender<()>>)>> = Mutex::new(None);

/// `NSAppleEventManagerSuspensionID`, opaque.
#[repr(C)]
struct Suspension {
    _opaque: [u8; 0],
}

// SAFETY: the encoding AppKit declares for the suspension ID.
unsafe impl RefEncode for Suspension {
    const ENCODING_REF: Encoding =
        Encoding::Pointer(&Encoding::Struct("__NSAppleEventManagerSuspension", &[]));
}

thread_local! {
    /// Main thread only, like the events themselves.
    static HELD: RefCell<Held<*const Suspension>> = const { RefCell::new(Held::new()) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "SatchelQuitHandler"]
    struct QuitHandler;

    impl QuitHandler {
        #[unsafe(method(handleQuitEvent:withReplyEvent:))]
        fn handle(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            quit_requested(event);
        }
    }
);

/// Replace AppKit's quit event handler and add `applicationShouldTerminate:` to
/// Tao's delegate. Main thread only.
pub fn init(app: AppHandle) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::error!("quit hook must be installed on the main thread");
        return;
    };
    if APP.set(app).is_err() {
        return;
    }
    handle_quit_events();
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

fn handle_quit_events() {
    const CORE_EVENT: u32 = u32::from_be_bytes(*b"aevt");
    const QUIT: u32 = u32::from_be_bytes(*b"quit");
    // SAFETY: `init` is a plain NSObject initializer.
    let handler: Retained<QuitHandler> = unsafe { msg_send![QuitHandler::class(), new] };
    let manager = NSAppleEventManager::sharedAppleEventManager();
    // SAFETY: the selector is the one defined above.
    unsafe {
        let _: () = msg_send![
            &manager,
            setEventHandler: &*handler,
            andSelector: sel!(handleQuitEvent:withReplyEvent:),
            forEventClass: CORE_EVENT,
            andEventID: QUIT
        ];
    }
    // The manager does not retain its handlers.
    std::mem::forget(handler);
}

fn quit_requested(event: &NSAppleEventDescriptor) {
    let Some(app) = APP.get() else {
        return;
    };
    let manager = NSAppleEventManager::sharedAppleEventManager();
    // SAFETY: called while the manager dispatches this event.
    let held: *const Suspension = unsafe { msg_send![&manager, suspendCurrentAppleEvent] };
    HELD.with_borrow_mut(|events| events.hold(held));
    match system_quit::quit_event(quit_reason(event), SHUTDOWN.started()) {
        QuitEvent::Prepare => prepare_for_shutdown(app),
        QuitEvent::Join if SHUTDOWN.replied() => answer_quit_events(true),
        QuitEvent::Join => {}
        QuitEvent::Interactive => {
            tracing::info!("quit event without a reason: quitting like Cmd-Q");
            app.exit(0);
        }
    }
}

/// Answer the held quit events: success when Satchel leaves, "user canceled"
/// when it stays. Main thread only.
pub(crate) fn answer_quit_events(quits: bool) {
    let (events, error) = HELD.with_borrow_mut(|held| held.settle(quits, SHUTDOWN.started()));
    let manager = NSAppleEventManager::sharedAppleEventManager();
    for event in events {
        // SAFETY: each ID came from `suspendCurrentAppleEvent` and is used once.
        unsafe {
            if let Some(error) = error {
                let reply: Retained<NSAppleEventDescriptor> =
                    msg_send![&manager, replyAppleEventForSuspensionID: event];
                let code = NSAppleEventDescriptor::descriptorWithInt32(error);
                let _: () = msg_send![
                    &reply,
                    setParamDescriptor: &*code,
                    forKeyword: u32::from_be_bytes(*b"errn")
                ];
            }
            let _: () = msg_send![&manager, resumeWithSuspensionID: event];
        }
    }
}

/// loginwindow's quit event carries a reason (`kAEQuitReason`); others do not.
fn quit_reason(event: &NSAppleEventDescriptor) -> Option<u32> {
    const QUIT_REASON: u32 = u32::from_be_bytes(*b"why?");
    // SAFETY: both are four byte codes; the typed bindings need CoreServices.
    unsafe {
        let reason: Option<Retained<NSAppleEventDescriptor>> =
            msg_send![event, attributeDescriptorForKeyword: QUIT_REASON];
        reason.map(|reason| msg_send![&reason, enumCodeValue])
    }
}

/// A plain `terminate:`; quit events do not come through here.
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
    // A shutdown under way ends the app itself.
    if !SHUTDOWN.started() {
        app.exit(0);
    }
    NSApplicationTerminateReply::TerminateCancel
}

fn prepare_for_shutdown(app: &AppHandle) {
    if !SHUTDOWN.begin() {
        return;
    }
    tracing::info!("preparing for logout or shutdown");
    app.state::<app_update::UpdateState>().bar_replacement();
    // Before the dialogs close, so the quit warning's answer is ignored.
    draft_flush::abandon_round();
    if let Some(mtm) = MainThreadMarker::new() {
        close_dialogs(mtm);
    }
    after(BACKSTOP, || {
        if !SHUTDOWN.replied() {
            tracing::warn!("shutdown preparation did not finish");
        }
        finish_shutdown();
    });

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(window) = system_quit::prepare(&AppSteps(app.clone()), BUDGET).await {
            tracing::warn!(%window, "draft not saved before shutdown; its local copy stays");
        }
        if composer_silent() {
            tracing::warn!("a composer did not answer before shutdown");
        }
        let _ = app.run_on_main_thread(finish_shutdown);
    });
}

/// Close what would keep AppKit from terminating. Pickers answer "cancelled".
fn close_dialogs(mtm: MainThreadMarker) {
    let application = NSApplication::sharedApplication(mtm);
    for window in application.windows() {
        // Save panels and alerts set this; AppKit then refuses `terminate:`.
        window.setPreventsApplicationTerminationWhenModal(false);
    }
    for window in application.windows() {
        close_sheet(&window);
    }
    if application.modalWindow().is_some() {
        application.abortModal();
    }
}

fn close_sheet(parent: &NSWindow) {
    let Some(sheet) = parent.attachedSheet() else {
        return;
    };
    close_sheet(&sheet);
    sheet.setPreventsApplicationTerminationWhenModal(false);
    // SAFETY: a panel's `cancel:` takes a nullable sender.
    unsafe {
        let panel: bool = msg_send![&sheet, respondsToSelector: sel!(cancel:)];
        if panel {
            let _: () = msg_send![&sheet, cancel: None::<&AnyObject>];
        } else {
            parent.endSheet_returnCode(&sheet, NSModalResponseAbort);
        }
    }
}

/// A run loop timer, because it fires while AppKit is modal and outside Tao's
/// event callback, whatever else stalls.
fn after(delay: Duration, run: impl Fn() + 'static) {
    let block = RcBlock::new(move |_| run());
    // SAFETY: the block only runs on the main run loop it is scheduled on.
    unsafe {
        let timer =
            NSTimer::timerWithTimeInterval_repeats_block(delay.as_secs_f64(), false, &block);
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
    }
}

/// Answer and terminate, once. Main thread only.
fn finish_shutdown() {
    if !SHUTDOWN.claim_reply() {
        return;
    }
    // `terminate:` inside Tao's event callback would deadlock on its way out.
    after(Duration::ZERO, || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        // One may have opened while the drafts were saved.
        close_dialogs(mtm);
        answer_quit_events(true);
        NSApplication::sharedApplication(mtm).terminate(None);
        tracing::warn!("AppKit did not terminate; exiting");
        std::process::exit(0);
    });
}

fn composer_silent() -> bool {
    let round = ROUND.lock().expect("system quit lock");
    round.as_ref().is_some_and(|(acks, _)| !acks.complete())
}

/// The quit warning as a sheet a logout gets past; the dialog plugin's cannot be
/// configured. `answered` gets the button's index, and a negative number when
/// AppKit ends the sheet itself. Returns how to take it down again (main
/// thread), or `None` when there is no window to attach to.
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
