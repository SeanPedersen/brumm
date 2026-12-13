// APNs for the winit-owned app (crates/brumm-app/src/ios_push.rs reads the token).
// winit starts UIKit without an application delegate (left to the app), so this object becomes it
// once launched, to receive the device token. Push is optional: if any step fails, Brumm works as
// before and syncs when opened.

import UIKit
import UserNotifications
import os

@MainActor
final class Push: NSObject, UIApplicationDelegate {
    static let shared = Push()
    /// Hex device token; read by Rust from the UI thread.
    nonisolated static let token = OSAllocatedUnfairLock<String?>(initialState: nil)

    /// Call before winit starts.
    func start() {
        NotificationCenter.default.addObserver(
            self, selector: #selector(didFinishLaunching),
            name: UIApplication.didFinishLaunchingNotification, object: nil)
        NotificationCenter.default.addObserver(
            self, selector: #selector(didBecomeActive),
            name: UIApplication.didBecomeActiveNotification, object: nil)
    }

    @objc private func didFinishLaunching() {
        let application = UIApplication.shared
        guard application.delegate == nil else {
            NSLog("Brumm push: another application delegate is installed, push stays off")
            return
        }
        // UIApplication does not retain its delegate; `shared` does.
        application.delegate = self
        Task {
            let granted = try? await UNUserNotificationCenter.current()
                .requestAuthorization(options: [.alert, .sound])
            if granted == true { application.registerForRemoteNotifications() }
        }
    }

    /// Picks up permission granted later in Settings.
    @objc private func didBecomeActive() {
        guard UIApplication.shared.delegate === self else { return }
        Task {
            let settings = await UNUserNotificationCenter.current().notificationSettings()
            if settings.authorizationStatus == .authorized {
                UIApplication.shared.registerForRemoteNotifications()
            }
        }
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        let hex = deviceToken.map { String(format: "%02x", $0) }.joined()
        Push.token.withLock { $0 = hex }
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: any Error) {
        NSLog("Brumm push registration failed: %@", error.localizedDescription)
    }
}

/// Writes at most `capacity` bytes of the hex token into `token`; returns their count, 0 if none.
@_cdecl("brumm_ios_push_token")
public func brummIosPushToken(token: UnsafeMutablePointer<UInt8>, capacity: Int) -> Int {
    guard let value = Push.token.withLock({ $0 }) else { return 0 }
    let bytes = Array(value.utf8)
    guard bytes.count <= capacity else { return 0 }
    token.update(from: bytes, count: bytes.count)
    return bytes.count
}
