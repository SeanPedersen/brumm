//! The one C symbol the Xcode host calls (`ios-egui/`). `unsafe(no_mangle)` is the only unsafe
//! construct in the crate and is confined to this file.
//!
//! winit owns `UIApplicationMain` on iOS, so `brumm_egui_start` never returns while the app runs.

#![allow(unsafe_code)]

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::{
    app,
    bridge::{self, CoreBridge},
    logging, window_size,
};

const PROFILE: &str = "default";
const DATA_SUBDIR: &str = "Library/Application Support/brumm/profiles";
const HOME_VAR: &str = "HOME";

/// Runs the app. Called once from `main.swift`.
#[unsafe(no_mangle)]
pub extern "C" fn brumm_egui_start() {
    if let Err(err) = run() {
        eprintln!("brumm: {err:#}");
    }
}

fn run() -> Result<()> {
    let data_dir = data_dir()?;
    std::fs::create_dir_all(&data_dir).context("create data dir")?;
    let _log_guard = logging::init(&data_dir, logging::CORE_LOG);
    tracing::info!(data_dir = %data_dir.display(), "starting brumm (egui, iOS)");

    let (window_size, _) = window_size::WindowSize::load(&data_dir);
    // wgpu/Metal is the default renderer of this target.
    let options = eframe::NativeOptions {
        wgpu_options: wgpu_configuration(),
        ..Default::default()
    };
    let result = eframe::run_native(
        "brumm",
        options,
        Box::new(move |cc| {
            let sound = brumm_audio::Controls::new(data_dir.join(brumm_audio::settings::FILE_NAME));
            let core = CoreBridge::start(data_dir, sound.clone(), cc.egui_ctx.clone());
            Ok(Box::new(app::BrummApp::new(cc, core, window_size, sound)))
        }),
    );
    bridge::wait_for_drain();
    result.map_err(|err| anyhow::anyhow!("ui failed: {err}"))
}

/// `$HOME` is the app container on iOS (simulator and device).
fn data_dir() -> Result<PathBuf> {
    let home = std::env::var_os(HOME_VAR).context("no HOME")?;
    Ok(PathBuf::from(home).join(DATA_SUBDIR).join(PROFILE))
}

/// The simulator's Metal adapter offers one inter-stage variable fewer than wgpu's default
/// limits ask for, which fails device creation. Request exactly what the adapter supports.
fn wgpu_configuration() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.device_descriptor = std::sync::Arc::new(|adapter| eframe::wgpu::DeviceDescriptor {
        label: Some("brumm wgpu device"),
        required_limits: adapter.limits(),
        ..Default::default()
    });
    WgpuConfiguration {
        wgpu_setup: WgpuSetup::CreateNew(setup),
        ..Default::default()
    }
}
