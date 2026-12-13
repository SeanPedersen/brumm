// winit (inside the Rust staticlib) owns UIApplicationMain; this only hands control over.
SceneAttachment.shared.start()
AudioSession.start()
brumm_egui_start()
