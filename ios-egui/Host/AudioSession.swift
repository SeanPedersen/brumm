// The iOS audio session. cpal (in brumm-audio) opens the audio units but neither picks a category
// with a microphone nor activates the session, and opening the microphone fails without both.

import AVFAudio
import UIKit

@MainActor
enum AudioSession {
    /// Activates whenever the app becomes active: at launch, and again after a phone call or
    /// another app took the session.
    static func start() {
        NotificationCenter.default.addObserver(
            forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main
        ) { _ in
            MainActor.assumeIsolated { activate() }
        }
    }

    private static func activate() {
        do {
            let session = AVAudioSession.sharedInstance()
            // Mixing keeps other apps' audio playing although the session stays active. Without
            // Bluetooth HFP headphones keep their music quality; the phone's microphone records.
            try session.setCategory(
                .playAndRecord, mode: .default,
                options: [.mixWithOthers, .defaultToSpeaker, .allowBluetoothA2DP])
            try session.setActive(true)
        } catch {
            NSLog("brumm: audio session setup failed: \(error)")
        }
    }
}
