import UIKit
import UniformTypeIdentifiers

/// "Satchel" in the share sheet: stages what was shared into the App Group
/// container, then brings Satchel to the front.
@objc(SatchelShareViewController)
final class ShareViewController: UIViewController {
    private static let hostURL = URL(string: "satchel://share")!
    private static let plainTextTypes = [
        UTType.text, .plainText, .utf8PlainText, .utf16PlainText,
    ].map(\.identifier)

    private let label = UILabel()
    private let spinner = UIActivityIndicatorView(style: .medium)
    private let button = UIButton(type: .system)
    private var staged = false
    private var cancelled = false

    override func viewDidLoad() {
        super.viewDidLoad()
        buildView()
        guard let container = FileManager.default
            .containerURL(forSecurityApplicationGroupIdentifier: ShareStaging.appGroup) else {
            return fail()
        }
        let items = extensionContext?.inputItems.compactMap { $0 as? NSExtensionItem } ?? []
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            self?.stage(items, into: container)
        }
    }

    private func stage(_ items: [NSExtensionItem], into container: URL) {
        do {
            let draft = try ShareDraft(container: container)
            for provider in items.flatMap({ $0.attachments ?? [] }) {
                if DispatchQueue.main.sync(execute: { cancelled }) { break }
                collect(provider, into: draft)
            }
            if DispatchQueue.main.sync(execute: { cancelled }) { return draft.discard() }
            let published = try draft.publish(
                title: items.lazy.compactMap { $0.attributedTitle?.string }.first,
                contentText: items.lazy.compactMap { $0.attributedContentText?.string }.first
            )
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                if published { self.handOff() } else { self.fail() }
            }
        } catch {
            DispatchQueue.main.async { [weak self] in self?.fail() }
        }
    }

    /// Loads one attachment, blocking the staging queue until it is in the draft.
    private func collect(_ provider: NSItemProvider, into draft: ShareDraft) {
        let types = provider.registeredTypeIdentifiers
        let fileType = types.first { identifier in
            guard let type = UTType(identifier) else { return false }
            return type.conforms(to: .data) && !type.conforms(to: .url)
                && !Self.plainTextTypes.contains(identifier)
        }
        let isFile = provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier)
        let isMedia = fileType.flatMap { UTType($0) }.map { type in
            [UTType.image, .audiovisualContent, .pdf].contains { type.conforms(to: $0) }
        } ?? false

        if !isFile && !isMedia {
            if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
                return load(provider, UTType.url) { item in
                    guard let url = Self.url(from: item) else { return draft.reject(name: provider.suggestedName) }
                    if !url.isFileURL { return draft.addLink(url) }
                    if draft.takeSlot() { Self.addScoped(url, provider, to: draft) }
                }
            }
            // Selected text has no file name; a shared text file has one.
            let named = !((provider.suggestedName ?? "") as NSString).pathExtension.isEmpty
            if !named && provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier) {
                return load(provider, UTType.plainText) { item in
                    if let text = Self.text(from: item) { draft.addText(text) }
                }
            }
        }

        guard draft.takeSlot() else { return }
        guard let type = fileType ?? types.first(where: { UTType($0)?.conforms(to: .plainText) == true }) else {
            guard isFile else { return draft.reject(name: provider.suggestedName) }
            return load(provider, UTType.fileURL) { item in
                guard let url = Self.url(from: item) else { return draft.reject(name: provider.suggestedName) }
                Self.addScoped(url, provider, to: draft)
            }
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

    private func load(_ provider: NSItemProvider, _ type: UTType, _ use: @escaping (NSSecureCoding?) -> Void) {
        let done = DispatchSemaphore(value: 0)
        provider.loadItem(forTypeIdentifier: type.identifier, options: nil) { item, _ in
            use(item)
            done.signal()
        }
        done.wait()
    }

    private static func addScoped(_ url: URL, _ provider: NSItemProvider, to draft: ShareDraft) {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        draft.addFile(at: url, suggestedName: provider.suggestedName, typeIdentifier: nil)
    }

    private static func url(from item: NSSecureCoding?) -> URL? {
        if let url = item as? URL { return url }
        if let data = item as? Data { return URL(dataRepresentation: data, relativeTo: nil) }
        return (item as? String).flatMap { URL(string: $0) }
    }

    private static func text(from item: NSSecureCoding?) -> String? {
        if let text = item as? String { return text }
        if let text = item as? NSAttributedString { return text.string }
        if let data = item as? Data { return String(data: data, encoding: .utf8) }
        return (item as? URL)?.absoluteString
    }

    /// iOS offers a share extension no supported way to open its app, so this
    /// asks the application object up the responder chain. When that is refused
    /// the share waits in the inbox until Satchel is next opened.
    private func handOff() {
        staged = true
        var responder: UIResponder? = self
        while let current = responder {
            if let application = current as? UIApplication {
                application.open(Self.hostURL, options: [:]) { [weak self] opened in
                    if opened { self?.finish() } else { self?.show("share.saved", action: "share.done") }
                }
                return
            }
            responder = current.next
        }
        show("share.saved", action: "share.done")
    }

    private func fail() {
        show("share.failed", action: "share.close")
    }

    private func finish() {
        extensionContext?.completeRequest(returningItems: nil)
    }

    @objc private func buttonTapped() {
        if staged { return finish() }
        cancelled = true
        extensionContext?.cancelRequest(withError: CocoaError(.userCancelled))
    }

    private func show(_ message: String, action: String) {
        spinner.stopAnimating()
        label.text = NSLocalizedString(message, comment: "")
        button.setTitle(NSLocalizedString(action, comment: ""), for: .normal)
    }

    private func buildView() {
        view.backgroundColor = .systemBackground
        label.font = .preferredFont(forTextStyle: .body)
        label.adjustsFontForContentSizeCategory = true
        label.numberOfLines = 0
        label.textAlignment = .center
        button.titleLabel?.font = .preferredFont(forTextStyle: .headline)
        button.addTarget(self, action: #selector(buttonTapped), for: .touchUpInside)
        show("share.preparing", action: "share.cancel")
        spinner.startAnimating()

        let stack = UIStackView(arrangedSubviews: [spinner, label, button])
        stack.axis = .vertical
        stack.alignment = .center
        stack.spacing = 16
        stack.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.centerYAnchor.constraint(equalTo: view.centerYAnchor),
            stack.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: view.layoutMarginsGuide.trailingAnchor),
        ])
    }
}
