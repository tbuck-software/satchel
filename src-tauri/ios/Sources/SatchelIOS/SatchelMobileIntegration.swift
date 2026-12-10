import Foundation
import Tauri
import UIKit
import UserNotifications
import WebKit

@_silgen_name("satchel_mobile_event")
private func satchel_mobile_event(_ json: UnsafePointer<CChar>)

private let routeGate = SatchelRouteGate(store: SatchelRouteGate.replyStore, emit: SatchelMobileIntegration.emit)

private final class SatchelMobileIntegration: NSObject, UNUserNotificationCenterDelegate {
    static let shared = SatchelMobileIntegration()
    private var previous: UNUserNotificationCenterDelegate?

    func install() {
        let center = UNUserNotificationCenter.current()
        guard center.delegate !== self else { return }
        previous = center.delegate
        center.delegate = self
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        let request = notification.request
        if request.content.categoryIdentifier == SatchelCalendarNotification.category {
            if #available(iOS 14.0, *) {
                completionHandler([.banner, .list, .sound])
            } else {
                completionHandler([.alert, .sound])
            }
            return
        }
        if Self.managedEventId(request) != nil {
            // The old plugin force-unwraps an in-memory map entry when
            // presenting; these requests never belonged to that plugin.
            var options: UNNotificationPresentationOptions
            if #available(iOS 14.0, *) {
                options = [.banner, .list]
            } else {
                options = [.alert]
            }
            if SatchelManagedMailNotification.wantsSound(userInfo: request.content.userInfo) {
                options.insert(.sound)
            }
            completionHandler(options)
            return
        }
        // Keep the original delegate's behavior for all other requests.
        if let previous, previous.responds(to: #selector(userNotificationCenter(_:willPresent:withCompletionHandler:))) {
            previous.userNotificationCenter?(center, willPresent: notification, withCompletionHandler: completionHandler)
        } else {
            completionHandler([])
        }
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let request = response.notification.request
        let actionId = response.actionIdentifier == UNNotificationDefaultActionIdentifier
            ? "tap" : response.actionIdentifier
        if request.content.categoryIdentifier == SatchelCalendarNotification.category {
            if actionId == "tap", let route = SatchelCalendarNotification.tapRoute(
                category: request.content.categoryIdentifier, userInfo: request.content.userInfo
            ) {
                Self.emit(route)
            }
            completionHandler()
            return
        }
        if !(request.trigger is UNPushNotificationTrigger),
           SatchelManagedMailNotification.isMailCategory(request.content.categoryIdentifier),
           actionId == SatchelManagedMailNotification.copyOtpAction {
            if let otp = SatchelManagedMailNotification.otpCode(userInfo: request.content.userInfo) {
                UIPasteboard.general.setItems(
                    [[UIPasteboard.typeAutomatic: otp]],
                    options: [
                        .localOnly: true,
                        .expirationDate: Date().addingTimeInterval(120),
                    ]
                )
            }
            if SatchelManagedMailNotification.otpArchiveOnCopy(userInfo: request.content.userInfo),
               case .route(let archiveRoute) = SatchelNotificationResponse.decode(
                   category: request.content.categoryIdentifier,
                   userInfo: request.content.userInfo,
                   actionId: "satchel.archive"
               ) {
                routeGate.queue(archiveRoute, completion: completionHandler)
            } else {
                completionHandler()
            }
            return
        }
        let result = request.trigger is UNPushNotificationTrigger
            ? SatchelNotificationResponse.unrelated
            : SatchelNotificationResponse.decode(
                category: request.content.categoryIdentifier,
                userInfo: request.content.userInfo,
                actionId: actionId,
                inputValue: (response as? UNTextInputNotificationResponse)?.userText
            )
        switch result {
        case .route(let route):
            // Do not forward mail responses to plugin 2.3.3: it omits extra and
            // force-unwraps a process-local record that is absent on cold launch.
            // Background actions finish only after the frontend acknowledges
            // handling them, including when a cold WebView first has to load.
            routeGate.queue(route, completion: completionHandler)
        case .ignored:
            completionHandler()
        case .unrelated:
            if let previous, previous.responds(to: #selector(userNotificationCenter(_:didReceive:withCompletionHandler:))) {
                previous.userNotificationCenter?(center, didReceive: response, withCompletionHandler: completionHandler)
            } else {
                completionHandler()
            }
        }
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, openSettingsFor notification: UNNotification?) {
        previous?.userNotificationCenter?(center, openSettingsFor: notification)
    }

    static func managedEventId(_ request: UNNotificationRequest) -> String? {
        guard !(request.trigger is UNPushNotificationTrigger) else { return nil }
        return SatchelManagedMailNotification.eventId(
            identifier: request.identifier,
            category: request.content.categoryIdentifier,
            userInfo: request.content.userInfo
        )
    }

    static func emit(_ value: [String: Any]) {
        guard JSONSerialization.isValidJSONObject(value),
              let data = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]),
              let json = String(data: data, encoding: .utf8) else { return }
        json.withCString { satchel_mobile_event($0) }
    }
}

private struct ShowMailNotificationArgs: Decodable {
    let eventId: String
    let threadId: String?
    let accountId: String
    let accountLabel: String
    let sender: String
    let subject: String
    let preview: String?
    let sound: Bool?
    let otpCode: String?
    let otpArchiveOnCopy: Bool?
}

private struct MailNotificationOutcome: Encodable {
    let shown: Bool
    var reason: String? = nil

    static let permissionDenied = Self(shown: false, reason: "permission_denied")
}

private struct CalendarReminderArgs: Decodable {
    let id: String
    let title: String
    let body: String
    let eventId: String
    let startsAt: String
    let fireAtMs: Double?

    var identifier: String { SatchelCalendarNotification.identifier(for: id) }

    func request(trigger: UNNotificationTrigger?) -> UNNotificationRequest {
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.categoryIdentifier = SatchelCalendarNotification.category
        content.sound = .default
        content.userInfo = SatchelCalendarNotification.userInfo(eventId: eventId, startsAt: startsAt)
        return UNNotificationRequest(identifier: identifier, content: content, trigger: trigger)
    }
}

private struct CalendarReminderPlanArgs: Decodable {
    let reminders: [CalendarReminderArgs]
    let keep: [String]
}

private struct ScheduleOutcome: Encodable {
    /// Ids the system holds or has shown; the app posts the rest itself.
    let accepted: [String]
}

private struct PermissionAnswer: Encodable {
    let state: String
}

private struct ActiveMailNotifications: Encodable {
    let eventIds: [String]
}

private struct MailEventIds: Decodable {
    let eventIds: [String]
}

private struct MailThreadIds: Decodable {
    let threadIds: [String]
}

/// Registered synchronously after tauri-plugin-notification, before the event
/// loop can deliver a cold-launch response. Installing at main() is too early:
/// NotificationManager.init replaces the center's delegate during plugin setup.
private final class SatchelMailNotificationsPlugin: Plugin {
    override init() {
        super.init()
        SatchelMobileIntegration.shared.install()
    }

    /// An edge swipe steps back through the web history, where sheets and screens live.
    override func load(webview: WKWebView) {
        webview.allowsBackForwardNavigationGestures = true
    }

    @objc func showMailNotification(_ invoke: Invoke) {
        do {
            let args = try invoke.parseArgs(ShowMailNotificationArgs.self)
            guard let identifier = SatchelManagedMailNotification.identifier(for: args.eventId),
                  SatchelManagedMailNotification.bounded(args.accountId) == args.accountId else {
                invoke.reject("Invalid mail notification identity")
                return
            }
            let center = UNUserNotificationCenter.current()
            center.getNotificationSettings { settings in
                // The settings UI owns the permission prompt. Delivery only
                // observes the current system settings and never requests it.
                guard Self.allowsMailNotification(settings) else {
                    invoke.resolve(MailNotificationOutcome.permissionDenied)
                    return
                }

                let sound = args.sound ?? true
                let content = UNMutableNotificationContent()
                content.title = args.sender
                content.body = [args.subject, args.preview ?? ""].filter { !$0.isEmpty }.joined(separator: "\n")
                let hasOtp = SatchelManagedMailNotification.bounded(args.otpCode) != nil
                content.categoryIdentifier = hasOtp
                    ? SatchelManagedMailNotification.otpCategory
                    : SatchelManagedMailNotification.category
                content.threadIdentifier = "satchel-mail-account:" + args.accountId
                content.summaryArgument = args.accountLabel
                content.sound = sound ? .default : nil
                content.userInfo = SatchelManagedMailNotification.userInfo(
                    eventId: args.eventId,
                    threadId: args.threadId,
                    accountId: args.accountId,
                    sound: sound,
                    otpCode: args.otpCode,
                    otpArchiveOnCopy: args.otpArchiveOnCopy ?? true
                )
                let request = UNNotificationRequest(identifier: identifier, content: content, trigger: nil)
                center.add(request) { error in
                    if let error {
                        let nativeError = error as NSError
                        if nativeError.domain == UNErrorDomain && nativeError.code == UNError.Code.notificationsNotAllowed.rawValue {
                            invoke.resolve(MailNotificationOutcome.permissionDenied)
                        } else {
                            invoke.reject("Unable to post mail notification: \(error.localizedDescription)")
                        }
                    } else {
                        invoke.resolve(MailNotificationOutcome(shown: true))
                    }
                }
            }
        } catch {
            invoke.reject("Invalid mail notification arguments")
        }
    }

    @objc func showCalendarReminder(_ invoke: Invoke) {
        do {
            let args = try invoke.parseArgs(CalendarReminderArgs.self)
            let center = UNUserNotificationCenter.current()
            center.getNotificationSettings { settings in
                guard Self.allowsMailNotification(settings) else {
                    invoke.resolve(MailNotificationOutcome.permissionDenied)
                    return
                }
                center.add(args.request(trigger: nil)) { error in
                    if let error {
                        invoke.reject("Unable to post calendar reminder: \(error.localizedDescription)")
                    } else {
                        invoke.resolve(MailNotificationOutcome(shown: true))
                    }
                }
            }
        } catch {
            invoke.reject("Invalid calendar reminder arguments")
        }
    }

    /// Schedule these, leave the late ones named in `keep` and drop the rest.
    @objc func scheduleCalendarReminders(_ invoke: Invoke) {
        do {
            let args = try invoke.parseArgs(CalendarReminderPlanArgs.self)
            let center = UNUserNotificationCenter.current()
            center.getNotificationSettings { settings in
                let allowed = Self.allowsMailNotification(settings)
                center.getPendingNotificationRequests { pending in
                    center.getDeliveredNotifications { delivered in
                        Self.replaceCalendarReminders(
                            allowed ? args.reminders : [],
                            keep: allowed ? args.keep : [],
                            pending: pending.map { $0.identifier },
                            delivered: delivered.map { $0.request.identifier }
                        ) { accepted in
                            invoke.resolve(ScheduleOutcome(accepted: accepted))
                        }
                    }
                }
            }
        } catch {
            invoke.reject("Invalid calendar reminder plan")
        }
    }

    private static func replaceCalendarReminders(
        _ wanted: [CalendarReminderArgs], keep: [String], pending: [String], delivered: [String],
        done: @escaping ([String]) -> Void
    ) {
        let center = UNUserNotificationCenter.current()
        let timed = wanted.map { reminder in
            (reminder: reminder, fireAt: Date(timeIntervalSince1970: (reminder.fireAtMs ?? 0) / 1000))
        }
        let replacement = SatchelCalendarNotification.replacement(
            pending: pending, delivered: delivered,
            wanted: timed.map { ($0.reminder.identifier, $0.fireAt) },
            keep: Set(keep.map { SatchelCalendarNotification.identifier(for: $0) }),
            now: Date()
        )
        center.removePendingNotificationRequests(withIdentifiers: replacement.cancel)
        let group = DispatchGroup()
        let lock = NSLock()
        var accepted = replacement.held
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(secondsFromGMT: 0)!
        let adding = Set(replacement.add)
        for entry in timed where adding.contains(entry.reminder.identifier) {
            var components = calendar.dateComponents(
                [.year, .month, .day, .hour, .minute, .second], from: entry.fireAt
            )
            components.timeZone = calendar.timeZone
            let trigger = UNCalendarNotificationTrigger(dateMatching: components, repeats: false)
            group.enter()
            center.add(entry.reminder.request(trigger: trigger)) { error in
                if error == nil {
                    lock.lock()
                    accepted.append(entry.reminder.identifier)
                    lock.unlock()
                }
                group.leave()
            }
        }
        group.notify(queue: .global()) {
            done(accepted.compactMap { SatchelCalendarNotification.id(from: $0) })
        }
    }

    @objc func notificationPermission(_ invoke: Invoke) {
        UNUserNotificationCenter.current().getNotificationSettings { settings in
            let state = settings.authorizationStatus == .notDetermined
                ? "prompt"
                : (Self.allowsMailNotification(settings) ? "granted" : "denied")
            invoke.resolve(PermissionAnswer(state: state))
        }
    }

    @objc func openNotificationSettings(_ invoke: Invoke) {
        DispatchQueue.main.async {
            var address = UIApplication.openSettingsURLString
            if #available(iOS 16.0, *) {
                address = UIApplication.openNotificationSettingsURLString
            }
            guard let url = URL(string: address) else {
                invoke.reject("Unable to open notification settings")
                return
            }
            UIApplication.shared.open(url, options: [:]) { opened in
                if opened {
                    invoke.resolve()
                } else {
                    invoke.reject("Unable to open notification settings")
                }
            }
        }
    }

    @objc func activeMailNotifications(_ invoke: Invoke) {
        UNUserNotificationCenter.current().getDeliveredNotifications { notifications in
            let eventIds = notifications.compactMap { SatchelMobileIntegration.managedEventId($0.request) }
            invoke.resolve(ActiveMailNotifications(eventIds: Set(eventIds).sorted()))
        }
    }

    @objc func dismissMailEvents(_ invoke: Invoke) {
        do {
            let args = try invoke.parseArgs(MailEventIds.self)
            let identifiers = Set(args.eventIds.compactMap { SatchelManagedMailNotification.identifier(for: $0) })
            Self.dismiss(Array(identifiers), from: UNUserNotificationCenter.current())
            invoke.resolve()
        } catch {
            invoke.reject("Invalid mail notification event IDs")
        }
    }

    @objc func dismissNotifications(_ invoke: Invoke) {
        do {
            let args = try invoke.parseArgs(MailThreadIds.self)
            let threadIds = Set(args.threadIds.compactMap { SatchelManagedMailNotification.bounded($0) })
            guard !threadIds.isEmpty else {
                invoke.resolve()
                return
            }

            func matchingIds(_ requests: [UNNotificationRequest]) -> [String] {
                requests.compactMap { request in
                    guard SatchelMobileIntegration.managedEventId(request) != nil,
                          let threadId = SatchelManagedMailNotification.threadId(userInfo: request.content.userInfo),
                          threadIds.contains(threadId) else { return nil }
                    return request.identifier
                }
            }

            let center = UNUserNotificationCenter.current()
            center.getPendingNotificationRequests { pending in
                center.getDeliveredNotifications { delivered in
                    let identifiers = Set(matchingIds(pending) + matchingIds(delivered.map { $0.request }))
                    Self.dismiss(Array(identifiers), from: center)
                    invoke.resolve()
                }
            }
        } catch {
            invoke.reject("Invalid mail notification thread IDs")
        }
    }

    private static func dismiss(_ identifiers: [String], from center: UNUserNotificationCenter) {
        guard !identifiers.isEmpty else { return }
        center.removePendingNotificationRequests(withIdentifiers: identifiers)
        center.removeDeliveredNotifications(withIdentifiers: identifiers)
    }

    private static func allowsMailNotification(_ settings: UNNotificationSettings) -> Bool {
        let status = settings.authorizationStatus
        if #available(iOS 14.0, *), status == .ephemeral { return true }
        if status == .provisional { return true }
        return status == .authorized && (
            settings.alertSetting == .enabled
                || settings.notificationCenterSetting == .enabled
                || settings.lockScreenSetting == .enabled
        )
    }
}

@_cdecl("init_plugin_satchel_mail_notifications")
public func initSatchelMailNotificationsPlugin() -> Plugin {
    SatchelMailNotificationsPlugin()
}

@_cdecl("satchel_mobile_frontend_ready")
public func satchel_mobile_frontend_ready(_ listenerId: UInt32, _ ready: Bool) -> UInt32 {
    if listenerId == 0 { return routeGate.beginListener() }
    routeGate.setListener(listenerId, ready: ready)
    return listenerId
}

@_cdecl("satchel_mobile_response_handled")
public func satchel_mobile_response_handled(_ responseId: UnsafePointer<CChar>) -> Bool {
    routeGate.acknowledge(String(cString: responseId))
}
