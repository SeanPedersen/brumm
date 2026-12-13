// UIScene adoption for the winit-owned app. iOS 27 refuses to launch apps without the scene
// lifecycle, which winit 0.30 does not know: it creates its window without a scene, and such a
// window is never shown. This hands that window to the connected scene.

import UIKit

/// Pairs the scene with winit's window, whichever appears first.
@MainActor
final class SceneAttachment: NSObject {
    static let shared = SceneAttachment()

    private var scene: UIWindowScene?
    private var orphans: [UIWindow] = []

    /// Call before winit starts, so that its window cannot be missed.
    func start() {
        NotificationCenter.default.addObserver(
            self, selector: #selector(windowDidBecomeVisible(_:)),
            name: UIWindow.didBecomeVisibleNotification, object: nil)
    }

    func connect(_ scene: UIWindowScene) {
        self.scene = scene
        attachOrphans()
    }

    @objc private func windowDidBecomeVisible(_ notification: Notification) {
        guard let window = notification.object as? UIWindow, window.windowScene == nil else { return }
        orphans.append(window)
        attachOrphans()
    }

    private func attachOrphans() {
        guard let scene else { return }
        let windows = orphans
        orphans = []
        for window in windows {
            window.windowScene = scene
            window.makeKeyAndVisible()
        }
    }
}

/// Named in `Info.plist`; UIKit instantiates it.
@objc(BrummSceneDelegate)
final class BrummSceneDelegate: UIResponder, UIWindowSceneDelegate {
    func scene(
        _ scene: UIScene, willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        OpenedLink.receive(contexts: connectionOptions.urlContexts)
        connectionOptions.userActivities.forEach(OpenedLink.receive(activity:))
        guard let windowScene = scene as? UIWindowScene else { return }
        SceneAttachment.shared.connect(windowScene)
    }

    /// A brumm:// link while running.
    func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) {
        OpenedLink.receive(contexts: URLContexts)
    }

    /// A universal link while running.
    func scene(_ scene: UIScene, continue userActivity: NSUserActivity) {
        OpenedLink.receive(activity: userActivity)
    }
}
