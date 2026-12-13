// Apple's photo and document pickers for the Rust UI (crates/brumm-app/src/ui/files/ios_dialog.rs).
// The chosen item is copied into the temporary directory and only that path is handed back.

import PhotosUI
import UIKit
import UniformTypeIdentifiers

/// Blocks the calling (helper) thread until the user chose or cancelled. Writes the path as
/// UTF-8 into `path` and returns its length, 0 if there is none.
@_cdecl("brumm_ios_pick_file")
public func brummIosPickFile(imagesOnly: Bool, path: UnsafeMutablePointer<UInt8>, capacity: Int) -> Int {
    precondition(!Thread.isMainThread, "the picker would deadlock")
    let result = PickResult()
    let done = DispatchSemaphore(value: 0)
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
            FilePicker.shared.pick(imagesOnly: imagesOnly) { url in
                result.url = url
                done.signal()
            }
        }
    }
    done.wait()
    guard let bytes = result.url.map({ Array($0.path.utf8) }), bytes.count <= capacity else { return 0 }
    path.update(from: bytes, count: bytes.count)
    return bytes.count
}

/// Written once before the semaphore is signalled, read only after waiting on it.
private final class PickResult: @unchecked Sendable {
    var url: URL?
}

@MainActor
private final class FilePicker: NSObject {
    static let shared = FilePicker()

    private var completion: ((URL?) -> Void)?

    func pick(imagesOnly: Bool, completion: @escaping (URL?) -> Void) {
        guard self.completion == nil, presenter != nil else { return completion(nil) }
        self.completion = completion
        // Copies of earlier picks have been read by now.
        try? FileManager.default.removeItem(at: Self.directory)
        if imagesOnly {
            presentPhotos(filter: .images)
        } else {
            presentSourceChoice()
        }
    }

    private func finish(_ url: URL?) {
        completion?(url)
        completion = nil
    }

    private var presenter: UIViewController? {
        let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first
        var top = scene?.keyWindow?.rootViewController
        while let presented = top?.presentedViewController { top = presented }
        return top
    }

    private func present(_ controller: UIViewController) {
        guard let presenter else { return finish(nil) }
        presenter.present(controller, animated: true)
        // Reports a swipe down, which not every picker announces as a cancel. UIKit forbids this
        // for alerts; theirs is the cancel action.
        if !(controller is UIAlertController) {
            controller.presentationController?.delegate = self
        }
    }

    private func presentSourceChoice() {
        let sheet = UIAlertController(title: nil, message: nil, preferredStyle: .actionSheet)
        sheet.addAction(UIAlertAction(title: "Photo Library", style: .default) { [weak self] _ in
            self?.presentPhotos(filter: .any(of: [.images, .videos]))
        })
        sheet.addAction(UIAlertAction(title: "Files", style: .default) { [weak self] _ in
            self?.presentDocuments()
        })
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel) { [weak self] _ in
            self?.finish(nil)
        })
        present(sheet)
    }

    private func presentPhotos(filter: PHPickerFilter) {
        var configuration = PHPickerConfiguration()
        configuration.filter = filter
        // JPEG and H.264 rather than HEIC and HEVC, which other platforms may not open.
        configuration.preferredAssetRepresentationMode = .compatible
        let picker = PHPickerViewController(configuration: configuration)
        picker.delegate = self
        present(picker)
    }

    private func presentDocuments() {
        let picker = UIDocumentPickerViewController(forOpeningContentTypes: [.item], asCopy: true)
        picker.delegate = self
        present(picker)
    }

    private nonisolated static var directory: URL {
        FileManager.default.temporaryDirectory.appending(path: "picked")
    }

    private nonisolated static func keep(_ source: URL) -> URL? {
        let target = directory.appending(path: source.lastPathComponent)
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            try FileManager.default.copyItem(at: source, to: target)
            return target
        } catch {
            NSLog("brumm: cannot copy the picked file: \(error)")
            return nil
        }
    }
}

extension FilePicker: PHPickerViewControllerDelegate {
    func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
        picker.dismiss(animated: true)
        guard let provider = results.first?.itemProvider else { return finish(nil) }
        let preferred: [UTType] = [.jpeg, .png, .webP, .movie, .image]
        let type = preferred.first { provider.hasItemConformingToTypeIdentifier($0.identifier) } ?? .item
        _ = provider.loadFileRepresentation(forTypeIdentifier: type.identifier) { url, _ in
            // The file only exists until this closure returns.
            let kept = url.flatMap(FilePicker.keep)
            DispatchQueue.main.async {
                MainActor.assumeIsolated { FilePicker.shared.finish(kept) }
            }
        }
    }
}

extension FilePicker: UIDocumentPickerDelegate {
    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        finish(urls.first)
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        finish(nil)
    }
}

extension FilePicker: UIAdaptivePresentationControllerDelegate {
    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        finish(nil)
    }
}
