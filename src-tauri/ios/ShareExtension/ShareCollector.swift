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

    func collect(_ provider: NSItemProvider) {
        let data = provider.registeredTypeIdentifiers.filter { identifier in
            guard let type = UTType(identifier) else { return false }
            return type.conforms(to: .data) && !type.conforms(to: .url)
        }
        let document = data.first { Self.isFileKind(UTType($0)) }
        let suffix = ((provider.suggestedName ?? "") as NSString).pathExtension
        let isFileURL = provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier)
        let isDocument = document != nil || (!suffix.isEmpty && Self.isFileKind(UTType(filenameExtension: suffix)))

        if !isFileURL && !isDocument {
            if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
                return load(provider, UTType.url) { item in
                    guard let url = Self.url(from: item) else {
                        return draft.reject(name: provider.suggestedName ?? "link")
                    }
                    if !url.isFileURL { return draft.addLink(url) }
                    if draft.takeSlot() { addFile(item, provider) }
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
        guard let type = document ?? data.first(where: { !Self.plainTextTypes.contains($0) }) ?? data.first else {
            guard isFileURL else { return draft.reject(name: provider.suggestedName) }
            return load(provider, UTType.fileURL) { addFile($0, provider) }
        }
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

    /// A file known only by URL. Strings and bytes naming a path are the sender's
    /// claim, not a grant, and are never opened.
    private func addFile(_ item: NSSecureCoding?, _ provider: NSItemProvider) {
        guard let url = item as? URL, url.isFileURL, access(url) else {
            return draft.reject(name: provider.suggestedName)
        }
        defer { url.stopAccessingSecurityScopedResource() }
        draft.addFile(at: url, suggestedName: provider.suggestedName, typeIdentifier: nil)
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
