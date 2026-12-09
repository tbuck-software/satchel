import UIKit

/// "Satchel" in the share sheet: stages what was shared into the App Group
/// container for Satchel to pick up. iOS gives a share extension no supported
/// way to open its app, so the sheet ends with a request to open it.
@objc(SatchelShareViewController)
final class ShareViewController: UIViewController {
    private let label = UILabel()
    private let spinner = UIActivityIndicatorView(style: .medium)
    private let button = UIButton(type: .system)
    private var commitment = ShareCommitment()
    /// `nil` while staging, then whether the share was saved.
    private var saved: Bool?

    override func viewDidLoad() {
        super.viewDidLoad()
        buildView()
        guard let container = FileManager.default
            .containerURL(forSecurityApplicationGroupIdentifier: ShareStaging.appGroup) else {
            return finished(saved: false)
        }
        let items = extensionContext?.inputItems.compactMap { $0 as? NSExtensionItem } ?? []
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            self?.stage(items, into: container)
        }
    }

    private func stage(_ items: [NSExtensionItem], into container: URL) {
        do {
            let draft = try ShareDraft(container: container)
            let collector = ShareCollector(draft: draft)
            for provider in items.flatMap({ $0.attachments ?? [] }) {
                if DispatchQueue.main.sync(execute: { commitment.cancelled }) { break }
                collector.collect(provider)
            }
            guard DispatchQueue.main.sync(execute: { beginPublishing() }) else { return draft.discard() }
            let published = try draft.publish(
                title: items.lazy.compactMap { $0.attributedTitle?.string }.first,
                contentText: items.lazy.compactMap { $0.attributedContentText?.string }.first
            )
            DispatchQueue.main.async { [weak self] in self?.finished(saved: published) }
        } catch {
            DispatchQueue.main.async { [weak self] in self?.finished(saved: false) }
        }
    }

    /// From here on the share is written, so Cancel goes away first.
    private func beginPublishing() -> Bool {
        guard commitment.commit() else { return false }
        button.isEnabled = false
        isModalInPresentation = true
        return true
    }

    private func finished(saved: Bool) {
        self.saved = saved
        button.isEnabled = true
        isModalInPresentation = false
        show(saved ? "share.saved" : "share.failed", action: saved ? "share.done" : "share.close")
    }

    @objc private func buttonTapped() {
        if saved == true {
            extensionContext?.completeRequest(returningItems: nil)
        } else if saved == false || commitment.cancel() {
            extensionContext?.cancelRequest(withError: CocoaError(.userCancelled))
        }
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
