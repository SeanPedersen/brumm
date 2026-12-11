# Brumm for iOS

The first build links an existing Brumm identity, displays its chats, exchanges text, and resumes mailbox sync when the app becomes active. Its database lives under Application Support and is excluded from iCloud and device backups.

## Run locally

Use Xcode, XcodeGen, and Rust on Apple silicon, plus `brew install librsvg imagemagick` for the app icon (`ios/icon.sh` renders it from `crates/brumm-app/assets/icon.svg`).

```sh
rustup target add aarch64-apple-ios-sim aarch64-apple-ios
ios/build.sh simulator
xcodebuild -project ios/Brumm.xcodeproj -scheme Brumm -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath ios/Build CODE_SIGNING_ALLOWED=NO build
```

In Xcode 27, choose **Xcode → Open Developer Tool → Device Hub** to view the simulator.

For a physical iPhone, run `ios/build.sh device` and open the generated project. The project uses Apple team `F8G5J99DRV` and Brumm’s existing bundle identifier `io.github.seanpedersen.brumm`. Enable Push Notifications for that identifier and use an Apple Development signing identity for device testing. The project defaults to the APNs development environment for device testing. Run the build script once for each platform you plan to use.

In Brumm on the iPhone, choose **Link this iPhone**, then share the link. On the existing desktop device, open **Devices → Link a new device** and paste the link. Open the same chat on both devices, exchange text, then close Brumm on the iPhone and send it another message. Reopen Brumm and verify the message arrives. Notes tests sync between your own devices. A direct chat with another identity tests contact delivery.

## Push validation

With a gateway configured, the bell requests permission for generic direct-message alerts. The APNs device must be signed with a Push Notifications provisioning profile. Follow [the gateway setup and physical-device test](../deploy/PUSH.md).

## UI flow check

`BrummUITests` opens the most recent chat on a linked simulator profile, focuses the composer and scrolls up, saving a screenshot at each step:

```sh
TEST_RUNNER_SHOT_DIR=/tmp/brumm-shots [TEST_RUNNER_CHAT_ROW=1] xcodebuild test -project ios/Brumm.xcodeproj -scheme Brumm \
  -destination 'platform=iOS Simulator,name=iPhone 16 Pro' -derivedDataPath ios/Build CODE_SIGNING_ALLOWED=NO
```
