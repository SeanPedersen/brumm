// Links for the Rust UI (crates/brumm-app/src/ios_links.rs): the link the app was opened with
// (a universal link to the web client's /invite page, or a brumm:// link, also from a QR code
// scanned by the Camera app), and the share sheet for our own invite.

import UIKit
import os

enum OpenedLink {
    /// The last opened link; read by Rust from the UI thread.
    static let latest = OSAllocatedUnfairLock<String?>(initialState: nil)

    static func receive(_ url: URL?) {
        guard let url else { return }
        latest.withLock { $0 = url.absoluteString }
    }

    /// The links a scene was launched with or handed later.
    static func receive(contexts: Set<UIOpenURLContext>) {
        contexts.forEach { receive($0.url) }
    }

    static func receive(activity: NSUserActivity) {
        guard activity.activityType == NSUserActivityTypeBrowsingWeb else { return }
        receive(activity.webpageURL)
    }
}

/// Writes at most `capacity` bytes of the last opened link and forgets it; returns their count,
/// 0 if there is none (or it does not fit).
@_cdecl("brumm_ios_take_opened_link")
public func brummIosTakeOpenedLink(link: UnsafeMutablePointer<UInt8>, capacity: Int) -> Int {
    guard let value = OpenedLink.latest.withLock({ value in defer { value = nil }; return value })
    else { return 0 }
    let bytes = Array(value.utf8)
    guard bytes.count <= capacity else { return 0 }
    link.update(from: bytes, count: bytes.count)
    return bytes.count
}

/// Shows the share sheet for `length` bytes of UTF-8 text. Called on the main (UI) thread.
@_cdecl("brumm_ios_share")
public func brummIosShare(text: UnsafePointer<UInt8>, length: Int) {
    let value = String(decoding: UnsafeBufferPointer(start: text, count: length), as: UTF8.self)
    MainActor.assumeIsolated {
        let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first
        var top = scene?.keyWindow?.rootViewController
        while let presented = top?.presentedViewController { top = presented }
        guard let presenter = top else { return }
        let sheet = UIActivityViewController(activityItems: [value], applicationActivities: nil)
        // iPad shows it as a popover, which needs an anchor.
        sheet.popoverPresentationController?.sourceView = presenter.view
        presenter.present(sheet, animated: true)
    }
}
