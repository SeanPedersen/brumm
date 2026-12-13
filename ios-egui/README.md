# Brumm egui on iOS (spike, issue #31 option A)

The existing egui UI (`crates/brumm-app`) as a Rust staticlib (`libbrumm_app.a`, entry
`brumm_egui_start` in `src/ios_entry.rs`) hosted by a minimal Xcode app. winit owns
`UIApplicationMain`; `Host/main.swift` only calls the C function, and `Host/SceneDelegate.swift`
adopts the UIScene lifecycle for it (required by iOS 27). Renderer: wgpu/Metal
(target-scoped deps in `crates/brumm-app/Cargo.toml`; desktop stays glow). Compare with the
SwiftUI prototype in `../ios/`.

## Build and run (simulator)

```sh
ios-egui/build.sh simulator            # BRUMM_PROFILE=release for an optimized lib
xcodebuild -project ios-egui/BrummEgui.xcodeproj -scheme BrummEgui -sdk iphonesimulator \
  -configuration Debug -derivedDataPath ios-egui/Build build
xcrun simctl boot "iPhone 16"; open -a Simulator
xcrun simctl install booted "ios-egui/Build/Build/Products/Debug-iphonesimulator/Brumm.app"
xcrun simctl launch booted io.github.seanpedersen.brumm.egui
```

Device: `ios-egui/build.sh device`, then build with `-sdk iphoneos` (needs signing, team in `project.yml`).
Data lives in the app container under `Library/Application Support/brumm/profiles/default`.

## TestFlight

```sh
ios-egui/testflight.sh archive   # local dry run
ios-egui/testflight.sh           # archive and upload
```

Once: sign in under Xcode > Settings > Accounts and create the app in App Store Connect with the
bundle ID from `project.yml`. After an upload, answer the export compliance question (the app
ships its own end-to-end encryption) and add yourself as an internal tester.

## Known gaps

- Keyboard: winit `UIKeyInput` only (no IME composition, autocorrect, predictive text, or accessory bar). The keyboard frame is observed via `UIKeyboardWillChangeFrame/WillHide` (`vendor/egui-winit/src/safe_area.rs`, "brumm patch") and replaces the bottom safe-area inset, so the composer rises (instant jump, no animation). Scroll-stick-to-bottom while the composer rises is unverified with a non-empty chat.
- Clipboard: egui text copy/paste via `UIPasteboard.general` (patched `vendor/egui-winit` clipboard); no file/image paste. Files and photos come from Apple's pickers
  (`Host/FilePicker.swift`); saving puts the file in the app's folder in the Files app, without a
  confirmation.
- VoiceOver: accesskit is compiled in but unverified on iOS.
- Audio: `Host/AudioSession.swift` sets up the session. Calls are untested and have no echo
  cancellation (use headphones); the phone's microphone is used even with Bluetooth headphones; calls
  stop when the app is in the background.
- Window size persistence, log file and shutdown drain code run unchanged but mean little on iOS (no close event; backgrounding is not handled).
- No push, no background execution.

## UI test (touch regression)

`BrummEguiUITests` (XCUITest) taps by normalized coordinate, since the egui view is one Metal
surface without accessibility elements: "Link device" tab, "Copy link" button (must show "Copied"),
then the link field (must not copy). Coordinates assume an iPhone 16 and the fresh-profile layout.

```sh
ios-egui/build.sh simulator
TEST_RUNNER_SHOT_DIR=/tmp/shots xcodebuild test -project ios-egui/BrummEgui.xcodeproj -scheme BrummEgui \
  -destination 'platform=iOS Simulator,name=iPhone 16' -derivedDataPath ios-egui/Build CODE_SIGNING_ALLOWED=NO
xcrun simctl pbpaste booted   # must be the brumm://link/... ticket
```

`ios-egui/keyboard-flash.sh` (run after `build.sh simulator`) records the simulator while `testKeyboardStaysUpOnSend` types and taps Send, then fails if the keyboard disappears for any frame in between (frames in `/tmp/shots/flash/`).

`KeyboardAvoidanceTests` opens Notes and taps the composer (screenshots `kb-*.png`; the composer must sit right above the keyboard). On a fresh profile set `TEST_RUNNER_ONBOARD=1` to run onboarding first.

Layout: the UI is laid out inside the safe area (`app.rs`), and the wgpu surface is sized like
egui's screen (`vendor/eframe` "brumm patch", `sync_surface_size`); a mismatch there once stretched
the paint vertically against hit-testing.
