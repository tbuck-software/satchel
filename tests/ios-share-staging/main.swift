import Foundation
import UniformTypeIdentifiers

// Host run of the share extension's staging; arguments: the contract fixture.
let manager = FileManager.default
let scratch = manager.temporaryDirectory.appendingPathComponent("satchel-share-\(UUID().uuidString)")
defer { try? manager.removeItem(at: scratch) }

func check(_ condition: Bool, _ message: String, line: UInt = #line) {
    if !condition {
        FileHandle.standardError.write(Data("main.swift:\(line): \(message)\n".utf8))
        exit(1)
    }
}

func container(_ name: String) -> URL {
    let url = scratch.appendingPathComponent(name)
    try! manager.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

func source(_ name: String, bytes: Int) -> URL {
    let url = scratch.appendingPathComponent(name)
    try! manager.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    try! Data(count: bytes).write(to: url)
    return url
}

func inbox(_ container: URL) -> URL { container.appendingPathComponent(ShareStaging.directory) }

func entries(_ url: URL) -> [String] { ((try? manager.contentsOfDirectory(atPath: url.path)) ?? []).sorted() }

func read(_ container: URL, _ token: String) -> StagedShare {
    let url = inbox(container).appendingPathComponent(token).appendingPathComponent(ShareStaging.metadata)
    return try! JSONDecoder().decode(StagedShare.self, from: Data(contentsOf: url))
}

// What the app reads is exactly the fixture the Rust tests parse.
do {
    let group = container("contract")
    let draft = try! ShareDraft(container: group)
    draft.addLink(URL(string: "https://example.org/a")!)
    check(draft.takeSlot(), "first slot")
    draft.addFile(at: source("a.png", bytes: 3), suggestedName: "a", typeIdentifier: "public.png")
    draft.addFile(at: container("folder"), suggestedName: nil, typeIdentifier: nil)
    check(try! draft.publish(title: nil, contentText: "Page", now: Date(timeIntervalSince1970: 1)), "publish")
    let url = inbox(group).appendingPathComponent(draft.token).appendingPathComponent(ShareStaging.metadata)
    var written = try! JSONSerialization.jsonObject(with: Data(contentsOf: url)) as! [String: Any]
    check(written["token"] as? String == draft.token, "token names the directory")
    written["token"] = "00000000-0000-4000-8000-000000000000"
    let fixture = try! JSONSerialization.jsonObject(with: Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1])))
    check((written as NSDictionary).isEqual(fixture), "share.json differs from the fixture: \(written)")
}

// Selected text arrives twice (item text and attachment) and is written once.
do {
    let group = container("text")
    let draft = try! ShareDraft(container: group)
    draft.addText("  hello\nworld  ")
    check(try! draft.publish(title: "A\ntitle", contentText: "hello\nworld"), "publish")
    let share = read(group, draft.token)
    check(share.text == "hello\nworld" && share.subject == "A title", "text \(share)")
}

// Nothing to share leaves nothing behind.
do {
    let group = container("empty")
    let draft = try! ShareDraft(container: group)
    draft.addText("   ")
    check(try! !draft.publish(title: nil, contentText: nil), "empty share published")
    check(entries(inbox(group)).isEmpty, "empty share left a directory")
}

// The composer's limits, and the 50 file cap.
do {
    let group = container("limits")
    let draft = try! ShareDraft(container: group)
    for (name, bytes) in [("first", 12_000_000), ("second", 9_000_000), ("huge", 25_000_001), ("small", 1)] {
        check(draft.takeSlot(), "slot")
        draft.addFile(at: source("limits-src/\(name)", bytes: bytes), suggestedName: name, typeIdentifier: nil)
    }
    for _ in 4..<ShareLimits.maxFiles { check(draft.takeSlot(), "slot") }
    check(!draft.takeSlot() && !draft.takeSlot(), "cap")
    check(try! draft.publish(title: nil, contentText: nil), "publish")
    let share = read(group, draft.token)
    check(share.files.map(\.name) == ["first", "small"], "files \(share.files)")
    check(share.rejected.map(\.reason) == ["totalExceeded", "tooLarge"], "rejected \(share.rejected)")
    check(share.rejected[0].usedBytes == 12_000_000, "usedBytes")
    check(share.omitted == 2, "omitted")
    check(share.files[0].mimeType == "application/octet-stream", "mime")
}

// Names carry no path; the inbox cannot be shared back into itself.
do {
    check(ShareDraft.fileName("../../etc/.passwd") == "passwd", "traversal")
    check(ShareDraft.fileName(nil) == "attachment", "unnamed")
    let long = ShareDraft.fileName(String(repeating: "x", count: 300) + ".pdf")
    check(long.utf16.count == ShareLimits.maxNameLength && long.hasSuffix(".pdf"), "long name \(long)")
    let stacked = ShareDraft.fileName("a" + String(repeating: "\u{301}", count: 10_000))
    check(stacked.utf16.count == ShareLimits.maxNameLength, "one-character name of \(stacked.utf16.count) units")

    let group = container("own")
    let first = try! ShareDraft(container: group)
    first.addFile(at: source("mail.eml", bytes: 2), suggestedName: nil, typeIdentifier: nil)
    first.addFile(at: source("invite.ics", bytes: 2), suggestedName: nil, typeIdentifier: nil)
    _ = try! first.publish(title: nil, contentText: nil)
    check(read(group, first.token).files.map(\.mimeType) == ["message/rfc822", "text/calendar"], "mail file types")

    let second = try! ShareDraft(container: group)
    let own = inbox(group).appendingPathComponent(first.token).appendingPathComponent("0")
    second.addFile(at: own, suggestedName: "x", typeIdentifier: nil)
    let link = scratch.appendingPathComponent("link")
    try! manager.createSymbolicLink(at: link, withDestinationURL: own)
    second.addFile(at: link, suggestedName: "y", typeIdentifier: nil)
    _ = try! second.publish(title: nil, contentText: nil)
    let share = read(group, second.token)
    check(share.files.isEmpty && share.rejected.count == 2, "own inbox was read")
}

// Five shares wait; the oldest make room and are counted, abandoned ones go.
func queued(_ group: URL, _ text: String, at seconds: Int, willEvict: ((URL) -> Void)? = nil) -> String {
    let draft = try! ShareDraft(container: group)
    draft.addText(text)
    draft.willEvict = willEvict
    _ = try! draft.publish(title: nil, contentText: nil, now: Date(timeIntervalSince1970: Double(seconds)))
    return draft.token
}

func dropped(_ tokens: String...) -> [String] { tokens.map { ShareStaging.droppedPrefix + $0 } }

/// What the app does to the share it is about to read.
func claim(_ folder: URL) {
    let claimed = folder.deletingLastPathComponent()
        .appendingPathComponent(ShareStaging.claimedPrefix + folder.lastPathComponent)
    try! manager.moveItem(at: folder, to: claimed)
}

do {
    let group = container("queue")
    let tokens = (0..<7).map { queued(group, "share \($0)", at: $0 + 1) }
    let expected = tokens.suffix(ShareLimits.maxQueued) + dropped(tokens[0], tokens[1])
    check(entries(inbox(group)) == expected.sorted(), "queue \(entries(inbox(group)))")

    let old = Date(timeIntervalSinceNow: -2 * ShareLimits.staleAfter)
    let abandoned = inbox(group).appendingPathComponent("abandoned")
    try! manager.createDirectory(at: abandoned, withIntermediateDirectories: true)
    try! manager.setAttributes([.modificationDate: old], ofItemAtPath: abandoned.path)
    // An extension that died mid-eviction: the record stays, its content goes.
    let record = inbox(group).appendingPathComponent(dropped(tokens[0])[0])
    check(manager.createFile(atPath: record.appendingPathComponent("0").path, contents: Data(count: 1)), "leftover")
    try! manager.setAttributes([.modificationDate: old], ofItemAtPath: inbox(group).appendingPathComponent(tokens[6]).path)
    try! ShareDraft(container: group).discard()
    check(entries(inbox(group)) == expected.sorted(), "sweep \(entries(inbox(group)))")
    check(entries(record).isEmpty, "a dropped share kept its content")
}

// A sixth share arrives while the app is between peeking and reading the oldest.
do {
    let group = container("reading")
    let tokens = (0..<5).map { queued(group, "share \($0)", at: $0 + 1) }
    claim(inbox(group).appendingPathComponent(tokens[0]))
    let sixth = queued(group, "sixth", at: 6)
    let head = ShareStaging.claimedPrefix + tokens[0]
    check(read(group, head).text == "share 0", "the share being read was removed")
    let expected = [head, tokens[2], tokens[3], tokens[4], sixth] + dropped(tokens[1])
    check(entries(inbox(group)) == expected.sorted(), "reading \(entries(inbox(group)))")
}

// The app claims the share eviction had just chosen.
do {
    let group = container("race")
    let tokens = (0..<5).map { queued(group, "share \($0)", at: $0 + 1) }
    var claimed = false
    let sixth = queued(group, "sixth", at: 6) { folder in
        if !claimed { claim(folder) }
        claimed = true
    }
    let expected = [ShareStaging.claimedPrefix + tokens[0], tokens[2], tokens[3], tokens[4], sixth] + dropped(tokens[1])
    check(entries(inbox(group)) == expected.sorted(), "race \(entries(inbox(group)))")
}

// The queue falls back under its cap while eviction is under way.
do {
    let group = container("drained")
    let tokens = (0..<5).map { queued(group, "share \($0)", at: $0 + 1) }
    var acknowledged = false
    let sixth = queued(group, "sixth", at: 6) { _ in
        if acknowledged { return }
        acknowledged = true
        for token in tokens.prefix(2) {
            claim(inbox(group).appendingPathComponent(token))
            try! manager.removeItem(at: inbox(group).appendingPathComponent(ShareStaging.claimedPrefix + token))
        }
    }
    let expected = Array(tokens.dropFirst(2)) + [sixth]
    check(entries(inbox(group)) == expected.sorted(), "a share was dropped with room left: \(entries(inbox(group)))")
}

// The app claims a share between its listing and the read of its metadata.
do {
    let group = container("counting")
    let tokens = (0..<5).map { queued(group, "share \($0)", at: $0 + 1) }
    let draft = try! ShareDraft(container: group)
    draft.addText("sixth")
    var claimed = false
    draft.willCount = { folder in
        if !claimed && folder.lastPathComponent == tokens[0] {
            claim(folder)
            claimed = true
        }
    }
    _ = try! draft.publish(title: nil, contentText: nil, now: Date(timeIntervalSince1970: 6))
    check(claimed, "the claim never happened")
    let expected = [ShareStaging.claimedPrefix + tokens[0], tokens[2], tokens[3], tokens[4], draft.token] + dropped(tokens[1])
    check(entries(inbox(group)) == expected.sorted(), "the claimed share was not counted: \(entries(inbox(group)))")
}

// share.json stays inside the reader's limit whatever the characters are.
do {
    func size(_ group: URL, _ token: String) -> Int {
        let url = inbox(group).appendingPathComponent(token).appendingPathComponent(ShareStaging.metadata)
        return (try! Data(contentsOf: url)).count
    }
    // Control characters are the widest in JSON, six bytes a unit.
    let group = container("wide")
    let draft = try! ShareDraft(container: group)
    for _ in 0..<ShareLimits.maxFiles {
        check(draft.takeSlot(), "slot")
        draft.reject(name: "a" + String(repeating: "\u{301}", count: 500))
    }
    draft.reject(name: "one too many")
    draft.addText(String(repeating: "\u{1}", count: ShareLimits.maxTextLength + 10))
    _ = try! draft.publish(title: String(repeating: "\u{1}", count: 2_000), contentText: nil)
    let share = read(group, draft.token)
    check(share.text!.utf16.count == ShareLimits.maxTextLength, "text length")
    check(share.rejected.count == ShareLimits.maxFiles && share.omitted == 1, "rejections are bounded")
    check(size(group, draft.token) < ShareLimits.maxMetadataBytes, "share.json of \(size(group, draft.token)) bytes")

    // A surrogate pair on the boundary is left out whole; one huge "character" is cut.
    for (name, text, units) in [
        ("pair", "a" + String(repeating: "\u{1F600}", count: ShareLimits.maxTextLength), ShareLimits.maxTextLength - 1),
        ("zalgo", "a" + String(repeating: "\u{301}", count: 3_000_000), ShareLimits.maxTextLength),
    ] {
        let group = container(name)
        let draft = try! ShareDraft(container: group)
        draft.addText(text)
        _ = try! draft.publish(title: nil, contentText: nil)
        check(read(group, draft.token).text!.utf16.count == units, "\(name) length")
        check(size(group, draft.token) < ShareLimits.maxMetadataBytes, "\(name) size")
    }
}

// Cancelled or committed, never both.
do {
    var cancelled = ShareCommitment()
    check(cancelled.cancel() && !cancelled.commit(), "a cancelled share was committed")
    var committed = ShareCommitment()
    check(committed.commit() && !committed.cancel() && !committed.cancelled, "a committed share was cancelled")
}

// The real decision path: item providers as other apps register them.
func offering(_ representations: [(String, Data)], name: String? = nil) -> NSItemProvider {
    let provider = NSItemProvider()
    for (type, data) in representations {
        provider.registerDataRepresentation(forTypeIdentifier: type, visibility: .all) { done in
            done(data, nil)
            return nil
        }
    }
    provider.suggestedName = name
    return provider
}

var group = 0
func collected(_ provider: NSItemProvider, access: ((URL) -> Bool)? = nil) -> StagedShare {
    group += 1
    let folder = container("provider-\(group)")
    let draft = try! ShareDraft(container: folder)
    var collector = ShareCollector(draft: draft)
    if let access { collector.access = access }
    // As in the extension: off the main queue, which delivers some of the results.
    var finished = false
    DispatchQueue.global().async {
        collector.collect(provider)
        DispatchQueue.main.async { finished = true }
    }
    let deadline = Date(timeIntervalSinceNow: 30)
    while !finished && Date() < deadline {
        _ = RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.05))
    }
    check(finished, "provider \(group) never loaded")
    check(try! draft.publish(title: nil, contentText: nil), "provider \(group) shared nothing")
    return read(folder, draft.token)
}

do {
    let page = (UTType.url.identifier, Data("https://example.org/event".utf8))
    let words = (UTType.utf8PlainText.identifier, Data("BEGIN:VCALENDAR".utf8))
    for (type, suggested, expected, mime) in [
        ("com.apple.ical.ics", "invite", "invite.ics", "text/calendar"),
        ("com.apple.mail.email", "note", "note.eml", "message/rfc822"),
    ] {
        let share = collected(offering([words, page, (type, Data("body".utf8))], name: suggested))
        check(share.files.map(\.name) == [expected], "\(type): \(share.files) \(share.text ?? "")")
        check(share.files[0].mimeType == mime && share.text == nil, "\(type): \(share.files[0].mimeType)")
    }
    // Known only by its name.
    let named = collected(offering([words, page], name: "invite.ics"))
    check(named.files.map(\.name) == ["invite.ics"] && named.text == nil, "named invitation \(named)")

    let link = collected(offering([page, words]))
    check(link.files.isEmpty && link.text == "https://example.org/event", "link \(link)")
    let selection = collected(offering([words, ("public.rtf", Data("{}".utf8))]))
    check(selection.files.isEmpty && selection.text == "BEGIN:VCALENDAR", "selection \(selection)")

    let broken = NSItemProvider()
    broken.registerDataRepresentation(forTypeIdentifier: UTType.utf8PlainText.identifier, visibility: .all) { done in
        done(nil, CocoaError(.fileReadUnknown))
        return nil
    }
    let failed = collected(broken)
    check(failed.rejected.map(\.reason) == ["readFailed"] && failed.text == nil, "failed text \(failed)")
}

// A file URL beside a text preview of the same invitation or mail.
func staged(_ share: StagedShare, in group: Int) -> Data {
    let folder = inbox(scratch.appendingPathComponent("provider-\(group)")).appendingPathComponent(share.token)
    return try! Data(contentsOf: folder.appendingPathComponent(share.files[0].path))
}

do {
    for (name, mime) in [("invite.ics", "text/calendar"), ("message.eml", "message/rfc822"), ("notes.txt", "text/plain")] {
        let file = scratch.appendingPathComponent("real/\(name)")
        try! manager.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        let bytes = Data("the file \(name)".utf8)
        try! bytes.write(to: file)
        for suggested in [name, nil] {
            let provider = NSItemProvider(item: file as NSURL, typeIdentifier: UTType.fileURL.identifier)
            provider.registerDataRepresentation(forTypeIdentifier: UTType.utf8PlainText.identifier, visibility: .all) { done in
                done(Data("a preview".utf8), nil)
                return nil
            }
            provider.suggestedName = suggested
            let share = collected(provider, access: { _ in true })
            check(share.files.map(\.name) == [name] && share.files[0].mimeType == mime, "\(name): \(share)")
            check(staged(share, in: group) == bytes, "\(name): the preview was staged")
        }
    }

    // Without a grant, a preview never stands in for a calendar or mail file,
    // while a text file's own representation still does.
    for name in ["invite.ics", "message.eml", "notes.txt"] {
        let file = scratch.appendingPathComponent("real/\(name)")
        let provider = NSItemProvider(item: file as NSURL, typeIdentifier: UTType.fileURL.identifier)
        provider.registerDataRepresentation(forTypeIdentifier: UTType.utf8PlainText.identifier, visibility: .all) { done in
            done(Data("a representation".utf8), nil)
            return nil
        }
        provider.suggestedName = name
        let share = collected(provider, access: { _ in false })
        if name == "notes.txt" {
            check(share.files.map(\.name) == [name] && staged(share, in: group) == Data("a representation".utf8), "text file \(share)")
        } else {
            check(share.files.isEmpty && share.rejected.map(\.reason) == ["readFailed"], "\(name) from a preview: \(share)")
        }
    }
}

// A file offered by URL alone is read once its scope opens.
do {
    let file = source("real/only.bin", bytes: 7)
    let share = collected(NSItemProvider(item: file as NSURL, typeIdentifier: UTType.fileURL.identifier), access: { _ in true })
    check(share.files.map(\.name) == ["only.bin"] && staged(share, in: group).count == 7, "file URL alone \(share)")
}

// A path the sender only names is not opened. The host process is not sandboxed,
// so "no scope", which iOS reports for such a URL, is stated here.
do {
    let secret = source("secret.txt", bytes: 4)
    let asText = NSItemProvider(item: secret.absoluteString as NSString, typeIdentifier: UTType.fileURL.identifier)
    let asBytes = offering([(UTType.fileURL.identifier, Data(secret.absoluteString.utf8))])
    let asLink = NSItemProvider(item: secret.absoluteString as NSString, typeIdentifier: UTType.url.identifier)
    let unscoped = NSItemProvider(item: secret as NSURL, typeIdentifier: UTType.fileURL.identifier)
    let unopened: (URL) -> Bool = { _ in false }
    for (provider, access) in [(asText, nil), (asBytes, unopened), (asLink, nil), (unscoped, unopened)] as [(NSItemProvider, ((URL) -> Bool)?)] {
        let share = collected(provider, access: access)
        check(share.files.isEmpty && share.rejected.map(\.reason) == ["readFailed"], "path was read: \(share)")
    }
}

print("share staging: ok")
