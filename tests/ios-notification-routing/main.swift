// Compile with the production decoder/gate. No notification is scheduled.
import Foundation

func decoded(_ info: [AnyHashable: Any], action: String = "tap", input: String? = nil) -> [String: Any] {
    guard case .route(let route) = SatchelNotificationResponse.decode(
        category: "satchel.mail", userInfo: info, actionId: action, inputValue: input
    ) else { fatalError("Expected a mail route for \(info)") }
    return route
}

// The stable native request ID must agree with the mail category and event
// metadata. In particular, do not claim legacy numbered or unrelated alerts.
let managedInfo = SatchelManagedMailNotification.userInfo(
    eventId: "event-42", threadId: " thread-42 ", accountId: "account-7", sound: false
)
let managedId = SatchelManagedMailNotification.identifier(for: "event-42")!
assert(managedId == "satchel-mail:event-42")
assert(SatchelManagedMailNotification.eventId(
    identifier: managedId, category: "satchel.mail", userInfo: managedInfo
) == "event-42")
assert(SatchelManagedMailNotification.threadId(userInfo: managedInfo) == "thread-42")
assert(!SatchelManagedMailNotification.wantsSound(userInfo: managedInfo))
assert(decoded(managedInfo, action: "satchel.read")["accountId"] as? String == "account-7")
assert(decoded(managedInfo, action: "satchel.reply", input: "reply")["inputValue"] as? String == "reply")
for invalid in ["", " ", " event-42 ", "event\n42", String(repeating: "e", count: 513)] {
    assert(SatchelManagedMailNotification.identifier(for: invalid) == nil)
}
for (identifier, category) in [("42", "satchel.mail"), ("satchel-mail:event-43", "satchel.mail"), (managedId, "another.category")] {
    assert(SatchelManagedMailNotification.eventId(
        identifier: identifier, category: category, userInfo: managedInfo
    ) == nil)
}
assert(SatchelManagedMailNotification.eventId(
    identifier: managedId, category: "satchel.mail", userInfo: ["__EXTRA__": ["threadId": "thread-42"]]
) == nil)
let managedNoThread = SatchelManagedMailNotification.userInfo(
    eventId: "event-no-thread", threadId: "", accountId: "account-7", sound: true
)
assert(SatchelManagedMailNotification.threadId(userInfo: managedNoThread) == nil)
assert(SatchelManagedMailNotification.wantsSound(userInfo: managedNoThread))

// The exact persisted format written by notification 2.3.3 makeNotificationContent.
let pluginInfo: [AnyHashable: Any] = ["__EXTRA__": ["threadId": "thread-42"]]
assert(decoded(pluginInfo)["threadId"] as? String == "thread-42")
for legacy: [AnyHashable: Any] in [
    ["threadId": "thread-42"], ["thread_id": "thread-42"],
    ["payload": ["threadId": "thread-42"]], ["payload": ["thread_id": "thread-42"]],
    ["__EXTRA__": ["thread_id": "thread-42"]],
] {
    assert(decoded(legacy)["threadId"] as? String == "thread-42")
}
for action in ["tap", "satchel.read", "satchel.archive", "satchel.reply"] {
    let route = decoded(pluginInfo, action: action, input: "  an inline reply\n")
    assert(route["actionId"] as? String == action)
    assert(route["inputValue"] as? String == "  an inline reply\n")
    assert(route["type"] as? String == "notification-tap")
}
for malformed: [AnyHashable: Any] in [
    [:], ["__EXTRA__": "not a dictionary"], ["__EXTRA__": ["threadId": 42]],
    ["threadId": NSNull()], ["payload": ["threadId": " \n\t"]],
] {
    guard case .ignored = SatchelNotificationResponse.decode(
        category: "satchel.mail", userInfo: malformed, actionId: "tap"
    ) else { fatalError("Malformed payload was accepted") }
}
for category in ["", "other.app", "other.category"] {
    guard case .unrelated = SatchelNotificationResponse.decode(
        category: category, userInfo: pluginInfo, actionId: "satchel.read"
    ) else { fatalError("Unrelated notification was claimed") }
}
for action in ["dismiss", "com.apple.UNNotificationDismissActionIdentifier", "other.action"] {
    guard case .ignored = SatchelNotificationResponse.decode(
        category: "satchel.mail", userInfo: pluginInfo, actionId: action
    ) else { fatalError("Dismiss or unknown action navigated") }
}

var delivered: [String] = []
var completed: [String] = []
var responseIds: [String] = []
let gate = SatchelRouteGate { route in
    delivered.append(route["actionId"] as! String)
    responseIds.append(route["responseId"] as! String)
}
let owner = gate.beginListener()
let actions = ["tap", "satchel.read", "satchel.archive", "satchel.reply"]
// Cold launch: no frontend or plugin action listener exists yet. Multiple
// responses must survive, rather than overwriting a single pending route.
for action in actions {
    gate.queue(decoded(pluginInfo, action: action)) {
        assert(delivered.contains(action), "Completion must follow dispatch")
        completed.append(action)
    }
}
assert(delivered.isEmpty && completed.isEmpty)
gate.setListener(owner, ready: true)
assert(delivered == actions && completed.isEmpty, "Dispatch must not complete background actions")
for id in responseIds { gate.acknowledge(id) }
assert(completed == actions)
for id in responseIds { gate.acknowledge(id) }
gate.acknowledge("unknown-response")
gate.setListener(owner, ready: true)
assert(delivered == actions && completed == actions, "Repeated ACK/readiness must not redeliver or complete twice")
// Warm launch: deliver immediately through the same gate, once per response.
for action in actions {
    gate.queue(decoded(pluginInfo, action: action)) {
        assert(delivered.contains(action), "Completion must follow dispatch")
        completed.append(action)
    }
}
assert(delivered == actions + actions && completed == actions)
for id in responseIds.suffix(actions.count) { gate.acknowledge(id) }
assert(completed == actions + actions)

// Readiness before any response, and reentrant delivery, preserve ordering.
var reentrant: [String] = []
var reentrantGate: SatchelRouteGate!
reentrantGate = SatchelRouteGate { route in
    let action = route["actionId"] as! String
    reentrant.append(action)
    if action == "satchel.read" { reentrantGate.queue(decoded(pluginInfo, action: "satchel.reply")) }
}
reentrantGate.setListener(reentrantGate.beginListener(), ready: true)
reentrantGate.queue(decoded(pluginInfo, action: "satchel.read"))
assert(reentrant == ["satchel.read", "satchel.reply"])

// An emitted but unacknowledged response and a response received while
// disposed both replay to the next listener, retaining IDs and FIFO order.
var leases: [UInt32] = []
var replayed: [String] = []
var replayCompletions = 0
let replayGate = SatchelRouteGate { route in
    leases.append(route["listenerId"] as! UInt32)
    replayed.append(route["responseId"] as! String)
}
let old = replayGate.beginListener()
replayGate.queue(["id": 1]) { replayCompletions += 1 }
replayGate.setListener(old, ready: true)
let firstId = replayed[0]
replayGate.setListener(old, ready: false)
replayGate.queue(["id": 2]) { replayCompletions += 1 }
replayGate.setListener(old, ready: true)
assert(replayed == [firstId], "Retired readiness must not resurrect a listener")
let next = replayGate.beginListener()
assert(replayed == [firstId], "Reservation alone must not emit")
replayGate.setListener(next, ready: true)
assert(replayed.count == 3 && replayed[1] == firstId)
assert(leases == [old, next, next])
replayGate.setListener(old, ready: false)
replayGate.setListener(old, ready: true)
replayGate.setListener(next, ready: true)
assert(replayed.count == 3, "Stale lifecycle messages must not affect a new owner")
// An old in-flight handler can finish after takeover; repeated ACKs are safe.
replayGate.acknowledge(firstId)
replayGate.acknowledge(firstId)
replayGate.acknowledge(replayed[2])
assert(replayCompletions == 2)
let finalOwner = replayGate.beginListener()
replayGate.setListener(finalOwner, ready: true)
assert(replayed.count == 3, "Acknowledged responses must not replay")

// Dispose/recreate reentrantly during a drain. The new lease gets the retained
// head before subsequent responses, and an old dispose cannot stop that drain.
var switched = false
var switchingDeliveries: [Int] = []
var switchingGate: SatchelRouteGate!
var switchingOwner: UInt32 = 0
switchingGate = SatchelRouteGate { route in
    switchingDeliveries.append(route["id"] as! Int)
    if !switched {
        switched = true
        switchingGate.setListener(switchingOwner, ready: false)
        let replacement = switchingGate.beginListener()
        switchingGate.setListener(replacement, ready: true)
        switchingGate.setListener(switchingOwner, ready: false)
    } else {
        switchingGate.acknowledge(route["responseId"] as! String)
    }
}
switchingOwner = switchingGate.beginListener()
switchingGate.queue(["id": 1])
switchingGate.queue(["id": 2])
switchingGate.setListener(switchingOwner, ready: true)
assert(switchingDeliveries == [1, 1, 2])

// Completing a response can queue and ACK another one without holding the lock.
var completionReentrancy = 0
var completionGate: SatchelRouteGate!
completionGate = SatchelRouteGate { route in
    completionGate.acknowledge(route["responseId"] as! String)
}
completionGate.setListener(completionGate.beginListener(), ready: true)
completionGate.queue(["id": 1]) {
    completionReentrancy += 1
    completionGate.queue(["id": 2]) { completionReentrancy += 1 }
}
assert(completionReentrancy == 2)

// Racing native response callbacks must not duplicate or lose events.
let deliveredLock = NSLock()
var ids = Set<Int>()
var count = 0
var completions = 0
var concurrentGate: SatchelRouteGate!
concurrentGate = SatchelRouteGate { route in
    deliveredLock.lock()
    ids.insert(route["id"] as! Int)
    count += 1
    deliveredLock.unlock()
    concurrentGate.acknowledge(route["responseId"] as! String)
}
let concurrentOwner = concurrentGate.beginListener()
DispatchQueue.concurrentPerform(iterations: 1000) { id in
    concurrentGate.queue(["id": id]) {
        deliveredLock.lock()
        assert(ids.contains(id))
        completions += 1
        deliveredLock.unlock()
    }
    if id % 10 == 0 { concurrentGate.setListener(concurrentOwner, ready: true) }
}
concurrentGate.setListener(concurrentOwner, ready: true)
assert(count == 1000 && ids.count == 1000 && completions == 1000)
// Concurrent reservation, stale ready/dispose and ACK calls leave every route
// recoverable. The final owner drains anything emitted without an ACK earlier.
let racingLock = NSLock()
var racingCompletions = 0
var racingGate: SatchelRouteGate!
racingGate = SatchelRouteGate { route in
    racingGate.acknowledge(route["responseId"] as! String)
    racingGate.acknowledge(route["responseId"] as! String)
}
DispatchQueue.concurrentPerform(iterations: 1000) { id in
    let lease = racingGate.beginListener()
    racingGate.queue(["id": id]) {
        racingLock.lock()
        racingCompletions += 1
        racingLock.unlock()
    }
    racingGate.setListener(lease, ready: true)
    racingGate.setListener(lease, ready: false)
    racingGate.setListener(lease, ready: true)
}
racingGate.setListener(racingGate.beginListener(), ready: true)
assert(racingCompletions == 1000)
// A tapped calendar reminder routes from the request alone, cold start included.
let reminderInfo = SatchelCalendarNotification.userInfo(eventId: "series#occ:1", startsAt: "2026-12-08T10:00:00Z")
let tap = SatchelCalendarNotification.tapRoute(category: "satchel.calendar", userInfo: reminderInfo)!
assert(tap["type"] as? String == "calendar-tap")
assert(tap["calendarEventId"] as? String == "series#occ:1")
assert(tap["startsAt"] as? String == "2026-12-08T10:00:00Z")
assert(SatchelCalendarNotification.tapRoute(category: "satchel.mail", userInfo: reminderInfo) == nil)
assert(SatchelCalendarNotification.tapRoute(category: "satchel.calendar", userInfo: [:]) == nil)
// Replacing the plan drops obsolete requests, late ones included, and reports
// only what the system really holds.
let now = Date()
let replacement = SatchelCalendarNotification.replacement(
    pending: [
        "satchel-calendar:kept", "satchel-calendar:gone", "satchel-calendar:late",
        "satchel-calendar:deleted", "satchel-mail:event-42", "17",
    ],
    delivered: ["satchel-calendar:shown"],
    wanted: [
        ("satchel-calendar:kept", now.addingTimeInterval(60)),
        ("satchel-calendar:new", now.addingTimeInterval(60)),
        ("satchel-calendar:missed", now.addingTimeInterval(-1)),
        ("satchel-calendar:shown", now.addingTimeInterval(-1)),
    ],
    keep: ["satchel-calendar:late"],
    now: now
)
assert(replacement.cancel == ["satchel-calendar:gone", "satchel-calendar:deleted"])
assert(replacement.add == ["satchel-calendar:kept", "satchel-calendar:new"])
// "missed" passed before it could be added: neither added nor held.
assert(replacement.held == ["satchel-calendar:late", "satchel-calendar:shown"])
assert(SatchelCalendarNotification.id(from: "satchel-calendar:new") == "new")
assert(SatchelCalendarNotification.id(from: "17") == nil)

// A typed reply survives the process: written before dispatch and replayed by a
// newly constructed gate until acknowledged. Other responses are not kept.
let replyStore = FileManager.default.temporaryDirectory
    .appendingPathComponent("satchel-route-gate-\(UUID().uuidString).json")
var beforeKill: [[String: Any]] = []
let killedGate = SatchelRouteGate(store: replyStore) { route in
    let stored = try? String(contentsOf: replyStore, encoding: .utf8)
    assert(stored?.contains("only copy") == true, "A reply must be on disk before dispatch")
    beforeKill.append(route)
}
killedGate.setListener(killedGate.beginListener(), ready: true)
killedGate.queue(decoded(pluginInfo, action: "satchel.reply", input: "only copy"))
killedGate.queue(decoded(pluginInfo, action: "satchel.read"))
assert(beforeKill.count == 2)

var afterRestart: [[String: Any]] = []
let restartedGate = SatchelRouteGate(store: replyStore) { afterRestart.append($0) }
restartedGate.setListener(restartedGate.beginListener(), ready: true)
assert(afterRestart.count == 1, "Only the reply carries something nothing else holds")
for key in ["responseId", "type", "threadId", "actionId", "inputValue"] {
    assert(afterRestart[0][key] as? String == beforeKill[0][key] as? String, key)
}
assert(afterRestart[0]["inputValue"] as? String == "only copy")
restartedGate.acknowledge(afterRestart[0]["responseId"] as! String)
assert(!FileManager.default.fileExists(atPath: replyStore.path), "An acknowledged reply leaves nothing behind")
let emptyGate = SatchelRouteGate(store: replyStore) { _ in fatalError("Acknowledged reply replayed") }
emptyGate.setListener(emptyGate.beginListener(), ready: true)

// Storage that refuses: runs unprivileged, so file modes are enough to make it.
func chmod(_ url: URL, _ mode: Int) {
    try! FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: url.path)
}
let storageRoot = FileManager.default.temporaryDirectory
    .appendingPathComponent("satchel-route-storage-\(UUID().uuidString)")
try! FileManager.default.createDirectory(at: storageRoot, withIntermediateDirectories: true)
func onDisk(_ url: URL) -> String { (try? String(contentsOf: url, encoding: .utf8)) ?? "" }
func replyRoute(_ text: String) -> [String: Any] { decoded(pluginInfo, action: "satchel.reply", input: text) }
func texts(_ routes: [[String: Any]]) -> [String] { routes.map { $0["inputValue"] as! String } }
func responseId(_ route: [String: Any]) -> String { route["responseId"] as! String }

// A store that cannot be read is neither treated as empty nor written over.
let lockedStore = storageRoot.appendingPathComponent("locked.json")
SatchelRouteGate(store: lockedStore) { _ in }.queue(replyRoute("waiting"))
let seeded = try! Data(contentsOf: lockedStore)
chmod(lockedStore, 0o000)
var reports: [String] = []
var lockedDeliveries: [[String: Any]] = []
let lockedGate = SatchelRouteGate(store: lockedStore, report: { reports.append($0) }) { lockedDeliveries.append($0) }
assert(!reports.isEmpty, "A failed read must be reported")
lockedGate.setListener(lockedGate.beginListener(), ready: true)
lockedGate.queue(replyRoute("typed while locked"))
assert(texts(lockedDeliveries) == ["typed while locked"])
chmod(lockedStore, 0o600)
assert((try! Data(contentsOf: lockedStore)) == seeded, "An unread store must not be overwritten")
lockedGate.retryStorage()
assert(texts(lockedDeliveries) == ["typed while locked", "waiting"])
assert(onDisk(lockedStore).contains("waiting") && onDisk(lockedStore).contains("typed while locked"))

// A refused rewrite confirms nothing, and a refused insert is written later.
let folder = storageRoot.appendingPathComponent("read-only")
try! FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
let refused = folder.appendingPathComponent("replies.json")
var refusedReports: [String] = []
var refusedDeliveries: [[String: Any]] = []
var refusedCompletions = 0
let refusingGate = SatchelRouteGate(store: refused, report: { refusedReports.append($0) }) { refusedDeliveries.append($0) }
let refusingOwner = refusingGate.beginListener()
refusingGate.setListener(refusingOwner, ready: true)
refusingGate.queue(replyRoute("first")) { refusedCompletions += 1 }
let first = responseId(refusedDeliveries[0])
chmod(folder, 0o500)
assert(!refusingGate.acknowledge(first), "Not removed from the store, so not confirmed")
assert(refusedCompletions == 0 && !refusedReports.isEmpty)
refusingGate.queue(replyRoute("second")) { refusedCompletions += 1 }
assert(texts(refusedDeliveries) == ["first", "second"] && !onDisk(refused).contains("second"))
// The unconfirmed response replays to the next lease.
refusingGate.setListener(refusingGate.beginListener(), ready: true)
assert(texts(refusedDeliveries) == ["first", "second", "first", "second"])
chmod(folder, 0o700)
refusingGate.retryStorage()
assert(onDisk(refused).contains("second"), "A refused write is retried")
assert(refusingGate.acknowledge(first) && refusedCompletions == 1)
assert(!onDisk(refused).contains("first") && onDisk(refused).contains("second"))

// Content that is no reply list is set aside, not overwritten.
let garbled = storageRoot.appendingPathComponent("garbled.json")
try! Data("not json".utf8).write(to: garbled)
SatchelRouteGate(store: garbled, report: { _ in }) { _ in }.queue(replyRoute("after garbage"))
assert(onDisk(garbled).contains("after garbage"))
let aside = try! FileManager.default.contentsOfDirectory(atPath: storageRoot.path)
    .filter { $0.hasPrefix("garbled.json.unreadable") }
assert(aside.count == 1 && onDisk(storageRoot.appendingPathComponent(aside[0])) == "not json")
try? FileManager.default.removeItem(at: storageRoot)

print("iOS notification payload, listener lifetime, replay and concurrency regressions passed")
