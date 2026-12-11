// Drives the chat flows on a linked simulator profile and saves screenshots for visual review.
// Run with TEST_RUNNER_SHOT_DIR=<dir> so the shots land on the host; without it they stay attachments only.

import XCTest

@MainActor
final class ChatFlowTests: XCTestCase {
    private let app = XCUIApplication()
    private static let launchTimeout: TimeInterval = 15
    private static let settle: TimeInterval = 1.5
    private static let messageArea = CGVector(dx: 0.5, dy: 0.3)
    private static let longPress: TimeInterval = 1
    /// The most recent chat; pass a different row with TEST_RUNNER_CHAT_ROW.
    private static let chatRow = Int(ProcessInfo.processInfo.environment["CHAT_ROW"] ?? "") ?? 0

    override func setUp() async throws {
        continueAfterFailure = false
        app.launch()
    }

    func testNewestMessageStaysInViewThroughKeyboardChanges() throws {
        let list = app.collectionViews.firstMatch
        XCTAssertTrue(list.waitForExistence(timeout: Self.launchTimeout), "chat list (is the profile linked?)")
        shot("1-list")
        list.cells.element(boundBy: Self.chatRow).tap()
        let field = app.textFields["Message"].exists ? app.textFields["Message"] : app.textViews.firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: Self.launchTimeout))
        pause()
        shot("2-opened")
        field.tap()
        pause()
        shot("3-keyboard")
        // A tap on the messages (the field is a scroll view too, so not scrollViews.firstMatch).
        app.coordinate(withNormalizedOffset: Self.messageArea).tap()
        pause()
        shot("4-keyboard-dismissed")
        field.tap()
        pause()
        shot("5-keyboard-again")
        app.coordinate(withNormalizedOffset: Self.messageArea).press(forDuration: 0.05,
            thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.9)))
        pause()
        shot("6-scrolled-up")
        // The context menu preview must read upright although the timeline is a flipped list.
        app.coordinate(withNormalizedOffset: Self.messageArea).press(forDuration: Self.longPress)
        pause()
        shot("7-context-menu")
    }

    private func pause() { Thread.sleep(forTimeInterval: Self.settle) }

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
