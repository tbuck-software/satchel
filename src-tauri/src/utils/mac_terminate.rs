//! Dock Quit, AppleScript `quit` and a system logout, restart or shutdown send
//! a quit Apple Event. AppKit would answer it with `terminate:`, which never
//! raises `ExitRequested`, refuses a second event while one is pending and does
//! not ask at all under a modal save panel or alert. So Satchel handles the
//! event itself: it suspends it and answers when the outcome is known.

use std::{
    cell::RefCell,
    collections::BTreeSet,
    ffi::c_void,
    sync::{Mutex, Once, OnceLock},
    time::{Duration, Instant},
};

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Imp, NSObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, ClassType, Encoding, MainThreadMarker, RefEncode};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSApplicationDelegate,
    NSApplicationTerminateReply, NSMenu, NSModalResponse, NSModalResponseCancel, NSWindow,
};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer,
};
use tauri::{
    menu::{ContextMenu, Menu},
    AppHandle, Emitter, Manager, WebviewWindow,
};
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

/// A quit event waiting for its answer.
struct HeldQuit {
    suspension: *const Suspension,
    wants_reply: bool,
}

thread_local! {
    /// Main thread only, like the events themselves.
    static HELD: RefCell<Held<HeldQuit>> = const { RefCell::new(Held::new()) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "SatchelQuitHandler"]
    struct QuitHandler;

    impl QuitHandler {
        #[unsafe(method(handleQuitEvent:withReplyEvent:))]
        fn handle(&self, event: &NSAppleEventDescriptor, reply: &NSAppleEventDescriptor) {
            quit_requested(event, reply);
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

fn quit_requested(event: &NSAppleEventDescriptor, reply: &NSAppleEventDescriptor) {
    let received = Instant::now();
    let Some(app) = APP.get() else {
        return;
    };
    let manager = NSAppleEventManager::sharedAppleEventManager();
    let held = HeldQuit {
        // SAFETY: called while the manager dispatches this event.
        suspension: unsafe { msg_send![&manager, suspendCurrentAppleEvent] },
        wants_reply: wants_reply(reply),
    };
    HELD.with_borrow_mut(|events| events.hold(held));
    match system_quit::quit_event(quit_reason(event), SHUTDOWN.started()) {
        QuitEvent::Prepare => prepare_for_shutdown(app, received),
        QuitEvent::Join if SHUTDOWN.replied() => answer_quit_events(true),
        QuitEvent::Join => {}
        QuitEvent::Interactive => {
            tracing::info!("quit event without a reason: quitting like Cmd-Q");
            quit_interactively(app);
        }
    }
}

/// Cmd-Q, the menus, Dock Quit and AppleScript. An open picker or dialog is
/// cancelled, then the drafts are checked as usual. Main thread only.
pub(crate) fn quit_interactively(app: &AppHandle) {
    // A shutdown under way ends the app itself.
    if SHUTDOWN.started() {
        return;
    }
    // The quit warning is the one dialog that stays.
    if let Some(mtm) = MainThreadMarker::new() {
        if !draft_flush::warning_shown() {
            close_dialogs(mtm);
        }
    }
    let app = app.clone();
    // From the run loop, once a cancelled modal session has unwound.
    after(Duration::ZERO, move || app.exit(0));
}

/// The identifier of Satchel's two Quit items, in the app menu and the tray.
const QUIT_ITEM: &str = "satchel.quit";

/// Whether AppKit may run a menu item under an app-modal panel.
fn works_under_panels(identifier: Option<&str>) -> bool {
    identifier == Some(QUIT_ITEM)
}

/// AppKit ignores a menu target under an app-modal panel, such as the webview's
/// file picker, unless it says it works there. Muda's items are their own
/// targets and share one class, so each item is asked.
extern "C-unwind" fn works_when_modal(item: &AnyObject, _selector: Sel) -> Bool {
    // SAFETY: only added to muda's `NSMenuItem` subclass.
    let identifier: Option<Retained<NSString>> = unsafe { msg_send![item, identifier] };
    Bool::new(works_under_panels(
        identifier
            .map(|identifier| identifier.to_string())
            .as_deref(),
    ))
}

/// Lets the Quit item that ends `menu` work under panels. `menu` is the tray
/// menu, or with `menu_bar` the menu bar, whose first submenu ends in Quit.
/// Needed for every menu built, as its items are new.
pub(crate) fn quit_under_panels(app: &AppHandle, menu: &Menu<tauri::Wry>, menu_bar: bool) {
    let menu = menu.clone();
    if let Err(error) = app.run_on_main_thread(move || mark_quit_item(&menu, menu_bar)) {
        tracing::error!(%error, "Quit does nothing under a file picker");
    }
}

fn mark_quit_item(menu: &Menu<tauri::Wry>, menu_bar: bool) {
    fn native(menu: &impl ContextMenu) -> *mut c_void {
        menu.inner_context().ns_menu()
    }
    // SAFETY: muda's live `NSMenu`, used on the main thread.
    let root = unsafe { native(menu).cast::<NSMenu>().as_ref() };
    let submenu = root
        .filter(|_| menu_bar)
        .and_then(|root| root.itemArray().firstObject())
        .and_then(|item| item.submenu());
    let holder = if menu_bar { submenu.as_deref() } else { root };
    let Some(quit) = holder.and_then(|menu| menu.itemArray().lastObject()) else {
        tracing::error!("no Quit menu item; it does nothing under a file picker");
        return;
    };
    // SAFETY: `NSMenuItem` takes a string identifier.
    unsafe {
        let _: () = msg_send![&quit, setIdentifier: &*NSString::from_str(QUIT_ITEM)];
    }

    static ADDED: Once = Once::new();
    ADDED.call_once(|| {
        type WorksWhenModal = extern "C-unwind" fn(&AnyObject, Sel) -> Bool;
        // SAFETY: `B@:` = BOOL return, object self, selector.
        let added = unsafe {
            objc2::ffi::class_addMethod(
                quit.class() as *const _ as *mut _,
                sel!(worksWhenModal),
                std::mem::transmute::<WorksWhenModal, Imp>(works_when_modal),
                c"B@:".as_ptr(),
            )
        };
        if !added.as_bool() {
            tracing::error!("menu items already decide about modal panels");
        }
    });
}

/// Answer the held quit events: success when Satchel leaves, "user canceled"
/// when it stays. Main thread only.
pub(crate) fn answer_quit_events(quits: bool) {
    let (events, error) = HELD.with_borrow_mut(|held| held.settle(quits, SHUTDOWN.started()));
    let manager = NSAppleEventManager::sharedAppleEventManager();
    for event in events {
        // SAFETY: each ID came from `suspendCurrentAppleEvent`; `settle` drained
        // it, so it is resumed once. The reply stays the manager's: a plain
        // pointer, never retained.
        unsafe {
            if let Some(error) = error.filter(|_| event.wants_reply) {
                let reply: *const NSAppleEventDescriptor =
                    msg_send![&manager, replyAppleEventForSuspensionID: event.suspension];
                if let Some(reply) = reply.as_ref() {
                    set_error(reply, error);
                }
            }
            let _: () = msg_send![&manager, resumeWithSuspensionID: event.suspension];
        }
    }
}

/// A sender that asked for no reply gets a `typeNull` one, not to be touched.
fn wants_reply(reply: &NSAppleEventDescriptor) -> bool {
    // SAFETY: a four byte code.
    let kind: u32 = unsafe { msg_send![reply, descriptorType] };
    kind != u32::from_be_bytes(*b"null")
}

fn set_error(reply: &NSAppleEventDescriptor, error: i32) {
    if !wants_reply(reply) {
        return;
    }
    let code = NSAppleEventDescriptor::descriptorWithInt32(error);
    // SAFETY: a reply event takes any descriptor under a four byte keyword.
    unsafe {
        let _: () = msg_send![
            reply,
            setParamDescriptor: &*code,
            forKeyword: u32::from_be_bytes(*b"errn")
        ];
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
    quit_interactively(app);
    NSApplicationTerminateReply::TerminateCancel
}

/// `received` is when the quit event arrived; the budget counts from there.
fn prepare_for_shutdown(app: &AppHandle, received: Instant) {
    if !SHUTDOWN.begin() {
        return;
    }
    tracing::info!("preparing for logout or shutdown");
    // Armed first: closing the dialogs runs code of theirs.
    after(BACKSTOP.saturating_sub(received.elapsed()), || {
        if !SHUTDOWN.replied() {
            tracing::warn!("shutdown preparation did not finish");
        }
        finish_shutdown();
    });
    app.state::<app_update::UpdateState>().bar_replacement();
    // Before the dialogs close, so the quit warning's answer is ignored.
    draft_flush::abandon_round();
    if let Some(mtm) = MainThreadMarker::new() {
        close_dialogs(mtm);
    }

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let budget = BUDGET.saturating_sub(received.elapsed());
        if let Some(window) = system_quit::prepare(&AppSteps(app.clone()), budget).await {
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

/// How a sheet that ignores `cancel:` is ended. A print sheet prints on any
/// answer but `Cancel`, `Abort` included.
fn stubborn_sheet_response() -> NSModalResponse {
    NSModalResponseCancel
}

fn close_sheet(parent: &NSWindow) {
    // Ending one presents the next queued; one that will not end stops this.
    for _ in 0..4 {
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
            }
        }
        // Alerts and the print sheet answer `cancel:` and stay.
        if parent.attachedSheet().is_some_and(|still| still == sheet) {
            parent.endSheet_returnCode(&sheet, stubborn_sheet_response());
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
        tracing::info!("leaving for logout or shutdown");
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply event as AppKit hands one to a sender that waits.
    fn reply_event() -> Retained<NSAppleEventDescriptor> {
        // SAFETY: four byte codes and a nil target descriptor.
        unsafe {
            msg_send![
                NSAppleEventDescriptor::class(),
                appleEventWithEventClass: u32::from_be_bytes(*b"aevt"),
                eventID: u32::from_be_bytes(*b"ansr"),
                targetDescriptor: None::<&NSAppleEventDescriptor>,
                returnID: 0i16,
                transactionID: 0i32
            ]
        }
    }

    fn error_of(reply: &NSAppleEventDescriptor) -> Option<i32> {
        // SAFETY: a four byte keyword.
        unsafe {
            let error: Option<Retained<NSAppleEventDescriptor>> =
                msg_send![reply, paramDescriptorForKeyword: u32::from_be_bytes(*b"errn")];
            error.map(|error| msg_send![&error, int32Value])
        }
    }

    #[test]
    fn only_a_sender_that_waits_is_told_about_a_refusal() {
        let waiting = reply_event();
        assert!(wants_reply(&waiting));
        set_error(&waiting, system_quit::QUIT_REFUSED);
        assert_eq!(error_of(&waiting), Some(-128));

        let silent = NSAppleEventDescriptor::nullDescriptor();
        assert!(!wants_reply(&silent));
        set_error(&silent, system_quit::QUIT_REFUSED);
        assert_eq!(error_of(&silent), None);
        assert!(!wants_reply(&silent));
    }

    #[test]
    fn a_sheet_that_stays_is_ended_as_cancelled() {
        let response = stubborn_sheet_response();
        assert_eq!(response, NSModalResponseCancel);
        assert_ne!(response, objc2_app_kit::NSModalResponseAbort);
        assert_ne!(response, objc2_app_kit::NSModalResponseStop);
    }

    #[test]
    fn only_quit_works_under_a_panel() {
        assert!(works_under_panels(Some(QUIT_ITEM)));
        assert!(!works_under_panels(None));
        assert!(!works_under_panels(Some("")));
        assert!(!works_under_panels(Some("show")));
    }
}
