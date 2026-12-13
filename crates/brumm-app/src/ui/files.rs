//! File dialogs (native ones run on helper threads so the UI never blocks; the browser uses
//! `web_files`) and the file/image
//! preparation that goes with them: reading an attachment, shrinking a profile photo, and
//! building a bubble-sized preview. JPEG previews are scaled during decode. Callers run
//! `prepare_chat_image` off the UI thread.

use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
};

use brumm_core::{
    api::ConversationId,
    wire::{MAX_AVATAR_BYTES, MAX_FILE_BYTES, MessageId},
};
use image::{DynamicImage, ImageEncoder, codecs::jpeg::JpegEncoder, imageops::FilterType};

/// Candidate avatar edge lengths, largest first; the first one that fits the size budget wins.
const AVATAR_EDGE_STEPS: [u32; 5] = [192, 160, 128, 96, 64];
const AVATAR_JPEG_QUALITY: u8 = 85;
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

/// No native file dialogs on iOS (spike): picking and saving report "cancelled".
#[cfg(target_os = "ios")]
mod native_dialog {
    use std::path::PathBuf;

    pub fn pick_file(_title: &str, _extensions: Option<&[&str]>) -> Option<PathBuf> {
        None
    }

    pub fn save_file(_title: &str, _file_name: String) -> Option<PathBuf> {
        None
    }
}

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
        let source = image::open(path).map_err(|err| format!("cannot open image: {err}"))?;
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
    let source =
        image::load_from_memory(bytes).map_err(|err| format!("cannot open image: {err}"))?;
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

const PASTED_IMAGE_STEM: &str = "pasted-image";
const PASTED_IMAGE_NAME: &str = "pasted-image.png";
const SHRINK_SCALES: [f32; 7] = [1.0, 0.75, 0.55, 0.4, 0.3, 0.2, 0.12];
const SHRUNK_JPEG_QUALITY: u8 = 85;
/// Longest edge of a chat image bubble, in logical pixels.
pub const IMAGE_BUBBLE_EDGE: f32 = 320.0;
/// Physical-pixel cap for a preview (a 3× display of the bubble). Above this the texture
/// costs RAM the bubble cannot show.
const PREVIEW_PIXEL_CAP: u32 = 960;
const PREVIEW_JPEG_QUALITY: u8 = 80;

/// Source pixel size, plus a display image when the original is larger than the bubble.
pub struct ChatImage {
    pub size: (u32, u32),
    /// Encoded preview. `None` when the original is already small enough to decode as-is.
    pub preview: Option<Vec<u8>>,
}

/// Longest edge of the texture, in physical pixels, for the current screen scale.
pub fn preview_max_edge(pixels_per_point: f32) -> u32 {
    let scaled = (IMAGE_BUBBLE_EDGE * pixels_per_point.max(1.0)).ceil() as u32;
    scaled.clamp(IMAGE_BUBBLE_EDGE as u32, PREVIEW_PIXEL_CAP)
}

/// Reads an image header and, when the photo is larger than `max_edge`, re-encodes a preview.
/// JPEG is scaled during the IDCT (1/2, 1/4 or 1/8), so a 4K photo never becomes a full-size
/// bitmap. The bitmap is dropped before this returns. `None` means the bytes are not an image.
pub fn prepare_chat_image(bytes: &[u8], max_edge: u32) -> Option<ChatImage> {
    let max_edge = max_edge.max(1);
    if bytes.starts_with(JPEG_MAGIC)
        && let Some(image) = prepare_jpeg(bytes, max_edge)
    {
        return Some(image);
    }
    prepare_generic(bytes, max_edge)
}

const JPEG_MAGIC: &[u8] = &[0xFF, 0xD8];

/// JPEG thumbnail via scaled IDCT. `None` means "not a JPEG we can scale"; the caller falls back.
fn prepare_jpeg(bytes: &[u8], max_edge: u32) -> Option<ChatImage> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    if width == 0 || height == 0 {
        return None;
    }
    if width.max(height) <= max_edge {
        return Some(ChatImage {
            size: (width, height),
            preview: None,
        });
    }
    if !matches!(
        info.pixel_format,
        jpeg_decoder::PixelFormat::RGB24 | jpeg_decoder::PixelFormat::L8
    ) {
        return None;
    }
    let (scaled_w, scaled_h) = decoder
        .scale(
            max_edge.min(u32::from(u16::MAX)) as u16,
            max_edge.min(u32::from(u16::MAX)) as u16,
        )
        .ok()?;
    let pixels = decoder.decode().ok()?;
    let decoded = image_from_jpeg(info.pixel_format, scaled_w, scaled_h, pixels)?;
    let (target_w, target_h) = fit_edge(width, height, max_edge);
    let resized = if decoded.width() == target_w && decoded.height() == target_h {
        decoded
    } else {
        decoded.thumbnail(target_w, target_h)
    };
    Some(ChatImage {
        size: (width, height),
        preview: Some(encode_preview(resized)?),
    })
}

fn image_from_jpeg(
    format: jpeg_decoder::PixelFormat,
    width: u16,
    height: u16,
    pixels: Vec<u8>,
) -> Option<DynamicImage> {
    let (width, height) = (u32::from(width), u32::from(height));
    match format {
        jpeg_decoder::PixelFormat::RGB24 => {
            image::RgbImage::from_raw(width, height, pixels).map(DynamicImage::ImageRgb8)
        }
        jpeg_decoder::PixelFormat::L8 => {
            image::GrayImage::from_raw(width, height, pixels).map(DynamicImage::ImageLuma8)
        }
        _ => None,
    }
}

fn fit_edge(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let scale = max_edge as f32 / width.max(height) as f32;
    let target_w = ((width as f32 * scale).round() as u32).max(1);
    let target_h = ((height as f32 * scale).round() as u32).max(1);
    (target_w, target_h)
}

fn prepare_generic(bytes: &[u8], max_edge: u32) -> Option<ChatImage> {
    let (width, height) = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    if width.max(height) <= max_edge {
        return Some(ChatImage {
            size: (width, height),
            preview: None,
        });
    }
    let (target_w, target_h) = fit_edge(width, height, max_edge);
    // Scope the decode so the full bitmap is freed before the preview is encoded.
    let resized = {
        let decoded = image::load_from_memory(bytes).ok()?;
        decoded.thumbnail(target_w, target_h)
    };
    let preview = encode_preview(resized)?;
    Some(ChatImage {
        size: (width, height),
        preview: Some(preview),
    })
}

/// glibc keeps a freed multi-megabyte image in the heap. Call this on the decode thread.
pub(crate) fn release_freed_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[allow(
        unsafe_code,
        reason = "FFI call to glibc malloc_trim, no memory-safety preconditions"
    )]
    unsafe {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        malloc_trim(0);
    }
}

/// JPEG for opaque photos, PNG when the source has alpha (a JPEG would turn it black).
fn encode_preview(image: DynamicImage) -> Option<Vec<u8>> {
    let mut encoded = Vec::new();
    let (width, height) = (image.width(), image.height());
    if image.color().has_alpha() {
        let rgba = image.into_rgba8();
        image::codecs::png::PngEncoder::new(&mut encoded)
            .write_image(
                rgba.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )
            .ok()?;
    } else {
        let rgb = image.into_rgb8();
        JpegEncoder::new_with_quality(&mut encoded, PREVIEW_JPEG_QUALITY)
            .write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
            .ok()?;
    }
    Some(encoded)
}

/// Clipboard pixels as an attachment: PNG when it fits the file limit, otherwise a shrunken JPEG.
pub fn attachment_from_pixels(image: &egui::ColorImage) -> Result<(String, Vec<u8>), String> {
    let [width, height] = image.size;
    let rgba = image::RgbaImage::from_raw(width as u32, height as u32, image.as_raw().to_vec())
        .ok_or_else(|| "cannot read pasted image".to_owned())?;
    attachment_from_decoded(DynamicImage::ImageRgba8(rgba))
}

/// Clipboard image file bytes (e.g. PNG) as an attachment, shrunk when over the file limit.
pub fn attachment_from_encoded(bytes: Vec<u8>) -> Result<(String, Vec<u8>), String> {
    if bytes.len() <= MAX_FILE_BYTES {
        return Ok((PASTED_IMAGE_NAME.to_owned(), bytes));
    }
    let decoded = image::load_from_memory(&bytes)
        .map_err(|err| format!("cannot read pasted image: {err}"))?;
    shrink_to_fit(&decoded, PASTED_IMAGE_STEM)
}

fn attachment_from_decoded(decoded: DynamicImage) -> Result<(String, Vec<u8>), String> {
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            decoded.as_bytes(),
            decoded.width(),
            decoded.height(),
            decoded.color().into(),
        )
        .map_err(|err| format!("cannot encode pasted image: {err}"))?;
    if png.len() <= MAX_FILE_BYTES {
        return Ok((PASTED_IMAGE_NAME.to_owned(), png));
    }
    shrink_to_fit(&decoded, PASTED_IMAGE_STEM)
}

/// Re-encodes as JPEG at progressively smaller sizes until it fits the file limit.
fn shrink_to_fit(source: &DynamicImage, stem: &str) -> Result<(String, Vec<u8>), String> {
    let rgb = DynamicImage::ImageRgb8(source.to_rgb8());
    for scale in SHRINK_SCALES {
        let width = ((rgb.width() as f32 * scale) as u32).max(1);
        let height = ((rgb.height() as f32 * scale) as u32).max(1);
        let resized = if scale < 1.0 {
            rgb.resize_exact(width, height, FilterType::Lanczos3)
        } else {
            rgb.clone()
        };
        let mut encoded = Vec::new();
        JpegEncoder::new_with_quality(&mut encoded, SHRUNK_JPEG_QUALITY)
            .write_image(
                resized.as_bytes(),
                width,
                height,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|err| format!("cannot encode image: {err}"))?;
        if encoded.len() <= MAX_FILE_BYTES {
            return Ok((format!("{stem}.jpg"), encoded));
        }
    }
    Err(format!(
        "image could not be shrunk below {}",
        format_size(MAX_FILE_BYTES)
    ))
}

/// Center-crops to a square and shrinks until the JPEG fits the avatar budget.
pub fn avatar_from_file(path: &Path) -> Result<Vec<u8>, String> {
    let source = image::open(path).map_err(|err| format!("cannot open image: {err}"))?;
    avatar_from_image(source)
}

pub fn avatar_from_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let source =
        image::load_from_memory(bytes).map_err(|err| format!("cannot open image: {err}"))?;
    avatar_from_image(source)
}

fn avatar_from_image(source: DynamicImage) -> Result<Vec<u8>, String> {
    let square = center_square(source);
    for edge in AVATAR_EDGE_STEPS {
        let resized = square
            .resize_exact(edge, edge, FilterType::Lanczos3)
            .to_rgb8();
        let mut encoded = Vec::new();
        let encoder = JpegEncoder::new_with_quality(&mut encoded, AVATAR_JPEG_QUALITY);
        encoder
            .write_image(resized.as_raw(), edge, edge, image::ExtendedColorType::Rgb8)
            .map_err(|err| format!("cannot encode image: {err}"))?;
        if encoded.len() <= MAX_AVATAR_BYTES {
            return Ok(encoded);
        }
    }
    Err("image could not be shrunk enough for a profile photo".to_owned())
}

fn center_square(image: DynamicImage) -> DynamicImage {
    let edge = image.width().min(image.height());
    let (x, y) = ((image.width() - edge) / 2, (image.height() - edge) / 2);
    image.crop_imm(x, y, edge, edge)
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
    fn oversized_images_are_shrunk_under_the_limit() {
        let noise = image::RgbImage::from_fn(1600, 1600, |x, y| {
            image::Rgb([((x * 7) ^ (y * 13)) as u8, (x * y) as u8, (x ^ y) as u8])
        });
        let (name, data) = shrink_to_fit(&DynamicImage::ImageRgb8(noise), "big").expect("shrinks");
        assert_eq!(name, "big.jpg");
        assert!(data.len() <= MAX_FILE_BYTES);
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

    fn encode_rgb(width: u32, height: u32) -> Vec<u8> {
        let pixels = image::RgbImage::from_pixel(width, height, image::Rgb([40, 90, 140]));
        let mut bytes = Vec::new();
        pixels
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("encode png");
        bytes
    }

    #[test]
    fn large_photos_become_a_bubble_sized_preview() {
        let bytes = encode_rgb(2000, 1000);
        let prepared = prepare_chat_image(&bytes, 320).expect("image");
        assert_eq!(prepared.size, (2000, 1000));
        let preview = prepared.preview.expect("downscaled");
        let (width, height) = image::ImageReader::new(Cursor::new(preview.as_slice()))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!((width, height), (320, 160));
        assert!(preview.len() < 64 * 1024);
    }

    #[test]
    fn large_jpegs_are_scaled_down_to_the_bubble() {
        let pixels = image::RgbImage::from_pixel(2000, 1000, image::Rgb([40, 90, 140]));
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, 85)
            .write_image(pixels.as_raw(), 2000, 1000, image::ExtendedColorType::Rgb8)
            .expect("encode jpeg");
        let prepared = prepare_chat_image(&bytes, 320).expect("image");
        assert_eq!(prepared.size, (2000, 1000));
        let preview = prepared.preview.expect("downscaled");
        assert!(preview.len() < bytes.len());
        let (width, height) = image::ImageReader::new(Cursor::new(preview.as_slice()))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!((width, height), (320, 160));
    }

    #[test]
    fn small_photos_keep_their_original_bytes() {
        let bytes = encode_rgb(64, 48);
        let prepared = prepare_chat_image(&bytes, 320).expect("image");
        assert_eq!(prepared.size, (64, 48));
        assert!(prepared.preview.is_none());
    }

    #[test]
    fn non_images_are_not_previews() {
        assert!(prepare_chat_image(b"not an image", 320).is_none());
    }
}
