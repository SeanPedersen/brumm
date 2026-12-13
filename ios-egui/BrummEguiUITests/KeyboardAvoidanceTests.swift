// Keyboard avoidance: creates an identity on a fresh install, opens a chat, taps the composer and
// screenshots before/after. The composer must sit above the keyboard. Normalized coordinates
// (iPhone 16, fresh profile); run `xcrun simctl uninstall booted io.github.seanpedersen.brumm.egui`
// first (or the profile persists) and set TEST_RUNNER_ONBOARD=1 to run onboarding too.
// Run with TEST_RUNNER_SHOT_DIR=<dir>.

import XCTest

@MainActor
final class KeyboardAvoidanceTests: XCTestCase {
    private let app = XCUIApplication()
    private static let launchSettle: TimeInterval = 4
    private static let settle: TimeInterval = 2
    private static let nameField = CGVector(dx: 0.5, dy: 0.325)
    private static let letsGo = CGVector(dx: 0.5, dy: 0.386)
    private static let firstChatRow = CGVector(dx: Double(ProcessInfo.processInfo.environment["ROW_X"] ?? "") ?? 0.5,
                                               dy: Double(ProcessInfo.processInfo.environment["ROW_Y"] ?? "") ?? 0.17)
    private static let seedConfirm = CGVector(dx: 0.5, dy: 0.757)
    /// Send icon right of the composer while the keyboard is up.
    private static let sendButton = CGVector(dx: 0.92, dy: 0.622)
    private static let pollSteps = 24
    private static let pollInterval: TimeInterval = 0.05
    /// Empty part of the message list, above the keyboard.
    private static let messageList = CGVector(dx: 0.5, dy: 0.3)
    private static let composer = CGVector(dx: 0.4, dy: 0.925)

    override func setUp() async throws {
        continueAfterFailure = false
        app.launch()
    }

    func testComposerRisesAboveKeyboard() throws {
        Thread.sleep(forTimeInterval: Self.launchSettle)
        shot("kb-1-launch")
        if ProcessInfo.processInfo.environment["ONBOARD"] != nil {
            app.coordinate(withNormalizedOffset: Self.nameField).tap()
            Thread.sleep(forTimeInterval: Self.settle)
            shot("kb-2-onboarding-keyboard")
            for key in ["t", "e", "s", "t"] { app.keyboards.keys[key].tap() }
            app.coordinate(withNormalizedOffset: Self.letsGo).tap()
            Thread.sleep(forTimeInterval: Self.launchSettle)
            shot("kb-3-after-onboarding")
            app.coordinate(withNormalizedOffset: Self.seedConfirm).tap()
            Thread.sleep(forTimeInterval: Self.settle)
        }
        app.coordinate(withNormalizedOffset: Self.firstChatRow).tap()
        Thread.sleep(forTimeInterval: Self.settle)
        shot("kb-4-chat")
        app.coordinate(withNormalizedOffset: Self.composer).tap()
        Thread.sleep(forTimeInterval: Self.settle)
        shot("kb-5-chat-keyboard")
    }

    /// Tapping send must not dip the keyboard. This only drives the UI; a sub-second hide/show is
    /// invisible to `keyboards.count`, so `ios-egui/keyboard-flash.sh` records and checks the video.
    func testKeyboardStaysUpOnSend() throws {
        Thread.sleep(forTimeInterval: Self.launchSettle)
        app.coordinate(withNormalizedOffset: Self.firstChatRow).tap()
        Thread.sleep(forTimeInterval: Self.settle)
        app.coordinate(withNormalizedOffset: Self.composer).tap()
        Thread.sleep(forTimeInterval: Self.settle)
        for key in ["t", "e", "s", "t"] { app.keyboards.keys[key].tap() }
        shot("kb-6-typed")
        XCTAssertGreaterThan(app.keyboards.count, 0)
        app.coordinate(withNormalizedOffset: Self.sendButton).tap()
        var dips = 0
        for _ in 0..<Self.pollSteps {
            if app.keyboards.count == 0 { dips += 1 }
            Thread.sleep(forTimeInterval: Self.pollInterval)
        }
        shot("kb-7-after-send")
        XCTAssertEqual(dips, 0, "keyboard disappeared after tapping send")
    }

    /// The counterpart of the send test: genuinely leaving the input (tap on the message list) must
    /// hide the keyboard right away, not after a grace period.
    func testKeyboardHidesOnTapOutside() throws {
        Thread.sleep(forTimeInterval: Self.launchSettle)
        app.coordinate(withNormalizedOffset: Self.firstChatRow).tap()
        Thread.sleep(forTimeInterval: Self.settle)
        app.coordinate(withNormalizedOffset: Self.composer).tap()
        Thread.sleep(forTimeInterval: Self.settle)
        XCTAssertGreaterThan(app.keyboards.count, 0)
        app.coordinate(withNormalizedOffset: Self.messageList).tap()
        var polls = 0
        while app.keyboards.count > 0 && polls < Self.pollSteps {
            Thread.sleep(forTimeInterval: Self.pollInterval)
            polls += 1
        }
        shot("kb-8-after-tap-outside")
        XCTAssertEqual(app.keyboards.count, 0, "keyboard still up \(Self.pollSteps) polls after tapping outside the input")
    }

    private func shot(_ name: String) {
        let screenshot = XCUIScreen.main.screenshot()
        let attachment = XCTAttachment(screenshot: screenshot)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
        guard let dir = ProcessInfo.processInfo.environment["SHOT_DIR"] else { return }
        try? screenshot.pngRepresentation.write(to: URL(fileURLWithPath: dir).appending(path: "\(name).png"))
    }
}
