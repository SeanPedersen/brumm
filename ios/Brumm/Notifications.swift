// Registers this installation with APNs after the user opts in.

import UIKit
import UserNotifications

@MainActor
final class Notifications: NSObject, UIApplicationDelegate {
    private(set) var deviceToken: Data?
    private(set) var registrationError: String?
    var onTokenChange: ((String?) -> Void)?
    private let registeredKey = "brumm.push.wasRegistered"

    func refreshRegistration() {
        guard let deviceToken else { return }
        onTokenChange?(deviceToken.map { String(format: "%02x", $0) }.joined())
    }

    func requestAuthorization() async throws -> Bool {
        let granted = try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound])
        if granted { UIApplication.shared.registerForRemoteNotifications() }
        return granted
    }

    func registerIfAuthorized() async {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        if settings.authorizationStatus == .authorized {
            UIApplication.shared.registerForRemoteNotifications()
        } else if UserDefaults.standard.bool(forKey: registeredKey) {
            UIApplication.shared.unregisterForRemoteNotifications()
            deviceToken = nil
            onTokenChange?(nil)
        }
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken token: Data) {
        registrationError = nil
        deviceToken = token
        UserDefaults.standard.set(true, forKey: registeredKey)
        refreshRegistration()
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: any Error) {
        deviceToken = nil
        registrationError = error.localizedDescription
    }
}
