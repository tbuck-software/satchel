import Foundation
import UniformTypeIdentifiers

/// Decides what one shared attachment is and loads it into the draft. Blocks its
/// caller, so call it off the main queue.
struct ShareCollector {
    let draft: ShareDraft
    /// Opens a sender's file URL; a URL without a security scope is not read.
    var access: (URL) -> Bool = { $0.startAccessingSecurityScopedResource() }

    /// Content that is a file even when it also offers a link or plain text.
    private static let fileKinds: [UTType] = [
        .image, .audiovisualContent, .pdf, .calendarEvent, .emailMessage, .vCard,
        .archive, .spreadsheet, .presentation,
    ]
    private static let plainTextTypes = [UTType.text, .plainText, .utf8PlainText, .utf16PlainText]
        .map(\.identifier)

    private static func isFileKind(_ type: UTType?) -> Bool {
        guard let type else { return false }
        return fileKinds.contains { type.conforms(to: $0) }
    }

    private static func namesFileKind(_ suffix: String) -> Bool {
        !suffix.isEmpty && isFileKind(UTType(filenameExtension: suffix))
    }

    func collect(_ provider: NSItemProvider) {
        let data = provider.registeredTypeIdentifiers.filter { identifier in
            guard let type = UTType(identifier) else { return false }
            return type.conforms(to: .data) && !type.conforms(to: .url)
        }
        let document = data.first { Self.isFileKind(UTType($0)) }
        let suffix = ((provider.suggestedName ?? "") as NSString).pathExtension
        let isFileURL = provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier)
        let isDocument = document != nil || Self.namesFileKind(suffix)

        if !isFileURL && !isDocument {
            if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
                return load(provider, UTType.url) { item in
                    guard let url = Self.url(from: item) else {
                        return draft.reject(name: provider.suggestedName ?? "link")
                    }
                    // A path offered as a plain link is only the sender's claim.
                    if url.isFileURL { return draft.reject(name: provider.suggestedName) }
                    draft.addLink(url)
                }
            }
            // Selected text has no file name; a shared text file has one.
            if suffix.isEmpty && provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier) {
                return load(provider, UTType.plainText) { item in
                    guard let text = Self.text(from: item) else {
                        return draft.reject(name: provider.suggestedName ?? "text")
                    }
                    draft.addText(text)
                }
            }
        }

        guard draft.takeSlot() else { return }
        let representation = document ?? data.first(where: { !Self.plainTextTypes.contains($0) }) ?? data.first
        // Text beside a file URL may be a preview of the file, not the file.
        let isText = representation.map { UTType($0)?.conforms(to: .text) == true } ?? true
        if isFileURL && document == nil && isText {
            let url = Self.fileURL(of: provider)
            if let url, addFile(at: url, provider) { return }
            // Never put preview text under a calendar or mail file's name.
            let named = [suffix, url?.pathExtension ?? ""]
            if representation == nil || named.contains(where: Self.namesFileKind) {
                return draft.reject(name: provider.suggestedName)
            }
        }
        guard let type = representation else { return draft.reject(name: provider.suggestedName) }
        let done = DispatchSemaphore(value: 0)
        _ = provider.loadFileRepresentation(forTypeIdentifier: type) { url, _ in
            // The file is gone once this closure returns.
            if let url {
                draft.addFile(at: url, suggestedName: provider.suggestedName, typeIdentifier: type)
            } else {
                draft.reject(name: provider.suggestedName)
            }
            done.signal()
        }
        done.wait()
    }

    /// The typed load: `loadItem` hands a file URL over as bare bytes.
    private static func fileURL(of provider: NSItemProvider) -> URL? {
        final class Result: @unchecked Sendable { var url: URL? }
        let result = Result()
        let done = DispatchSemaphore(value: 0)
        _ = provider.loadObject(ofClass: NSURL.self) { object, _ in
            result.url = object as? URL
            done.signal()
        }
        done.wait()
        return result.url?.isFileURL == true ? result.url : nil
    }

    /// Reads a file known only by URL, if the URL opens a security scope.
    private func addFile(at url: URL, _ provider: NSItemProvider) -> Bool {
        guard access(url) else { return false }
        defer { url.stopAccessingSecurityScopedResource() }
        draft.addFile(at: url, suggestedName: provider.suggestedName, typeIdentifier: nil)
        return true
    }

    private func load(_ provider: NSItemProvider, _ type: UTType, _ use: @escaping (NSSecureCoding?) -> Void) {
        let done = DispatchSemaphore(value: 0)
        provider.loadItem(forTypeIdentifier: type.identifier, options: nil) { item, _ in
            use(item)
            done.signal()
        }
        done.wait()
    }

    private static func url(from item: NSSecureCoding?) -> URL? {
        if let url = item as? URL { return url }
        if let data = item as? Data { return URL(dataRepresentation: data, relativeTo: nil) }
        return (item as? String).flatMap { URL(string: $0) }
    }

    private static func text(from item: NSSecureCoding?) -> String? {
        if let text = item as? String { return text }
        if let text = item as? NSAttributedString { return text.string }
        if let data = item as? Data {
            return String(data: data, encoding: .utf8) ?? String(data: data, encoding: .utf16)
        }
        return nil
    }
}
