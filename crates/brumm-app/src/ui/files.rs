//! File dialogs (native ones run on helper threads so the UI never blocks; the browser uses
//! `web_files`), clipboard files and reading an attachment. Image preparation is in `images`.

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
};

use brumm_core::{
    api::ConversationId,
    wire::{MAX_FILE_BYTES, MessageId},
};

#[cfg(any(target_os = "ios", test))]
mod export_path;
mod images;
#[cfg(target_os = "ios")]
mod ios_dialog;

pub(crate) use images::release_freed_heap;
pub use images::{
    ChatImage, IMAGE_BUBBLE_EDGE, attachment_from_encoded, attachment_from_pixels,
    avatar_from_bytes, avatar_from_file, prepare_chat_image, preview_max_edge,
};
use images::{decode_upright, open_upright, shrink_to_fit};

const IMAGE_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

/// Outcome of a dialog the user confirmed.
/// Whose photo a picked image becomes.
#[derive(Debug, Clone, Copy)]
pub enum AvatarTarget {
    Profile,
    Group(brumm_core::api::GroupId),
}

impl AvatarTarget {
    /// The command that sets (or, with empty bytes, removes) this photo.
    pub fn command(self, image: Vec<u8>) -> brumm_core::api::Command {
        match self {
            Self::Profile => brumm_core::api::Command::SetAvatar { image },
            Self::Group(group) => brumm_core::api::Command::SetGroupAvatar { group, image },
        }
    }
}

pub enum Picked {
    Attachment {
        conversation: ConversationId,
        path: PathBuf,
    },
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    Avatar(AvatarTarget, PathBuf),
    /// A photo chosen in the browser (bytes, no path).
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
    AvatarData(AvatarTarget, Vec<u8>),
    SaveAs {
        conversation: ConversationId,
        id: MessageId,
        path: PathBuf,
    },
    /// A file dropped in the browser, read asynchronously (there is no path to open).
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
    Dropped {
        conversation: ConversationId,
        name: String,
        data: Vec<u8>,
    },
    /// A failure to report to the user (the browser could not read a chosen file).
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
    Unavailable(&'static str),
}

pub struct FileDialogs {
    tx: Sender<Picked>,
    rx: Receiver<Picked>,
}

impl Default for FileDialogs {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx }
    }
}

impl FileDialogs {
    pub fn pick_attachment(&self, ctx: &egui::Context, conversation: ConversationId) {
        #[cfg(not(target_family = "wasm"))]
        self.spawn(ctx, move || {
            native_dialog::pick_file("Send file", None)
                .map(|path| Picked::Attachment { conversation, path })
        });
        #[cfg(target_family = "wasm")]
        self.pick_in_browser(ctx, None, move |name, data| Picked::Dropped {
            conversation,
            name,
            data,
        });
    }

    pub fn pick_avatar(&self, ctx: &egui::Context, target: AvatarTarget) {
        #[cfg(not(target_family = "wasm"))]
        self.spawn(ctx, move || {
            let title = match target {
                AvatarTarget::Profile => "Choose a profile photo",
                AvatarTarget::Group(_) => "Choose a group photo",
            };
            native_dialog::pick_file(title, Some(&IMAGE_EXTENSIONS))
                .map(|path| Picked::Avatar(target, path))
        });
        #[cfg(target_family = "wasm")]
        self.pick_in_browser(ctx, Some("image/*"), move |_name, data| {
            Picked::AvatarData(target, data)
        });
    }

    pub fn pick_save_path(
        &self,
        ctx: &egui::Context,
        conversation: ConversationId,
        id: MessageId,
        file_name: String,
    ) {
        #[cfg(not(target_family = "wasm"))]
        self.spawn(ctx, move || {
            native_dialog::save_file("Save file", file_name).map(|path| Picked::SaveAs {
                conversation,
                id,
                path,
            })
        });
        // The browser saves to its download folder; the worker answers with `Event::FileExport`.
        #[cfg(target_family = "wasm")]
        {
            let _ = self.tx.send(Picked::SaveAs {
                conversation,
                id,
                path: PathBuf::from(file_name),
            });
            ctx.request_repaint();
        }
    }

    /// A file dropped on the window. Natively it is opened by path later; in the browser its
    /// bytes are read in the background and arrive through [`Self::poll`].
    #[cfg(not(target_family = "wasm"))]
    pub fn take_dropped(
        &self,
        _ctx: &egui::Context,
        conversation: ConversationId,
        file: std::sync::Arc<dyn egui::DroppedFile + Send + Sync>,
        picked: &mut Vec<Picked>,
    ) {
        picked.push(Picked::Attachment {
            conversation,
            path: file.path().to_path_buf(),
        });
    }

    #[cfg(target_family = "wasm")]
    pub fn take_dropped(
        &self,
        ctx: &egui::Context,
        conversation: ConversationId,
        file: std::sync::Arc<dyn egui::DroppedFile + Send + Sync>,
        _picked: &mut Vec<Picked>,
    ) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let name = file.path().to_string_lossy().into_owned();
            let picked = match file.bytes_async().await {
                Ok(data) => Picked::Dropped {
                    conversation,
                    name,
                    data,
                },
                Err(_) => Picked::Unavailable("the browser could not read the dropped file"),
            };
            let _ = tx.send(picked);
            ctx.request_repaint();
        });
    }

    pub fn poll(&self) -> Vec<Picked> {
        self.rx.try_iter().collect()
    }

    #[cfg(not(target_family = "wasm"))]
    fn spawn(&self, ctx: &egui::Context, dialog: impl FnOnce() -> Option<Picked> + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            if let Some(picked) = dialog() {
                let _ = tx.send(picked);
                ctx.request_repaint();
            }
        });
    }

    #[cfg(target_family = "wasm")]
    fn pick_in_browser(
        &self,
        ctx: &egui::Context,
        accept: Option<&str>,
        picked: impl FnOnce(String, Vec<u8>) -> Picked + 'static,
    ) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        crate::web_files::pick(accept, move |result| {
            let _ = tx.send(match result {
                Ok((name, data)) => picked(name, data),
                Err(message) => Picked::Unavailable(message),
            });
            ctx.request_repaint();
        });
    }
}

#[cfg(target_os = "ios")]
use ios_dialog as native_dialog;

/// rfd's blocking dialogs, called on helper threads.
#[cfg(all(not(target_family = "wasm"), not(target_os = "ios")))]
mod native_dialog {
    use std::path::PathBuf;

    pub fn pick_file(title: &str, extensions: Option<&[&str]>) -> Option<PathBuf> {
        let mut dialog = rfd::FileDialog::new().set_title(title);
        if let Some(extensions) = extensions {
            dialog = dialog.add_filter("Images", extensions);
        }
        dialog.pick_file()
    }

    pub fn save_file(title: &str, file_name: String) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(title)
            .set_file_name(file_name)
            .save_file()
    }
}

pub fn is_image_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            IMAGE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
        })
}

/// Reads a file to send: its display name and bytes, rejecting anything over the size limit
/// before it is loaded.
pub fn read_attachment(path: &Path) -> Result<(String, Vec<u8>), String> {
    let metadata = std::fs::metadata(path).map_err(|err| format!("cannot read file: {err}"))?;
    if !metadata.is_file() {
        return Err("only files can be sent".to_owned());
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_owned();
    if metadata.len() > MAX_FILE_BYTES as u64 {
        if !is_image_name(&name) {
            return Err(format!(
                "file is too large (limit {})",
                format_size(MAX_FILE_BYTES)
            ));
        }
        let source = open_upright(path)?;
        return shrink_to_fit(
            &source,
            Path::new(&name)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("image"),
        );
    }
    let data = std::fs::read(path).map_err(|err| format!("cannot read file: {err}"))?;
    Ok((name, data))
}

/// A file the browser handed over as bytes (drag & drop). Same limits as [`read_attachment`].
pub fn attachment_from_dropped(name: String, bytes: &[u8]) -> Result<(String, Vec<u8>), String> {
    let name = if name.is_empty() {
        "file".to_owned()
    } else {
        name
    };
    if bytes.len() <= MAX_FILE_BYTES {
        return Ok((name, bytes.to_vec()));
    }
    if !is_image_name(&name) {
        return Err(format!(
            "file is too large (limit {})",
            format_size(MAX_FILE_BYTES)
        ));
    }
    let source = decode_upright(bytes).map_err(|err| format!("cannot open image: {err}"))?;
    let stem = Path::new(&name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("image");
    shrink_to_fit(&source, stem)
}

/// What a Ctrl+V found on the clipboard that egui itself cannot see.
#[cfg_attr(any(target_family = "wasm", target_os = "ios"), allow(dead_code))]
pub enum ClipboardItem {
    File(PathBuf),
    /// Encoded image bytes (PNG).
    Image(Vec<u8>),
}

#[cfg_attr(any(target_family = "wasm", target_os = "ios"), allow(dead_code))]
#[cfg(not(target_family = "wasm"))]
const URI_LIST_MIME: &str = "text/uri-list";
#[cfg_attr(any(target_family = "wasm", target_os = "ios"), allow(dead_code))]
#[cfg(not(target_family = "wasm"))]
const PNG_MIME: &str = "image/png";
#[cfg_attr(any(target_family = "wasm", target_os = "ios"), allow(dead_code))]
const FILE_URI_PREFIX: &str = "file://";

/// Files copied in a file manager or an image copied as PNG. On Wayland the compositor may offer no
/// data-control protocol (KDE), which arboard needs, so `wl-paste` is asked first there.
#[cfg(target_family = "wasm")]
pub fn clipboard_items() -> Vec<ClipboardItem> {
    Vec::new()
}

#[cfg(target_os = "ios")]
pub fn clipboard_items() -> Vec<ClipboardItem> {
    Vec::new()
}

#[cfg(all(not(target_family = "wasm"), not(target_os = "ios")))]
pub fn clipboard_items() -> Vec<ClipboardItem> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return wl_paste_items();
    }
    let files = arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.get().file_list())
        .unwrap_or_default();
    files.into_iter().map(ClipboardItem::File).collect()
}

#[cfg_attr(any(target_family = "wasm", target_os = "ios"), allow(dead_code))]
#[cfg(not(target_family = "wasm"))]
fn wl_paste_items() -> Vec<ClipboardItem> {
    if let Some(list) = wl_paste(URI_LIST_MIME) {
        let files: Vec<_> = String::from_utf8_lossy(&list)
            .lines()
            .filter_map(path_from_uri)
            .map(ClipboardItem::File)
            .collect();
        if !files.is_empty() {
            return files;
        }
    }
    wl_paste(PNG_MIME)
        .map(ClipboardItem::Image)
        .into_iter()
        .collect()
}

#[cfg_attr(any(target_family = "wasm", target_os = "ios"), allow(dead_code))]
#[cfg(not(target_family = "wasm"))]
fn wl_paste(mime: &str) -> Option<Vec<u8>> {
    let output = std::process::Command::new("wl-paste")
        .args(["--no-newline", "--type", mime])
        .output()
        .inspect_err(|err| tracing::warn!(%err, "wl-paste failed to start"))
        .ok()?;
    tracing::debug!(mime, status = %output.status, bytes = output.stdout.len(), stderr = %String::from_utf8_lossy(&output.stderr), "wl-paste");
    (output.status.success() && !output.stdout.is_empty()).then_some(output.stdout)
}

/// `file:///a/b%20c.png` -> `/a/b c.png`; comments and other schemes yield `None`.
#[cfg_attr(any(target_family = "wasm", target_os = "ios"), allow(dead_code))]
fn path_from_uri(line: &str) -> Option<PathBuf> {
    let encoded = line.trim().strip_prefix(FILE_URI_PREFIX)?;
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut input = encoded.bytes();
    while let Some(byte) = input.next() {
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let hex: Vec<u8> = input.by_ref().take(2).collect();
        let decoded = std::str::from_utf8(&hex)
            .ok()
            .and_then(|digits| u8::from_str_radix(digits, 16).ok())?;
        bytes.push(decoded);
    }
    Some(PathBuf::from(String::from_utf8(bytes).ok()?))
}

/// "1.4 MB", "820 KB", "12 B"
pub fn format_size(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    let bytes_f = bytes as f64;
    if bytes_f >= KIB * KIB {
        format!("{:.1} MB", bytes_f / (KIB * KIB))
    } else if bytes_f >= KIB {
        format!("{:.0} KB", bytes_f / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_images_by_extension() {
        assert!(is_image_name("Holiday.JPG"));
        assert!(!is_image_name("notes.txt"));
        assert!(!is_image_name("png"));
    }

    #[test]
    fn decodes_file_uris() {
        assert_eq!(
            path_from_uri("file:///home/a/b%20c.png\r"),
            Some(PathBuf::from("/home/a/b c.png"))
        );
        assert_eq!(path_from_uri("# comment"), None);
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(12), "12 B");
        assert_eq!(format_size(2048), "2 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MB");
    }
}
