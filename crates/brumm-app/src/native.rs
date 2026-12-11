//! Desktop entry point.
//!
//! `brumm [--profile <name>]` — profiles keep separate identities/data dirs, which lets you
//! run two instances on one machine to try chatting with yourself.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::{
    app,
    bridge::{self, CoreBridge},
    logging, window_size,
};

const DEFAULT_PROFILE: &str = "default";
const PROFILE_FLAG: &str = "--profile";
/// Matches `brumm.desktop` so Wayland/X11 shells pick up the icon for the taskbar.
const APP_ID: &str = "brumm";
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");
/// Apple's macOS icon grid: the artwork spans 824 of 1024 px (same as `scripts/mac-build.sh`).
#[cfg(target_os = "macos")]
const MAC_ICON_ARTWORK_PER_CANVAS: f32 = 824.0 / 1024.0;

pub fn main() -> Result<()> {
    let profile =
        profile_from_args(std::env::args().skip(1)).unwrap_or_else(|| DEFAULT_PROFILE.to_owned());
    let data_dir = data_dir(&profile)?;
    // Held to the end of `main`, so the drain below is logged to the file too.
    let _log_guard = logging::init(&data_dir);
    tracing::info!(profile, data_dir = %data_dir.display(), "starting brumm");

    // Eight bytes, before the window exists. SQLite is not open yet.
    let (window_size, size) = window_size::WindowSize::load(&data_dir);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(window_title(&profile))
        .with_app_id(APP_ID)
        .with_inner_size(size)
        .with_min_inner_size(window_size::MIN_SIZE);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let result = eframe::run_native(
        "brumm",
        options,
        Box::new(move |cc| {
            // Not read yet: the file is opened by the first call or the settings window.
            let sound = brumm_audio::Controls::new(data_dir.join(brumm_audio::settings::FILE_NAME));
            let core = CoreBridge::start(data_dir, sound.clone(), cc.egui_ctx.clone());
            Ok(Box::new(app::BrummApp::new(cc, core, window_size, sound)))
        }),
    );
    // The window is gone; the unsent messages still have to reach the relays.
    bridge::wait_for_drain();
    result.map_err(|err| anyhow::anyhow!("ui failed: {err}"))
}

fn profile_from_args(mut args: impl Iterator<Item = String>) -> Option<String> {
    while let Some(arg) = args.next() {
        if arg == PROFILE_FLAG {
            return args.next();
        }
        if let Some(value) = arg.strip_prefix("--profile=") {
            return Some(value.to_owned());
        }
    }
    None
}

fn data_dir(profile: &str) -> Result<PathBuf> {
    let dirs =
        directories::ProjectDirs::from("chat", "brumm", "brumm").context("no home directory")?;
    Ok(dirs.data_dir().join("profiles").join(profile))
}

fn window_icon() -> Option<egui::IconData> {
    let rgba = image::load_from_memory(ICON_PNG).ok()?.into_rgba8();
    #[cfg(target_os = "macos")]
    let rgba = padded_to_mac_grid(&rgba);
    let (width, height) = rgba.dimensions();
    Some(egui::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}

/// The Dock shows the running app's icon as set at runtime, not the bundle's `.icns`. A full-bleed
/// icon would look larger than every other app there, so it gets the same margin as the bundle icon.
#[cfg(target_os = "macos")]
fn padded_to_mac_grid(icon: &image::RgbaImage) -> image::RgbaImage {
    let (width, height) = icon.dimensions();
    let artwork_width = (width as f32 * MAC_ICON_ARTWORK_PER_CANVAS).round() as u32;
    let artwork_height = (height as f32 * MAC_ICON_ARTWORK_PER_CANVAS).round() as u32;
    let artwork = image::imageops::resize(
        icon,
        artwork_width,
        artwork_height,
        image::imageops::FilterType::Lanczos3,
    );
    let mut canvas = image::RgbaImage::new(width, height);
    image::imageops::overlay(
        &mut canvas,
        &artwork,
        i64::from((width - artwork_width) / 2),
        i64::from((height - artwork_height) / 2),
    );
    canvas
}

fn window_title(profile: &str) -> String {
    if profile == DEFAULT_PROFILE {
        "brumm".to_owned()
    } else {
        format!("brumm — {profile}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(raw: &[&str]) -> impl Iterator<Item = String> {
        raw.iter()
            .map(|arg| arg.to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn parses_profile_flag_forms() {
        assert_eq!(
            profile_from_args(args(&["--profile", "bob"])),
            Some("bob".into())
        );
        assert_eq!(
            profile_from_args(args(&["--profile=alice"])),
            Some("alice".into())
        );
        assert_eq!(profile_from_args(args(&[])), None);
    }
}
