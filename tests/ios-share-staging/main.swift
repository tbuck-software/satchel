import Foundation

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
    check(long.count == ShareLimits.maxNameCharacters && long.hasSuffix(".pdf"), "long name \(long)")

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
do {
    let group = container("queue")
    var tokens: [String] = []
    for index in 0..<7 {
        let draft = try! ShareDraft(container: group)
        draft.addText("share \(index)")
        _ = try! draft.publish(title: nil, contentText: nil, now: Date(timeIntervalSince1970: Double(index + 1)))
        tokens.append(draft.token)
        if index == 0 {
            // A report the head had already adopted survives its eviction.
            let adopted = inbox(group).appendingPathComponent(draft.token)
                .appendingPathComponent(ShareStaging.droppedPrefix + "earlier")
            check(manager.createFile(atPath: adopted.path, contents: nil), "marker")
        }
    }
    let expected = tokens.suffix(ShareLimits.maxQueued)
        + ([tokens[0], tokens[1], "earlier"].map { ShareStaging.droppedPrefix + $0 })
    check(entries(inbox(group)) == expected.sorted(), "queue \(entries(inbox(group)))")

    let abandoned = inbox(group).appendingPathComponent("abandoned")
    try! manager.createDirectory(at: abandoned, withIntermediateDirectories: true)
    let old = Date(timeIntervalSinceNow: -2 * ShareLimits.staleAfter)
    try! manager.setAttributes([.modificationDate: old], ofItemAtPath: abandoned.path)
    try! manager.setAttributes([.modificationDate: old], ofItemAtPath: inbox(group).appendingPathComponent(tokens[6]).path)
    try! ShareDraft(container: group).discard()
    check(!entries(inbox(group)).contains("abandoned"), "abandoned share kept")
    check(entries(inbox(group)).contains(tokens[6]), "published share swept")
}

print("share staging: ok")
