//! Image preparation: the bubble-sized preview (JPEG is scaled during decode), shrinking an
//! oversized photo and cropping a profile photo. Callers run `prepare_chat_image` off the UI
//! thread.
//!
//! Phone cameras store pixels sideways and tag the EXIF orientation, so every decode here applies
//! it and every size is the upright one (`egui_extras` does the same for originals it shows).

use std::{io::Cursor, path::Path};

use brumm_core::wire::{MAX_AVATAR_BYTES, MAX_FILE_BYTES};
use image::{
    DynamicImage, ImageDecoder, ImageEncoder, ImageReader, ImageResult, codecs::jpeg::JpegEncoder,
    imageops::FilterType, metadata::Orientation,
};

use super::format_size;

/// Candidate avatar edge lengths, largest first; the first one that fits the size budget wins.
const AVATAR_EDGE_STEPS: [u32; 5] = [192, 160, 128, 96, 64];
const AVATAR_JPEG_QUALITY: u8 = 85;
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
    let orientation = decoder
        .exif_data()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    if width.max(height) <= max_edge {
        return Some(ChatImage {
            size: upright((width, height), orientation),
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
    let mut resized = if decoded.width() == target_w && decoded.height() == target_h {
        decoded
    } else {
        decoded.thumbnail(target_w, target_h)
    };
    resized.apply_orientation(orientation);
    Some(ChatImage {
        size: upright((width, height), orientation),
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
    let mut header = decoder_for(bytes).ok()?;
    let orientation = header.orientation().ok()?;
    let (width, height) = header.dimensions();
    drop(header);
    if width == 0 || height == 0 {
        return None;
    }
    if width.max(height) <= max_edge {
        return Some(ChatImage {
            size: upright((width, height), orientation),
            preview: None,
        });
    }
    // The decoded image is already upright.
    let (width, height) = upright((width, height), orientation);
    let (target_w, target_h) = fit_edge(width, height, max_edge);
    // Scope the decode so the full bitmap is freed before the preview is encoded.
    let resized = {
        let decoded = decode_upright(bytes).ok()?;
        decoded.thumbnail(target_w, target_h)
    };
    let preview = encode_preview(resized)?;
    Some(ChatImage {
        size: (width, height),
        preview: Some(preview),
    })
}

fn decoder_for(bytes: &[u8]) -> ImageResult<impl ImageDecoder + '_> {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .into_decoder()
}

/// Width and height as seen once `orientation` is applied.
fn upright((width, height): (u32, u32), orientation: Orientation) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    }
}

/// Decodes with the EXIF orientation applied.
pub(super) fn decode_upright(bytes: &[u8]) -> ImageResult<DynamicImage> {
    let mut decoder = decoder_for(bytes)?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

pub(super) fn open_upright(path: &Path) -> Result<DynamicImage, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("cannot read file: {err}"))?;
    decode_upright(&bytes).map_err(|err| format!("cannot open image: {err}"))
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
    let decoded =
        decode_upright(&bytes).map_err(|err| format!("cannot read pasted image: {err}"))?;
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
pub(super) fn shrink_to_fit(
    source: &DynamicImage,
    stem: &str,
) -> Result<(String, Vec<u8>), String> {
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
    avatar_from_image(open_upright(path)?)
}

pub fn avatar_from_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let source = decode_upright(bytes).map_err(|err| format!("cannot open image: {err}"))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_images_are_shrunk_under_the_limit() {
        let noise = image::RgbImage::from_fn(1600, 1600, |x, y| {
            image::Rgb([((x * 7) ^ (y * 13)) as u8, (x * y) as u8, (x ^ y) as u8])
        });
        let (name, data) = shrink_to_fit(&DynamicImage::ImageRgb8(noise), "big").expect("shrinks");
        assert_eq!(name, "big.jpg");
        assert!(data.len() <= MAX_FILE_BYTES);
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

    /// A 2000×1000 JPEG, left half red and right half blue, tagged "turn 90° clockwise" the way
    /// a phone held upright tags its photos. Upright it is 1000×2000 with red on top.
    fn sideways_jpeg() -> Vec<u8> {
        /// A big-endian TIFF header and one IFD entry: orientation (0x0112), SHORT, value 6.
        const EXIF: &[u8] =
            b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        const SOI_LEN: usize = 2;
        let pixels = image::RgbImage::from_fn(2000, 1000, |x, _| {
            image::Rgb(if x < 1000 { [220, 0, 0] } else { [0, 0, 220] })
        });
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 90)
            .write_image(pixels.as_raw(), 2000, 1000, image::ExtendedColorType::Rgb8)
            .expect("encode jpeg");
        let mut app1 = vec![0xFF, 0xE1];
        app1.extend(u16::try_from(EXIF.len() + 2).unwrap().to_be_bytes());
        app1.extend(EXIF);
        jpeg.splice(SOI_LEN..SOI_LEN, app1);
        jpeg
    }

    fn assert_red_on_top(image: &DynamicImage) {
        let rgb = image.to_rgb8();
        let (x, height) = (rgb.width() / 2, rgb.height());
        let (top, bottom) = (
            rgb.get_pixel(x, height / 4),
            rgb.get_pixel(x, height * 3 / 4),
        );
        assert!(top[0] > top[2], "{top:?}");
        assert!(bottom[2] > bottom[0], "{bottom:?}");
    }

    #[test]
    fn previews_of_sideways_photos_are_upright() {
        let prepared = prepare_chat_image(&sideways_jpeg(), 320).expect("image");
        assert_eq!(prepared.size, (1000, 2000));
        let preview = image::load_from_memory(&prepared.preview.expect("downscaled")).unwrap();
        assert_eq!((preview.width(), preview.height()), (160, 320));
        assert_red_on_top(&preview);
    }

    #[test]
    fn the_fallback_decoder_and_profile_photos_are_upright_too() {
        let photo = sideways_jpeg();
        let prepared = prepare_generic(&photo, 320).expect("image");
        assert_eq!(prepared.size, (1000, 2000));
        let preview = image::load_from_memory(&prepared.preview.expect("downscaled")).unwrap();
        assert_red_on_top(&preview);
        let avatar = image::load_from_memory(&avatar_from_bytes(&photo).unwrap()).unwrap();
        assert_red_on_top(&avatar);
    }
}
