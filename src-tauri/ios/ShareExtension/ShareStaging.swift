import Foundation
import UniformTypeIdentifiers

/// The write side of the share inbox in the App Group container;
/// `commands::share_target` is the only reader. Foundation only, so CI runs it
/// on the host (`tests/ios-share-staging`).
///
///     share-inbox/<token>/0, 1, …    staged files
///     share-inbox/<token>/share.json written last: its presence publishes the share
///     share-inbox/claimed-<token>/   the share the app is reading: never evicted
///     share-inbox/dropped-<token>/   an evicted share the app has not reported yet
///
/// The app and the extension are separate processes. Both take a queued share by
/// renaming its directory, so whoever renames first owns it and the other moves on.
enum ShareStaging {
    static let appGroup = "group.de.tbuck.satchel"
    static let directory = "share-inbox"
    static let metadata = "share.json"
    static let droppedPrefix = "dropped-"
    static let claimedPrefix = "claimed-"
}

/// Mirrors `ShareLimits` on Android and `src/utils/attachmentLimits.ts`.
enum ShareLimits {
    static let maxFileBytes = 25_000_000
    static let maxTotalBytes = 20_000_000
    static let maxFiles = 50
    static let maxQueued = 5
    // Text lengths are UTF-16 units, as on Android: a "character" has no size bound.
    static let maxTextLength = 200_000
    static let maxSubjectLength = 998
    static let maxNameLength = 120
    /// The reader's limit for `share.json`; the lengths above stay well inside it.
    static let maxMetadataBytes = 4 * 1024 * 1024
    /// Age at which a share that was never published counts as abandoned.
    static let staleAfter: TimeInterval = 24 * 60 * 60
}

struct StagedFile: Codable {
    let path: String
    let name: String
    let mimeType: String
}

/// `reason` is `tooLarge`, `totalExceeded` or `readFailed`.
struct RejectedFile: Codable {
    let name: String
    let reason: String
    let usedBytes: Int
}

struct StagedShare: Codable {
    let token: String
    /// Milliseconds since 1970; the queue order.
    let createdAt: Int
    let subject: String?
    let text: String?
    let files: [StagedFile]
    let rejected: [RejectedFile]
    /// Files past the per-share cap, never opened.
    let omitted: Int
}

/// A share is either cancelled or committed, never both. Main queue only.
struct ShareCommitment {
    private(set) var cancelled = false
    private(set) var committed = false

    mutating func cancel() -> Bool {
        if !committed { cancelled = true }
        return cancelled
    }

    mutating func commit() -> Bool {
        if !cancelled { committed = true }
        return committed
    }
}

/// One share being assembled. Not thread-safe: the caller adds items one at a time.
final class ShareDraft {
    let token = UUID().uuidString.lowercased()
    private let inbox: URL
    private let folder: URL
    private var files: [StagedFile] = []
    private var rejected: [RejectedFile] = []
    private var texts: [String] = []
    private var links: [String] = []
    private var used = 0
    private var slots = 0
    private var omitted = 0
    /// Test hooks: before counting reads a share, and before eviction takes one.
    var willCount: ((URL) -> Void)?
    var willEvict: ((URL) -> Void)?

    init(container: URL) throws {
        inbox = container.appendingPathComponent(ShareStaging.directory, isDirectory: true)
        folder = inbox.appendingPathComponent(token, isDirectory: true)
        Self.sweepAbandoned(in: inbox)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    }

    /// Claims one of the file slots; past the cap the item is only counted.
    func takeSlot() -> Bool {
        guard slots < ShareLimits.maxFiles else {
            omitted += 1
            return false
        }
        slots += 1
        return true
    }

    func addText(_ value: String) {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty { texts.append(trimmed) }
    }

    func addLink(_ url: URL) {
        links.append(url.absoluteString)
    }

    func reject(name: String?, reason: String = "readFailed") {
        guard rejected.count < ShareLimits.maxFiles else {
            omitted += 1
            return
        }
        rejected.append(RejectedFile(name: Self.fileName(name), reason: reason, usedBytes: used))
    }

    /// Copies `source` into the draft within the size limits.
    func addFile(at source: URL, suggestedName: String?, typeIdentifier: String?) {
        let type = typeIdentifier.flatMap { UTType($0) }
        var name = Self.fileName(suggestedName ?? source.lastPathComponent)
        if (name as NSString).pathExtension.isEmpty {
            let known = source.pathExtension.isEmpty ? type?.preferredFilenameExtension : source.pathExtension
            if let known { name = Self.fileName("\(name).\(known)") }
        }
        let resolved = source.resolvingSymlinksInPath()
        let values = try? resolved.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
        // A sender must not point Satchel back at its own inbox.
        let own = inbox.resolvingSymlinksInPath().path + "/"
        guard values?.isRegularFile == true, !resolved.path.hasPrefix(own) else {
            return reject(name: name)
        }
        if (values?.fileSize ?? 0) > ShareLimits.maxFileBytes {
            return reject(name: name, reason: "tooLarge")
        }
        let target = folder.appendingPathComponent(String(files.count))
        let budget = min(ShareLimits.maxFileBytes, ShareLimits.maxTotalBytes - used)
        do {
            guard let size = try Self.copy(resolved, to: target, limit: budget) else {
                try? FileManager.default.removeItem(at: target)
                return reject(name: name, reason: budget < ShareLimits.maxFileBytes ? "totalExceeded" : "tooLarge")
            }
            used += size
            let mime = UTType(filenameExtension: (name as NSString).pathExtension)?.preferredMIMEType
                ?? type?.preferredMIMEType ?? "application/octet-stream"
            files.append(StagedFile(path: target.lastPathComponent, name: name, mimeType: mime))
        } catch {
            try? FileManager.default.removeItem(at: target)
            reject(name: name)
        }
    }

    func discard() {
        try? FileManager.default.removeItem(at: folder)
    }

    /// Publishes the share and evicts the oldest ones past the queue cap.
    /// `false` when there was nothing to hand over.
    func publish(title: String?, contentText: String?, now: Date = Date()) throws -> Bool {
        var subject = Self.singleLine(title)
        var note = contentText?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if note == subject || (texts + links).contains(where: { $0.contains(note) }) { note = "" }
        // A page share carries the page title as the item's text.
        if subject == nil, !links.isEmpty, !note.isEmpty, !note.contains(where: \.isNewline) {
            subject = Self.singleLine(note)
            note = ""
        }
        var seen = Set<String>()
        let body = Self.clip(([note] + texts + links)
            .filter { !$0.isEmpty && seen.insert($0).inserted }
            .joined(separator: "\n"), to: ShareLimits.maxTextLength)
        if files.isEmpty, rejected.isEmpty, omitted == 0, body.isEmpty, subject == nil {
            discard()
            return false
        }
        let share = StagedShare(
            token: token,
            createdAt: Int(now.timeIntervalSince1970 * 1000),
            subject: subject,
            text: body.isEmpty ? nil : body,
            files: files,
            rejected: rejected,
            omitted: omitted
        )
        try JSONEncoder().encode(share)
            .write(to: folder.appendingPathComponent(ShareStaging.metadata), options: .atomic)
        evict()
        return true
    }

    /// A display name that cannot carry a path.
    static func fileName(_ proposed: String?) -> String {
        let last = (proposed ?? "").split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? ""
        var name = String(String.UnicodeScalarView(last.unicodeScalars.filter { !CharacterSet.controlCharacters.contains($0) }))
            .trimmingCharacters(in: .whitespaces)
        name = String(name.drop(while: { $0 == "." }))
        if name.isEmpty { name = "attachment" }
        if name.utf16.count > ShareLimits.maxNameLength {
            let suffix = (name as NSString).pathExtension
            let kept = !suffix.isEmpty && suffix.utf16.count < 12 ? ".\(suffix)" : ""
            name = clip(name, to: ShareLimits.maxNameLength - kept.utf16.count) + kept
        }
        return name
    }

    private static func singleLine(_ value: String?) -> String? {
        let line = (value ?? "").split(whereSeparator: \.isNewline).joined(separator: " ")
            .trimmingCharacters(in: .whitespaces)
        return line.isEmpty ? nil : clip(line, to: ShareLimits.maxSubjectLength)
    }

    /// At most `limit` UTF-16 units, never splitting a code point.
    private static func clip(_ value: String, to limit: Int) -> String {
        guard value.utf16.count > limit else { return value }
        var kept = String.UnicodeScalarView()
        var length = 0
        for scalar in value.unicodeScalars {
            length += scalar.utf16.count
            if length > limit { break }
            kept.append(scalar)
        }
        return String(kept)
    }

    /// Bytes copied, or `nil` when the file is longer than `limit`.
    private static func copy(_ source: URL, to target: URL, limit: Int) throws -> Int? {
        let input = try FileHandle(forReadingFrom: source)
        defer { try? input.close() }
        guard FileManager.default.createFile(atPath: target.path, contents: nil) else {
            throw CocoaError(.fileWriteUnknown)
        }
        let output = try FileHandle(forWritingTo: target)
        defer { try? output.close() }
        var total = 0
        while let chunk = try input.read(upToCount: 64 * 1024), !chunk.isEmpty {
            total += chunk.count
            if total > limit { return nil }
            try output.write(contentsOf: chunk)
        }
        return total
    }

    private static func contents(of folder: URL) -> [URL] {
        (try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
    }

    private static func published(_ folder: URL) -> StagedShare? {
        guard let data = try? Data(contentsOf: folder.appendingPathComponent(ShareStaging.metadata)) else { return nil }
        return try? JSONDecoder().decode(StagedShare.self, from: data)
    }

    /// Published shares by token, or `nil` when one moved while being counted.
    private func live() -> [String: (folder: URL, share: StagedShare)]? {
        var found: [String: (folder: URL, share: StagedShare)] = [:]
        for folder in Self.contents(of: inbox) where !folder.lastPathComponent.hasPrefix(ShareStaging.droppedPrefix) {
            willCount?(folder)
            if let share = Self.published(folder) {
                found[share.token] = (folder, share)
            } else if !FileManager.default.fileExists(atPath: folder.path) {
                return nil
            }
        }
        return found
    }

    /// Counts afresh for every victim: the app may be claiming and removing meanwhile.
    private func evict() {
        var refused: Set<String> = [token]
        while true {
            guard let queued = live() else { continue }
            guard queued.count > ShareLimits.maxQueued else { return }
            let oldest = queued.values
                .filter { !$0.folder.lastPathComponent.hasPrefix(ShareStaging.claimedPrefix) }
                .filter { !refused.contains($0.share.token) }
                .min { ($0.share.createdAt, $0.share.token) < ($1.share.createdAt, $1.share.token) }
            guard let old = oldest else { return }
            willEvict?(old.folder)
            let record = inbox.appendingPathComponent(ShareStaging.droppedPrefix + old.share.token)
            // The rename is the eviction and its record at once. It fails when
            // the app claimed the share first.
            guard rename(old.folder.path, record.path) == 0 else {
                refused.insert(old.share.token)
                continue
            }
            Self.empty(record)
        }
    }

    private static func empty(_ record: URL) {
        for item in contents(of: record) {
            try? FileManager.default.removeItem(at: item)
        }
    }

    /// Leftovers of an extension that died. Published shares wait for the app.
    private static func sweepAbandoned(in inbox: URL, now: Date = Date()) {
        for folder in contents(of: inbox) {
            if folder.lastPathComponent.hasPrefix(ShareStaging.droppedPrefix) {
                empty(folder)
                continue
            }
            let modified = try? folder.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate
            guard let modified, now.timeIntervalSince(modified) > ShareLimits.staleAfter,
                  published(folder) == nil else { continue }
            try? FileManager.default.removeItem(at: folder)
        }
    }
}
