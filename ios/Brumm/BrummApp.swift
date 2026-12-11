// iOS entry point: onboarding until this device has an identity, then the chat list.

import SwiftUI

@main
struct BrummApp: App {
    @Environment(\.scenePhase) private var phase
    @UIApplicationDelegateAdaptor(Notifications.self) private var notifications
    @State private var store = ChatStore()
    @State private var path: [Conversation] = []

    var body: some Scene {
        WindowGroup {
            NavigationStack(path: $path) {
                if store.linked {
                    ChatListScreen(store: store, path: $path)
                    .toolbar {
                        if store.pushConfigured {
                            Button("Enable notifications", systemImage: "bell") {
                                Task {
                                    do { _ = try await notifications.requestAuthorization() }
                                    catch { store.error = error.localizedDescription }
                                }
                            }
                        }
                    }
                } else if store.ready {
                    OnboardingScreen(store: store)
                } else {
                    ProgressView("Opening Brumm")
                }
            }
            .tint(BrummTheme.accent)
            .preferredColorScheme(.dark)
            .task { await store.run() }
            .onChange(of: store.linked) { _, linked in if !linked { path = [] } }
            .task(id: store.linked) {
                if store.linked && store.pushConfigured {
                    notifications.onTokenChange = store.registerPush
                    await notifications.registerIfAuthorized()
                }
            }
            .task(id: store.chats.count) {
                guard store.linked && store.pushConfigured else { return }
                do {
                    try await Task.sleep(for: .milliseconds(500))
                    notifications.refreshRegistration()
                } catch is CancellationError {
                } catch {
                    store.error = error.localizedDescription
                }
            }
            .onChange(of: phase) { _, value in
                if value == .active {
                    store.resume()
                    if store.linked && store.pushConfigured {
                        Task { await notifications.registerIfAuthorized() }
                    }
                }
            }
            .alert("Brumm", isPresented: Binding(
                get: { store.error != nil },
                set: { if !$0 { store.error = nil } }
            )) {
                Button("OK") { store.error = nil }
            } message: {
                Text(store.error ?? "")
            }
        }
    }
}
