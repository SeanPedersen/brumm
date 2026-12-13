//! iOS stand-in for the native file dialogs: the host app presents Apple's pickers
//! (`ios-egui/Host/FilePicker.swift`), and saved files go to the app's Documents folder, which
//! the Files app shows.
//!
//! `unsafe` is the one call into the host; only a local file path crosses it.

#![allow(unsafe_code)]

use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

use super::export_path::export_path;

/// `PATH_MAX` on iOS.
const PATH_CAPACITY: usize = 1024;
const HOME_VAR: &str = "HOME";
const EXPORT_DIR: &str = "Documents";

unsafe extern "C" {
    /// Blocks until the user decided, so never call it on the main thread. Writes at most
    /// `capacity` bytes of the chosen path and returns their count, 0 if cancelled.
    fn brumm_ios_pick_file(images_only: bool, path: *mut u8, capacity: usize) -> usize;
}

/// The only filter callers use is the image one.
pub fn pick_file(_title: &str, extensions: Option<&[&str]>) -> Option<PathBuf> {
    let mut path = vec![0u8; PATH_CAPACITY];
    // SAFETY: the pointer and length describe `path`; dialogs run on helper threads.
    let length =
        unsafe { brumm_ios_pick_file(extensions.is_some(), path.as_mut_ptr(), path.len()) };
    path.truncate(length);
    (!path.is_empty()).then(|| PathBuf::from(OsString::from_vec(path)))
}

pub fn save_file(_title: &str, file_name: String) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os(HOME_VAR)?).join(EXPORT_DIR);
    std::fs::create_dir_all(&dir)
        .inspect_err(|err| tracing::warn!(%err, "cannot create the export folder"))
        .ok()?;
    Some(export_path(&dir, &file_name, |path| path.exists()))
}
