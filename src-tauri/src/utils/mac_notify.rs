//! Mail notifications on macOS, delivered through `UNUserNotificationCenter`.
//!
//! `tauri-plugin-notification` drops the notification response on desktop — its
//! `show()` calls `notify-rust` and discards the returned `NotificationResponse`.
//! A click therefore never reaches any handler, which is why the app used to
//! merely come to the front (macOS activates it on its own) and stay wherever
//! the user last was.
//!
//! `UserNotifications` hands the delegate the clicked notification's `userInfo`
//! verbatim. That is the only way to learn *which* of several pending mail
//! notifications the user picked — a heuristic over "the most recent thread"
//! cannot, and a click that arrives minutes later out of the notification centre
//! is entirely ordinary.
//!
//! The framework requires a real application bundle: `currentNotificationCenter`
//! raises `NSInternalInconsistencyException` when the executable is not inside a
//! `.app`. `cargo tauri dev` runs the bare binary, so every entry point here is
//! gated on [`is_bundled`] and callers fall back to the plugin.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{
    NSArray, NSBundle, NSDictionary, NSError, NSObject, NSObjectProtocol, NSSet, NSString,
};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNErrorCode, UNErrorDomain,
    UNMutableNotificationContent, UNNotification, UNNotificationAction,
    UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSound, UNTextInputNotificationAction, UNTextInputNotificationResponse,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use tauri::{AppHandle, Emitter, Manager};

use crate::commands::notification_reply::{deliver_reply, BannerReply, ReplyBinding};

/// Category the mail notifications register under. The quick actions hang off
/// the category, not off the individual notification.
const CATEGORY_MAIL: &str = "satchel.mail";
/// Reply opens the composer (the chat composer for a chat); no text field.
/// Used wherever a direct reply from the banner is not known to be safe.
const CATEGORY_MAIL_COMPOSER: &str = "satchel.mail.composer";
/// The same actions without Reply, for alerts from sources nobody can answer
/// (feeds, webhooks): their senders are synthetic.
const CATEGORY_MAIL_NO_REPLY: &str = "satchel.mail.noreply";
/// One-time passcode mail: replaces Reply with a background "Copy code" action.
const CATEGORY_MAIL_OTP: &str = "satchel.mail.otp";
/// Calendar reminders: no quick actions, but their own category so a click
/// can tell them from mail.
const CATEGORY_CALENDAR: &str = "satchel.calendar";

const ACTION_ARCHIVE: &str = "satchel.archive";
const ACTION_TRASH: &str = "satchel.trash";
const ACTION_READ: &str = "satchel.read";
const ACTION_COPY_OTP: &str = "satchel.copy_otp";
/// Text-input action: the reply typed into the banner.
const ACTION_REPLY: &str = "satchel.reply";
/// Plain action: bring the app forward on the reply composer.
const ACTION_REPLY_OPEN: &str = "satchel.reply.open";

/// Key under which the thread id travels in the notification's `userInfo`.
const USER_INFO_THREAD_ID: &str = "thread_id";
/// The message the banner announces; a quick reply answers this one.
const USER_INFO_MESSAGE_ID: &str = "message_id";
/// The account the banner belongs to; a reply is checked against it.
const USER_INFO_ACCOUNT_ID: &str = "account_id";
/// The normalized address a direct reply from this banner is promised to go to.
const USER_INFO_REPLY_TARGET: &str = "reply_target";
/// Present on a chat's banner.
const USER_INFO_REPLY_CHAT: &str = "reply_chat";
/// Present when the chat line was promised encrypted.
const USER_INFO_REPLY_ENCRYPTED: &str = "reply_encrypted";
/// Extracted one-time passcode carried by an OTP mail banner.
const USER_INFO_OTP_CODE: &str = "otp_code";
/// Prefix of the request identifier, which names the message on banners
/// delivered before `message_id` travelled in `userInfo`.
const REQUEST_ID_PREFIX: &str = "satchel-mail:";
/// `userInfo` keys of a calendar reminder: the event row (or occurrence) id and
/// the occurrence's start.
const USER_INFO_CALENDAR_EVENT: &str = "calendar_event_id";
const USER_INFO_CALENDAR_OCCURRENCE: &str = "calendar_occurrence";

/// Set once the delegate is installed. Delivery before that point would drop
/// clicks on the floor, so [`deliver`] refuses to run until it is true.
static READY: AtomicBool = AtomicBool::new(false);

/// The app handle the delegate routes actions through.
static APP: OnceLock<AppHandle> = OnceLock::new();

/// Whether this process runs from a real `.app` bundle.
///
/// Deliberately checks the bundle *path* rather than the identifier:
/// `mac-notification-sys` (reached through `tauri-plugin-notification`)
/// swizzles `-[NSBundle bundleIdentifier]` to fake one for unbundled binaries,
/// so the identifier stops being evidence of anything once a plugin
/// notification has been sent.
pub fn is_bundled() -> bool {
    static BUNDLED: OnceLock<bool> = OnceLock::new();
    *BUNDLED.get_or_init(|| {
        let path = NSBundle::mainBundle().bundlePath();
        path.to_string().ends_with(".app")
    })
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements beyond the ivars
    // declared here, and the delegate methods are only ever invoked by
    // UserNotifications on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SatchelNotificationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        /// Without this the system suppresses banners while Satchel is the
        /// frontmost app — which is exactly when a new mail is worth showing in
        /// a client the user keeps open all day.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive_response(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion: &block2::DynBlock<dyn Fn()>,
        ) {
            handle_response(response);
            completion.call(());
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: plain `-init` on a class with no ivars.
        unsafe { msg_send![super(mtm.alloc::<Self>().set_ivars(())), init] }
    }
}

/// Install the notification delegate and register the mail category.
///
/// Must run on the main thread and before the first notification is delivered;
/// `setup()` in `lib.rs` satisfies both.
pub fn init(app: AppHandle) {
    if !is_bundled() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::error!(target: "notify", "mac_notify::init called off the main thread");
        return;
    };
    let _ = APP.set(app);

    // `currentNotificationCenter` raises rather than returns nil when the
    // framework refuses this process — an unsigned bundle is the case a
    // `.app`-path check cannot see. An uncaught NSException here would take the
    // app down during startup, so a raise degrades to the plugin instead.
    let installed = objc2::exception::catch(|| {
        let center = UNUserNotificationCenter::currentNotificationCenter();

        // The delegate is a *weak* property on the center, so it has to outlive
        // this call — hence the leak. It lives as long as the process does.
        let delegate = Delegate::new(mtm);
        let protocol: &ProtocolObject<dyn UNUserNotificationCenterDelegate> =
            ProtocolObject::from_ref(&*delegate);
        center.setDelegate(Some(protocol));
        std::mem::forget(delegate);

        center.setNotificationCategories(&categories());

        let options = UNAuthorizationOptions::Alert
            | UNAuthorizationOptions::Sound
            | UNAuthorizationOptions::Badge;
        let completion = RcBlock::new(|granted: objc2::runtime::Bool, _error: *mut _| {
            if !granted.as_bool() {
                tracing::warn!(target: "notify", "notification authorization denied");
            }
        });
        center.requestAuthorizationWithOptions_completionHandler(options, &completion);
    });

    match installed {
        Ok(()) => READY.store(true, Ordering::Release),
        Err(err) => tracing::warn!(target: "notify", "UserNotifications unavailable: {err:?}"),
    }
}

/// Every category the app registers.
fn categories() -> Retained<NSSet<UNNotificationCategory>> {
    let calendar = UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &NSString::from_str(CATEGORY_CALENDAR),
        &NSArray::from_retained_slice(&[]),
        &NSArray::from_retained_slice(&[]),
        UNNotificationCategoryOptions::empty(),
    );
    let [with_reply, with_composer, without_reply, with_otp] = mail_categories();
    NSSet::from_retained_slice(&[with_reply, with_composer, without_reply, with_otp, calendar])
}

/// The quick actions shown on a mail notification.
///
/// `Destructive` paints the delete action red; none carry `Foreground`, so
/// acting on a mail never yanks the app in front of whatever the user is doing.
fn mail_categories() -> [Retained<UNNotificationCategory>; 4] {
    let strings = crate::commands::ui_strings::current();
    let action = |id: &str, title: &str, options: UNNotificationActionOptions| {
        UNNotificationAction::actionWithIdentifier_title_options(
            &NSString::from_str(id),
            &NSString::from_str(title),
            options,
        )
    };

    let reply = UNTextInputNotificationAction::actionWithIdentifier_title_options_textInputButtonTitle_textInputPlaceholder(
        &NSString::from_str(ACTION_REPLY),
        &NSString::from_str(&strings.notification_reply),
        UNNotificationActionOptions::empty(),
        &NSString::from_str(&strings.notification_reply_send),
        &NSString::from_str(&strings.notification_reply_placeholder),
    );
    let reply_open = action(
        ACTION_REPLY_OPEN,
        &strings.notification_reply,
        UNNotificationActionOptions::Foreground,
    );
    let quick = || {
        [
            action(
                ACTION_ARCHIVE,
                &strings.notification_archive,
                UNNotificationActionOptions::empty(),
            ),
            action(
                ACTION_READ,
                &strings.notification_read,
                UNNotificationActionOptions::empty(),
            ),
            action(
                ACTION_TRASH,
                &strings.notification_trash,
                UNNotificationActionOptions::Destructive,
            ),
        ]
    };
    let category = |id: &str, actions: &[Retained<UNNotificationAction>]| {
        UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
            &NSString::from_str(id),
            &NSArray::from_retained_slice(actions),
            &NSArray::from_retained_slice(&[]),
            UNNotificationCategoryOptions::empty(),
        )
    };

    let [done, read, trash] = quick();
    let with_reply = category(CATEGORY_MAIL, &[reply.into_super(), done, read, trash]);
    let [done, read, trash] = quick();
    let with_composer = category(CATEGORY_MAIL_COMPOSER, &[reply_open, done, read, trash]);
    let [done, read, trash] = quick();
    let without_reply = category(CATEGORY_MAIL_NO_REPLY, &[done, read, trash]);
    let copy_otp = action(
        ACTION_COPY_OTP,
        &strings.notification_copy_code,
        UNNotificationActionOptions::empty(),
    );
    let [done, read, trash] = quick();
    let with_otp = category(CATEGORY_MAIL_OTP, &[copy_otp, done, read, trash]);
    [with_reply, with_composer, without_reply, with_otp]
}

/// Outcome of one native delivery attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeDelivery {
    /// The system accepted the request.
    Delivered,
    /// Not a bundled `.app`, so the framework is unavailable.
    NotBundled,
    /// Bundled, but the delegate could not be installed (unsigned bundle).
    Unavailable,
    /// The user refused notification permission. The plugin fallback would be
    /// refused by the same TCC entry, so the caller should not try it.
    PermissionDenied,
}

/// UserNotifications stores category labels at registration time. Registering
/// the same identifier again replaces them for subsequently displayed alerts.
pub fn refresh_category() {
    if !is_bundled() || !READY.load(Ordering::Acquire) {
        return;
    }
    UNUserNotificationCenter::currentNotificationCenter().setNotificationCategories(&categories());
}

fn native_unavailable() -> Option<NativeDelivery> {
    if !is_bundled() {
        return Some(NativeDelivery::NotBundled);
    }
    if !READY.load(Ordering::Acquire) {
        return Some(NativeDelivery::Unavailable);
    }
    None
}

fn submission_outcome(error: Option<&NSError>) -> Result<NativeDelivery, String> {
    let Some(error) = error else {
        return Ok(NativeDelivery::Delivered);
    };
    // SAFETY: the framework exports this constant for the life of the process.
    let permission_denied = unsafe { UNErrorDomain }
        .is_some_and(|domain| *error.domain() == *domain)
        && error.code() == UNErrorCode::NotificationsNotAllowed.0;
    if permission_denied {
        Ok(NativeDelivery::PermissionDenied)
    } else {
        Err(format!(
            "macOS rejected the notification: {}",
            error.localizedDescription()
        ))
    }
}

#[cfg(test)]
#[test]
fn native_completion_distinguishes_acceptance_from_permission_and_dispatch_errors() {
    assert_eq!(submission_outcome(None), Ok(NativeDelivery::Delivered));
    // SAFETY: the framework owns the error domain, and no user info is passed.
    let denied = unsafe {
        NSError::errorWithDomain_code_userInfo(
            UNErrorDomain.unwrap(),
            UNErrorCode::NotificationsNotAllowed.0,
            None,
        )
    };
    assert_eq!(
        submission_outcome(Some(&denied)),
        Ok(NativeDelivery::PermissionDenied)
    );
    // Same code in another domain is an ordinary error.
    let failed = unsafe {
        NSError::errorWithDomain_code_userInfo(
            &NSString::from_str("test"),
            UNErrorCode::NotificationsNotAllowed.0,
            None,
        )
    };
    assert!(submission_outcome(Some(&failed)).is_err());
}

/// Whether the system currently lets this app post; `None` when it cannot say.
/// Not answered yet counts as no: nothing is shown until it is.
pub async fn notifications_allowed() -> Option<bool> {
    if native_unavailable().is_some() {
        return None;
    }
    let receiver = {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let sender = std::sync::Mutex::new(Some(sender));
        let settings = RcBlock::new(
            move |settings: std::ptr::NonNull<objc2_user_notifications::UNNotificationSettings>| {
                // SAFETY: the framework keeps the settings alive during this callback.
                let status = unsafe { settings.as_ref() }.authorizationStatus();
                let allowed = !matches!(
                    status,
                    UNAuthorizationStatus::Denied | UNAuthorizationStatus::NotDetermined
                );
                if let Some(sender) = sender
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    let _ = sender.send(allowed);
                }
            },
        );
        UNUserNotificationCenter::currentNotificationCenter()
            .getNotificationSettingsWithCompletionHandler(&settings);
        receiver
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), receiver)
        .await
        .ok()?
        .ok()
}

/// Query live authorization, then wait for the system to accept the request.
/// The callbacks retain the Objective-C objects. Only the result crosses await.
fn submit(
    request: Retained<UNNotificationRequest>,
) -> impl std::future::Future<Output = Result<NativeDelivery, String>> {
    use std::sync::{Arc, Mutex};
    let (sender, result) = tokio::sync::oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(sender)));
    let finish = move |outcome| {
        if let Some(sender) = sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = sender.send(outcome);
        }
    };
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let delivery_center = center.clone();
    let settings = RcBlock::new(
        move |settings: std::ptr::NonNull<objc2_user_notifications::UNNotificationSettings>| {
            // SAFETY: the framework keeps the settings alive during this callback.
            match unsafe { settings.as_ref() }.authorizationStatus() {
                // Without permission this delivery is suppressed. Retrying would show
                // stale mail after the user eventually answers the system prompt.
                UNAuthorizationStatus::Denied | UNAuthorizationStatus::NotDetermined => {
                    finish(Ok(NativeDelivery::PermissionDenied));
                }
                _ => {
                    let finish = finish.clone();
                    let completion = RcBlock::new(move |error: *mut NSError| {
                        // SAFETY: the framework owns a non-null error during the callback.
                        finish(submission_outcome(unsafe { error.as_ref() }));
                    });
                    delivery_center
                        .addNotificationRequest_withCompletionHandler(&request, Some(&completion));
                }
            }
        },
    );
    center.getNotificationSettingsWithCompletionHandler(&settings);
    async move {
        tokio::time::timeout(std::time::Duration::from_secs(10), result)
            .await
            .map_err(|_| "macOS notification request timed out".to_string())?
            .map_err(|_| "macOS notification callback was dropped".to_string())?
    }
}

/// Summary identifier: a new summary replaces the one on screen.
const SUMMARY_IDENTIFIER: &str = "satchel-mail-summary";

/// The banner that stands in for the mails of a burst.
pub async fn deliver_summary(title: &str, sound: bool) -> Result<NativeDelivery, String> {
    if let Some(unavailable) = native_unavailable() {
        return Ok(unavailable);
    }
    let completion = {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        if sound {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(SUMMARY_IDENTIFIER),
            &content,
            None,
        );
        submit(request)
    };
    completion.await
}

/// Deliver a mail notification carrying `thread_id`, stacked with the other
/// mail of `account_id`.
pub async fn deliver(
    event_id: &str,
    title: &str,
    body: &str,
    thread_id: &str,
    account_id: &str,
    account_label: &str,
    sound: bool,
    reply: BannerReply,
    reply_target: Option<&str>,
    otp_code: Option<&str>,
) -> Result<NativeDelivery, String> {
    if let Some(unavailable) = native_unavailable() {
        return Ok(unavailable);
    }

    let completion = {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        content.setCategoryIdentifier(&NSString::from_str(if otp_code.is_some() {
            CATEGORY_MAIL_OTP
        } else {
            match reply {
                BannerReply::Direct
                | BannerReply::DirectChat
                | BannerReply::DirectEncryptedChat => CATEGORY_MAIL,
                BannerReply::Composer | BannerReply::ChatComposer => CATEGORY_MAIL_COMPOSER,
                BannerReply::Unavailable => CATEGORY_MAIL_NO_REPLY,
            }
        }));
        // One stack per account, as on Android; per-thread stacks flood the notification centre.
        content.setThreadIdentifier(&NSString::from_str(&format!("account:{account_id}")));
        if !account_label.is_empty() {
            content.setSubtitle(&NSString::from_str(account_label));
        }
        if sound {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }

        let mut keys = vec![
            NSString::from_str(USER_INFO_THREAD_ID),
            NSString::from_str(USER_INFO_MESSAGE_ID),
            NSString::from_str(USER_INFO_ACCOUNT_ID),
        ];
        let mut values = vec![
            NSString::from_str(thread_id),
            NSString::from_str(event_id),
            NSString::from_str(account_id),
        ];
        if let Some(target) = reply_target {
            keys.push(NSString::from_str(USER_INFO_REPLY_TARGET));
            values.push(NSString::from_str(target));
        }
        if reply.is_chat() {
            keys.push(NSString::from_str(USER_INFO_REPLY_CHAT));
            values.push(NSString::from_str("1"));
        }
        if reply == BannerReply::DirectEncryptedChat {
            keys.push(NSString::from_str(USER_INFO_REPLY_ENCRYPTED));
            values.push(NSString::from_str("1"));
        }
        if let Some(code) = otp_code {
            keys.push(NSString::from_str(USER_INFO_OTP_CODE));
            values.push(NSString::from_str(code));
        }
        let keys: Vec<&NSString> = keys.iter().map(|key| &**key).collect();
        let values: Vec<&NSString> = values.iter().map(|value| &**value).collect();
        let user_info: Retained<NSDictionary> = unsafe {
            Retained::cast_unchecked(NSDictionary::from_slices::<NSString>(&keys, &values))
        };
        // SAFETY: the dictionary holds only property-list types, as the framework
        // requires for `userInfo`.
        unsafe { content.setUserInfo(&user_info) };

        // Each mail has its own ID. Retrying the same outbox event replaces its banner.
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&format!("{REQUEST_ID_PREFIX}{event_id}")),
            &content,
            None,
        );
        submit(request)
    };
    completion.await
}

/// Deliver a calendar reminder. Its `userInfo` names the event (the id of an
/// occurrence already carries the occurrence) and the delegate opens it on click.
/// `notification_id` is stable per reminder, so a retry replaces the banner.
pub async fn deliver_calendar_reminder(
    notification_id: i32,
    title: &str,
    body: &str,
    event_id: &str,
    occurrence: &str,
) -> Result<NativeDelivery, String> {
    if let Some(unavailable) = native_unavailable() {
        return Ok(unavailable);
    }
    let completion = {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        content.setCategoryIdentifier(&NSString::from_str(CATEGORY_CALENDAR));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        let keys = [
            &*NSString::from_str(USER_INFO_CALENDAR_EVENT),
            &*NSString::from_str(USER_INFO_CALENDAR_OCCURRENCE),
        ];
        let values = [
            &*NSString::from_str(event_id),
            &*NSString::from_str(occurrence),
        ];
        let user_info: Retained<NSDictionary> = unsafe {
            Retained::cast_unchecked(NSDictionary::from_slices::<NSString>(&keys, &values))
        };
        // SAFETY: the dictionary holds only property-list types, as the framework
        // requires for `userInfo`.
        unsafe { content.setUserInfo(&user_info) };
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&format!("satchel-calendar:{notification_id}")),
            &content,
            None,
        );
        submit(request)
    };
    completion.await
}

/// List the platform requests we can reconcile by message ID. Generic app
/// alerts and the non-message burst summary deliberately do not share this prefix.
pub async fn active_mail_event_ids() -> Vec<String> {
    if !is_bundled() {
        return Vec::new();
    }
    let receiver = {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let sender = std::sync::Mutex::new(Some(sender));
        let completion = RcBlock::new(
            move |notifications: std::ptr::NonNull<NSArray<UNNotification>>| {
                // SAFETY: UserNotifications owns the array until the callback returns.
                let notifications = unsafe { notifications.as_ref() };
                let ids = (0..notifications.count())
                    .filter_map(|index| {
                        let identifier = notifications.objectAtIndex(index).request().identifier();
                        identifier
                            .to_string()
                            .strip_prefix("satchel-mail:")
                            .map(str::to_string)
                    })
                    .collect();
                if let Some(sender) = sender
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    let _ = sender.send(ids);
                }
            },
        );
        UNUserNotificationCenter::currentNotificationCenter()
            .getDeliveredNotificationsWithCompletionHandler(&completion);
        receiver
    };
    receiver.await.unwrap_or_default()
}

pub fn dismiss_mail_events(event_ids: &[String]) {
    if !is_bundled() || event_ids.is_empty() {
        return;
    }
    let identifiers: Vec<_> = event_ids
        .iter()
        .map(|id| NSString::from_str(&format!("satchel-mail:{id}")))
        .collect();
    let identifiers = NSArray::from_retained_slice(&identifiers);
    let center = UNUserNotificationCenter::currentNotificationCenter();
    center.removeDeliveredNotificationsWithIdentifiers(&identifiers);
    center.removePendingNotificationRequestsWithIdentifiers(&identifiers);
}

/// Remove every delivered mail notification belonging to one of the threads.
pub fn dismiss_threads(thread_ids: Vec<String>) {
    if !is_bundled() || thread_ids.is_empty() {
        return;
    }
    let wanted = std::collections::HashSet::<String>::from_iter(thread_ids);
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let completion = RcBlock::new(
        move |notifications: std::ptr::NonNull<NSArray<UNNotification>>| {
            // SAFETY: UserNotifications owns the array for the duration of this
            // completion callback.
            let notifications = unsafe { notifications.as_ref() };
            let mut identifiers = Vec::new();
            for index in 0..notifications.count() {
                let notification = notifications.objectAtIndex(index);
                let request = notification.request();
                let user_info = request.content().userInfo();
                let key = NSString::from_str(USER_INFO_THREAD_ID);
                let thread_id = user_info
                    .objectForKey(&key)
                    .and_then(|value| value.downcast::<NSString>().ok())
                    .map(|value| value.to_string());
                if thread_id.is_some_and(|thread_id| wanted.contains(&thread_id)) {
                    identifiers.push(request.identifier());
                }
            }
            if !identifiers.is_empty() {
                UNUserNotificationCenter::currentNotificationCenter()
                    .removeDeliveredNotificationsWithIdentifiers(&NSArray::from_retained_slice(
                        &identifiers,
                    ));
            }
        },
    );
    center.getDeliveredNotificationsWithCompletionHandler(&completion);
}

/// Route a click or quick action to the app.
fn handle_response(response: &UNNotificationResponse) {
    let Some(app) = APP.get() else {
        return;
    };

    let user_info = response.notification().request().content().userInfo();
    let info_string = |name: &str| {
        user_info
            .objectForKey(&NSString::from_str(name))
            .and_then(|value| value.downcast::<NSString>().ok())
            .map(|value| value.to_string())
    };
    // SAFETY: reading framework string constants.
    let default_action =
        unsafe { objc2_user_notifications::UNNotificationDefaultActionIdentifier.to_string() };
    if let Some(event_id) = info_string(USER_INFO_CALENDAR_EVENT).filter(|id| !id.is_empty()) {
        if response.actionIdentifier().to_string() == default_action {
            crate::commands::tray::show_main(app);
            let starts_at = info_string(USER_INFO_CALENDAR_OCCURRENCE).filter(|at| !at.is_empty());
            crate::commands::notification_navigation::focus_calendar_event(
                app, event_id, starts_at,
            );
        }
        return;
    }
    let thread_id = info_string(USER_INFO_THREAD_ID);
    let Some(thread_id) = thread_id.filter(|id| !id.is_empty()) else {
        return;
    };

    let text_of = |key: &str| {
        user_info
            .objectForKey(&NSString::from_str(key))
            .and_then(|value| value.downcast::<NSString>().ok())
            .map(|value| value.to_string())
            .filter(|value| !value.is_empty())
    };
    // Banners from before the upgrade carry no message id; their request
    // identifier is `satchel-mail:<message id>`. When both exist they must
    // agree, or the banner was tampered with or mixed up.
    let from_request = response
        .notification()
        .request()
        .identifier()
        .to_string()
        .strip_prefix(REQUEST_ID_PREFIX)
        .map(str::to_string);
    let message_id = match (text_of(USER_INFO_MESSAGE_ID), from_request) {
        (Some(info), Some(request)) if info != request => None,
        (Some(info), _) => Some(info),
        (None, request) => request,
    };
    let account_id = text_of(USER_INFO_ACCOUNT_ID);
    let reply_target = text_of(USER_INFO_REPLY_TARGET);
    let reply_text = response
        .downcast_ref::<UNTextInputNotificationResponse>()
        .map(|typed| typed.userText().to_string());

    let action = response.actionIdentifier().to_string();

    match action.as_str() {
        ACTION_COPY_OTP => {
            if let Some(code) = text_of(USER_INFO_OTP_CODE) {
                run_copy_otp(app.clone(), thread_id, code);
            }
        }
        ACTION_ARCHIVE => run_thread_action(app.clone(), thread_id, ThreadAction::Archive),
        ACTION_TRASH => run_thread_action(app.clone(), thread_id, ThreadAction::Trash),
        ACTION_READ => run_thread_action(app.clone(), thread_id, ThreadAction::MarkRead),
        ACTION_REPLY => {
            if let (Some(message_id), Some(text)) = (message_id, reply_text) {
                let binding = ReplyBinding {
                    message_id,
                    thread_id,
                    account_id,
                    target: reply_target,
                    chat: text_of(USER_INFO_REPLY_CHAT).is_some(),
                    encrypted: text_of(USER_INFO_REPLY_ENCRYPTED).is_some(),
                };
                run_quick_reply(app.clone(), binding, text);
            }
        }
        ACTION_REPLY_OPEN => match message_id {
            Some(message_id) => run_open_reply(
                app.clone(),
                ReplyBinding {
                    message_id,
                    thread_id,
                    account_id,
                    target: None,
                    chat: text_of(USER_INFO_REPLY_CHAT).is_some(),
                    encrypted: false,
                },
            ),
            // No verifiable message: the click is a plain open.
            None => {
                crate::commands::tray::show_main(app);
                crate::commands::notification_navigation::focus_thread(app, thread_id);
            }
        },
        other if other == default_action => {
            crate::commands::tray::show_main(app);
            crate::commands::notification_navigation::focus_thread(app, thread_id);
        }
        // Dismissal and unknown identifiers are not actions.
        _ => {}
    }
}

#[derive(Clone, Copy)]
enum ThreadAction {
    Archive,
    Trash,
    MarkRead,
}

/// Copy the one-time code to the clipboard without stealing focus, and archive
/// the thread when `otp_archive_on_copy` is enabled.
fn run_copy_otp(app: AppHandle, thread_id: String, code: String) {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    if let Err(err) = app.clipboard().write_text(code) {
        tracing::error!(target: "notify", "copy OTP quick action failed: {err}");
        let strings = crate::commands::ui_strings::current();
        crate::commands::notifications::show_notification(
            &app,
            &strings.notification_action_failed_title,
            &strings
                .notification_action_not_applied_message
                .replace("{action}", &strings.notification_copy_code),
        );
        return;
    }
    dismiss_threads(vec![thread_id.clone()]);
    tauri::async_runtime::spawn(async move {
        let pool = app.state::<sqlx::SqlitePool>();
        let prefs = crate::commands::notifications::load_preferences(pool.inner()).await;
        if prefs.otp_archive_on_copy {
            run_thread_action(app, thread_id, ThreadAction::Archive);
        }
    });
}

/// Apply a quick action without bringing the window forward.
///
/// The frontend learns about it through `thread:updated`, which the stores
/// already listen for — the notification path must not become a second way of
/// mutating threads that the UI does not hear about.
fn run_thread_action(app: AppHandle, thread_id: String, action: ThreadAction) {
    tauri::async_runtime::spawn(async move {
        use crate::commands::threads::{
            archive_threads_inner, committed_changes, set_threads_read, trash_threads,
            ThreadIdsInput, UpdateThreadsReadInput,
        };

        let pool = app.state::<sqlx::SqlitePool>();
        let state = app.state::<crate::AppState>();
        let ids = vec![thread_id.clone()];

        let result = match action {
            ThreadAction::Archive => {
                archive_threads_inner(&pool, &state, ThreadIdsInput { thread_ids: ids })
                    .await
                    .map(|outcome| committed_changes(&outcome.committed))
            }
            ThreadAction::Trash => trash_threads(pool, state, ThreadIdsInput { thread_ids: ids })
                .await
                .map(|receipt| committed_changes(&receipt.committed)),
            ThreadAction::MarkRead => set_threads_read(
                pool,
                state,
                UpdateThreadsReadInput {
                    thread_ids: ids,
                    is_read: true,
                },
            )
            .await
            .map(|()| Vec::new()),
        };

        match result {
            Ok(changes) => {
                dismiss_threads(vec![thread_id.clone()]);
                // Through the bus so webhooks and plugins hear it, with the
                // state the operation committed. A read mark has no state.
                let event = if changes.is_empty() {
                    crate::events::bus::AppEvent::ThreadsUpdated(vec![thread_id.clone()])
                } else {
                    crate::events::bus::AppEvent::ThreadsChanged(changes)
                };
                app.state::<crate::AppState>().events.publish(event);
            }
            Err(err) => {
                tracing::error!(target: "notify", "quick action failed: {err}");
                // macOS removed the banner on the click; without this the
                // failure looks exactly like success.
                let strings = crate::commands::ui_strings::current();
                let label = match action {
                    ThreadAction::Archive => strings.notification_archive,
                    ThreadAction::Trash => strings.notification_trash,
                    ThreadAction::MarkRead => strings.notification_read,
                };
                crate::commands::notifications::show_notification(
                    &app,
                    &strings.notification_action_failed_title,
                    &strings
                        .notification_action_not_applied_message
                        .replace("{action}", &label),
                );
            }
        }
    });
}

/// Queue the typed reply through the outbox (undo window applies), or save it
/// as a draft when it cannot go out. Never sends directly, and the text never
/// leaves this process as an event.
fn run_quick_reply(app: AppHandle, binding: ReplyBinding, text: String) {
    tauri::async_runtime::spawn(async move {
        use crate::commands::notification_reply::ReplyOutcome;

        let pool = app.state::<sqlx::SqlitePool>();
        let state = app.state::<crate::AppState>();
        let strings = crate::commands::ui_strings::current();
        let failed = |label: &str| {
            // macOS removed the banner on the click; without this the failure
            // looks exactly like success.
            crate::commands::notifications::show_notification(
                &app,
                &strings.notification_action_failed_title,
                &strings
                    .notification_action_not_applied_message
                    .replace("{action}", label),
            );
        };
        match deliver_reply(&app, &pool, &state, &binding, &text).await {
            Ok(ReplyOutcome::Queued { thread_id }) => {
                // The reply is already queued: a read-state failure is its own
                // report and must not clear banners that still need attention.
                let marked = crate::commands::threads::set_threads_read(
                    pool,
                    state,
                    crate::commands::threads::UpdateThreadsReadInput {
                        thread_ids: vec![thread_id.clone()],
                        is_read: true,
                    },
                )
                .await;
                match marked {
                    Ok(()) => dismiss_threads(vec![thread_id.clone()]),
                    Err(err) => {
                        tracing::warn!(target: "notify", "quick reply: mark read failed: {err}");
                        failed(&strings.notification_read);
                    }
                }
                let _ = app.emit(
                    "thread:updated",
                    serde_json::json!({ "thread_id": thread_id }),
                );
            }
            Ok(ReplyOutcome::InOutbox { thread_id }) => {
                // The send was enqueued and failed; the Outbox item is the copy.
                crate::commands::notifications::show_notification(
                    &app,
                    &strings.notification_reply_outbox_title,
                    &strings.notification_reply_outbox_message,
                );
                dismiss_threads(vec![thread_id]);
            }
            Ok(ReplyOutcome::DeliveryUnknown { thread_id }) => {
                crate::commands::notifications::show_notification(
                    &app,
                    &strings.notification_reply_unknown_title,
                    &strings.notification_reply_unknown_message,
                );
                dismiss_threads(vec![thread_id]);
            }
            Ok(ReplyOutcome::SavedAsDraft { thread_id, chat }) => {
                // Nothing was sent; say where the text is, since the banner is
                // already gone.
                crate::commands::notifications::show_notification(
                    &app,
                    &strings.notification_reply_draft_title,
                    if chat {
                        &strings.notification_reply_chat_draft_message
                    } else {
                        &strings.notification_reply_draft_message
                    },
                );
                dismiss_threads(vec![thread_id]);
            }
            Err(err) => {
                tracing::error!(target: "notify", "quick reply failed: {err}");
                failed(&strings.notification_reply);
            }
        }
    });
}

/// The composer Reply button: bring the app forward on the reply composer, or
/// on the conversation itself for a chat, which has its own composer. No text
/// is involved.
fn run_open_reply(app: AppHandle, binding: ReplyBinding) {
    tauri::async_runtime::spawn(async move {
        let pool = app.state::<sqlx::SqlitePool>();
        let target = crate::commands::notification_reply::reply_target(&pool, &binding).await;
        crate::commands::tray::show_main(&app);
        crate::commands::notification_navigation::focus_target(&app, target);
    });
}
