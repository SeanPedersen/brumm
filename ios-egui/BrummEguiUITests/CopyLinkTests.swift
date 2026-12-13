// Taps through the egui onboarding "Link device" tab and saves screenshots.
// The egui view is one Metal surface without accessibility elements, so taps use normalized
// coordinates. Run with TEST_RUNNER_SHOT_DIR=<dir> to get the PNGs on the host.

import XCTest

@MainActor
final class CopyLinkTests: XCTestCase {
    private let app = XCUIApplication()
    private static let launchSettle: TimeInterval = 4
    private static let linkWait: TimeInterval = 20
    /// Short enough that the 2 s Copied label is still showing.
    private static let copiedRevert: TimeInterval = 3
    private static let quick: TimeInterval = 0.5
    private static let linkTab = CGVector(dx: Double(ProcessInfo.processInfo.environment["TAB_X"] ?? "") ?? 0.5,
                                          dy: Double(ProcessInfo.processInfo.environment["TAB_Y"] ?? "") ?? 0.237)
    /// The read-only-looking link field just above the button; a tap there must not copy.
    private static let linkField = CGVector(dx: 0.5, dy: 0.64)
    private static let copyButton = CGVector(dx: Double(ProcessInfo.processInfo.environment["COPY_X"] ?? "") ?? 0.5,
                                             dy: Double(ProcessInfo.processInfo.environment["COPY_Y"] ?? "") ?? 0.684)

    override func setUp() async throws {
        continueAfterFailure = false
        app.launch()
    }

    func testCopyLinkTap() throws {
        Thread.sleep(forTimeInterval: Self.launchSettle)
        shot("1-launch")
        app.coordinate(withNormalizedOffset: Self.linkTab).tap()
        Thread.sleep(forTimeInterval: Self.linkWait)
        shot("2-link-tab")
        app.coordinate(withNormalizedOffset: Self.copyButton).tap()
        Thread.sleep(forTimeInterval: Self.quick)
        shot("3-after-button-tap-copied")
        // The label reverts after 2 s; then a tap on the field (it opens the keyboard) must not copy.
        Thread.sleep(forTimeInterval: Self.copiedRevert)
        app.coordinate(withNormalizedOffset: Self.linkField).tap()
        Thread.sleep(forTimeInterval: Self.quick)
        shot("4-after-field-tap-no-copied")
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
