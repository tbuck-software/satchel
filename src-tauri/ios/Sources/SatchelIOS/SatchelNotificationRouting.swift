import Foundation

/// Identifies notifications owned by the native mail reconciler. The original
/// notification plugin used numeric identifiers and never wrote this metadata.
enum SatchelManagedMailNotification {
    static let category = "satchel.mail"
    private static let identifierPrefix = "satchel-mail:"

    static func identifier(for eventId: String) -> String? {
        guard bounded(eventId) == eventId else { return nil }
        return identifierPrefix + eventId
    }

    static func bounded(_ value: String?) -> String? {
        guard let value else { return nil }
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= 512,
              trimmed.rangeOfCharacter(from: .controlCharacters) == nil else { return nil }
        return trimmed
    }

    static func userInfo(eventId: String, threadId: String?, accountId: String, sound: Bool) -> [String: Any] {
        var info: [String: Any] = [
            "satchel": ["eventId": eventId, "accountId": accountId, "sound": sound],
        ]
        if let threadId = bounded(threadId) { info["__EXTRA__"] = ["threadId": threadId] }
        return info
    }

    static func eventId(identifier: String, category actualCategory: String, userInfo: [AnyHashable: Any]) -> String? {
        guard actualCategory == category,
              let managed = userInfo["satchel"] as? [String: Any],
              let eventId = managed["eventId"] as? String,
              self.identifier(for: eventId) == identifier else { return nil }
        return eventId
    }

    static func threadId(userInfo: [AnyHashable: Any]) -> String? {
        let extra = userInfo["__EXTRA__"] as? [String: Any]
        return bounded(extra?["threadId"] as? String)
    }

    static func wantsSound(userInfo: [AnyHashable: Any]) -> Bool {
        let managed = userInfo["satchel"] as? [String: Any]
        return managed?["sound"] as? Bool ?? false
    }
}

/// Calendar reminders: scheduled ahead, so everything a tap needs travels in
/// the request itself.
enum SatchelCalendarNotification {
    static let category = "satchel.calendar"
    private static let identifierPrefix = "satchel-calendar:"

    static func identifier(for id: String) -> String { identifierPrefix + id }

    static func id(from identifier: String) -> String? {
        identifier.hasPrefix(identifierPrefix) ? String(identifier.dropFirst(identifierPrefix.count)) : nil
    }

    static func userInfo(eventId: String, startsAt: String) -> [String: Any] {
        ["satchelCalendar": ["eventId": eventId, "startsAt": startsAt]]
    }

    /// The route of a tapped reminder, or nil for anything else.
    static func tapRoute(category actualCategory: String, userInfo: [AnyHashable: Any]) -> [String: Any]? {
        guard actualCategory == category,
              let calendar = userInfo["satchelCalendar"] as? [String: Any],
              let eventId = calendar["eventId"] as? String, !eventId.isEmpty else { return nil }
        var route: [String: Any] = ["type": "calendar-tap", "calendarEventId": eventId]
        if let startsAt = calendar["startsAt"] as? String { route["startsAt"] = startsAt }
        return route
    }

    struct Replacement: Equatable {
        var cancel: [String]
        var add: [String]
        /// Already pending or shown, so accepted without adding again.
        var held: [String]
    }

    /// `keep` names passed firings that still exist, so their late requests
    /// stay. A wanted one whose time passed unheld is neither added nor held:
    /// the app posts it itself.
    static func replacement(
        pending: [String], delivered: [String],
        wanted: [(identifier: String, fireAt: Date)], keep: Set<String>, now: Date
    ) -> Replacement {
        let names = Set(wanted.map { $0.identifier }).union(keep)
        let add = wanted.filter { $0.fireAt > now }.map { $0.identifier }
        let present = Set(pending).union(delivered)
        return Replacement(
            cancel: pending.filter { $0.hasPrefix(identifierPrefix) && !names.contains($0) },
            add: add,
            held: names.subtracting(add).intersection(present).sorted()
        )
    }
}

/// The notification plugin's iOS content stores `extra` under `__EXTRA__`,
/// but its actionPerformed event omits it. Decode the persisted content instead.
enum SatchelNotificationResponse {
    case unrelated
    case ignored
    case route([String: Any])

    static func decode(
        category: String,
        userInfo: [AnyHashable: Any],
        actionId: String,
        inputValue: String? = nil
    ) -> SatchelNotificationResponse {
        guard category == SatchelManagedMailNotification.category else { return .unrelated }
        let supported = ["tap", "satchel.read", "satchel.archive", "satchel.reply"]
        guard supported.contains(actionId) else { return .ignored }

        // Also accept the direct and payload dictionaries used by earlier builds.
        let extra = userInfo["__EXTRA__"] as? [String: Any]
        let payload = userInfo["payload"] as? [String: Any]
        let extraId = extra?["threadId"] ?? extra?["thread_id"]
        let directId = userInfo["threadId"] ?? userInfo["thread_id"]
        let payloadId = payload?["threadId"] ?? payload?["thread_id"]
        let threadId = extraId ?? directId ?? payloadId
        guard let threadId = threadId as? String,
              !threadId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            return .ignored
        }
        var route: [String: Any] = [
            "type": "notification-tap", "threadId": threadId, "actionId": actionId,
        ]
        if let satchel = userInfo["satchel"] as? [String: Any],
           let accountId = satchel["accountId"] as? String {
            route["accountId"] = accountId
        }
        if let inputValue { route["inputValue"] = inputValue }
        return .route(route)
    }
}

/// In-process response retention. A listener lease is reserved before JS registers
/// and activated afterwards. Replacing or disposing it stops delivery; every
/// unacknowledged response is replayed in native order to the next active lease.
/// A typed reply is also kept in `store` until acknowledged, because nothing
/// else holds it; the OS completion closures do not survive the process.
final class SatchelRouteGate {
    /// App-private, never the App Group: it holds the user's own reply text.
    static var replyStore: URL? {
        try? FileManager.default.url(
            for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true
        ).appendingPathComponent("satchel-notification-replies.json")
    }

    private struct Response {
        let id: String
        let route: [String: Any]
        let completion: () -> Void
        var deliveredTo: UInt32 = 0
    }

    private let lock = NSLock()
    private var generation: UInt32 = 0
    private var active = false
    private var responses: [Response] = []
    private var draining = false
    private let store: URL?
    private let emit: ([String: Any]) -> Void

    init(store: URL? = nil, emit: @escaping ([String: Any]) -> Void) {
        self.store = store
        self.emit = emit
        responses = Self.stored(at: store)
    }

    private static func stored(at url: URL?) -> [Response] {
        guard let url, let data = try? Data(contentsOf: url),
              let entries = try? JSONSerialization.jsonObject(with: data) as? [[String: Any]] else { return [] }
        return entries.compactMap { entry in
            guard let id = entry["id"] as? String, let route = entry["route"] as? [String: Any] else { return nil }
            return Response(id: id, route: route, completion: {})
        }
    }

    /// Called with the lock held. A failed write leaves the replies in memory only.
    private func persist() {
        guard var url = store else { return }
        let entries: [[String: Any]] = responses
            .filter { $0.route["inputValue"] != nil }
            .map { ["id": $0.id, "route": $0.route] }
        guard !entries.isEmpty else {
            try? FileManager.default.removeItem(at: url)
            return
        }
        var options: Data.WritingOptions = [.atomic]
        #if os(iOS)
        options.insert(.completeFileProtectionUntilFirstUserAuthentication)
        #endif
        guard let data = try? JSONSerialization.data(withJSONObject: entries),
              (try? data.write(to: url, options: options)) != nil else { return }
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? url.setResourceValues(values)
    }

    func beginListener() -> UInt32 {
        lock.lock()
        defer { lock.unlock() }
        generation += 1
        active = false
        return generation
    }

    func setListener(_ id: UInt32, ready: Bool) {
        lock.lock()
        guard id == generation else {
            lock.unlock()
            return
        }
        // Retire disposed leases so a late ready cannot resurrect them.
        if !ready {
            generation += 1
        }
        active = ready
        drain()
    }

    func queue(_ route: [String: Any], completion: @escaping () -> Void = {}) {
        lock.lock()
        responses.append(Response(id: UUID().uuidString, route: route, completion: completion))
        if route["inputValue"] != nil { persist() }
        drain()
    }

    func acknowledge(_ responseId: String) {
        lock.lock()
        let index = responses.firstIndex { $0.id == responseId }
        let response = index.map { responses.remove(at: $0) }
        if response?.route["inputValue"] != nil { persist() }
        lock.unlock()
        // An older listener may finish after a new lease took ownership.
        // ACK is response-scoped and can complete each OS callback only once.
        response?.completion()
    }

    /// Called with the lock held; always releases it before returning. Recheck
    /// the lease after each emission, including reentrant disposal/registration.
    private func drain() {
        guard active, !draining else {
            lock.unlock()
            return
        }
        draining = true
        while active, let index = responses.firstIndex(where: { $0.deliveredTo != generation }) {
            responses[index].deliveredTo = generation
            var route = responses[index].route
            route["responseId"] = responses[index].id
            route["listenerId"] = generation
            lock.unlock()
            emit(route)
            lock.lock()
        }
        draining = false
        lock.unlock()
    }
}
