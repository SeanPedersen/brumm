//! Emoji on iOS, drawn by CoreText. The system emoji font stores its bitmaps as `emjc`, which
//! egui's rasterizer cannot decode, so this takes over every cluster with emoji presentation,
//! and backs up egui for symbols that are text by default (✌) which none of its fonts have.
//!
//! `unsafe` is CoreText / CoreGraphics FFI only. The one input from outside is the cluster, which
//! may come from a peer's message: it is length-capped and handed over as a `CFString`.

#![allow(unsafe_code)]

use core::ptr::{self, NonNull};

use egui::{
    ColorImage, FontPriority, GlyphBitmap, GlyphRasterizer, GlyphRasterizerRequest, MAX_GLYPH_SIZE,
    RasterizedGlyph, has_emoji_presentation, vec2,
};
use objc2_core_foundation::{
    CFAttributedString, CFDictionary, CFIndex, CFRetained, CFString, CGFloat,
};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo};
use objc2_core_text::{CTFont, CTLine, kCTFontAttributeName};

const KEY: &str = "brumm::apple_emoji";
const FALLBACK_KEY: &str = "brumm::apple_emoji_fallback";
const FONT_NAME: &str = "AppleColorEmoji";
/// Above the longest standard emoji sequence; a longer cluster is left to egui.
const MAX_CLUSTER_BYTES: usize = 64;
/// Room for anti-aliased pixels around the typographic bounds.
const PADDING_PX: CGFloat = 2.0;
const BITS_PER_COMPONENT: usize = 8;
const BYTES_PER_PIXEL: usize = 4;

pub fn rasterizers() -> [GlyphRasterizer; 2] {
    [
        GlyphRasterizer::new(KEY, |request| {
            has_emoji_presentation(request.cluster)
                .then(|| rasterize(request))
                .flatten()
        })
        .with_priority(FontPriority::Highest),
        // Only asked about clusters that no installed font has.
        GlyphRasterizer::new(FALLBACK_KEY, |request| {
            in_emoji_font(request.cluster)
                .then(|| rasterize(request))
                .flatten()
        }),
    ]
}

fn rasterize(request: &GlyphRasterizerRequest<'_>) -> Option<RasterizedGlyph> {
    let size = CGFloat::from(request.font_size_px);
    if request.cluster.len() > MAX_CLUSTER_BYTES || !(size.is_finite() && size > 0.0) {
        return None;
    }
    let line = layout(request.cluster, size);
    let (mut ascent, mut descent) = (0.0, 0.0);
    // SAFETY: both out-pointers are live locals; a null leading is allowed.
    let advance = unsafe { line.typographic_bounds(&mut ascent, &mut descent, ptr::null_mut()) };

    let pen_x = PADDING_PX + CGFloat::from(request.subpixel_offset_px);
    let baseline_from_bottom = (descent + PADDING_PX).ceil();
    let width = pixel_length(pen_x + advance + PADDING_PX)?;
    let height = pixel_length(baseline_from_bottom + ascent + PADDING_PX)?;
    let rgba = draw(&line, [width, height], pen_x, baseline_from_bottom)?;

    Some(RasterizedGlyph {
        bitmap: GlyphBitmap {
            image: ColorImage::from_rgba_premultiplied([width, height], &rgba),
            offset_px: vec2(
                -PADDING_PX as f32,
                (baseline_from_bottom - height as CGFloat) as f32,
            ),
            is_color: true,
        },
        advance_px: advance as f32,
    })
}

fn emoji_font(size: CGFloat) -> CFRetained<CTFont> {
    let name = CFString::from_static_str(FONT_NAME);
    // SAFETY: a null matrix means identity.
    unsafe { CTFont::with_name(&name, size, ptr::null()) }
}

/// Whether the emoji font has the cluster's first character.
fn in_emoji_font(cluster: &str) -> bool {
    let Some(first) = cluster.chars().next() else {
        return false;
    };
    let mut units = [0u16; 2];
    let mut glyphs = [0u16; 2];
    let count = first.encode_utf16(&mut units).len();
    // SAFETY: both arrays hold at least `count` elements, and neither pointer is null.
    unsafe {
        emoji_font(PADDING_PX).glyphs_for_characters(
            NonNull::from(&mut units).cast(),
            NonNull::from(&mut glyphs).cast(),
            count as CFIndex,
        )
    }
}

fn layout(cluster: &str, size: CGFloat) -> CFRetained<CTLine> {
    let font = emoji_font(size);
    // SAFETY: an immutable constant exported by CoreText.
    let font_key = unsafe { kCTFontAttributeName };
    let attributes = CFDictionary::<CFString, CTFont>::from_slices(&[font_key], &[&font]);
    let text = CFString::from_str(cluster);
    // SAFETY: the dictionary maps the font attribute to a `CTFont`, the type CoreText expects.
    let attributed =
        unsafe { CFAttributedString::new(None, Some(&text), Some(attributes.as_opaque())) };
    let attributed = attributed.expect("CoreFoundation allocation");
    // SAFETY: `attributed` is a valid attributed string.
    unsafe { CTLine::with_attributed_string(&attributed) }
}

fn pixel_length(length: CGFloat) -> Option<usize> {
    let pixels = length.ceil();
    (pixels >= 1.0 && pixels <= MAX_GLYPH_SIZE as CGFloat).then_some(pixels as usize)
}

/// Premultiplied RGBA rows, top row first.
fn draw(
    line: &CTLine,
    [width, height]: [usize; 2],
    pen_x: CGFloat,
    baseline_from_bottom: CGFloat,
) -> Option<Vec<u8>> {
    let mut rgba = vec![0u8; width * height * BYTES_PER_PIXEL];
    let color_space = CGColorSpace::new_device_rgb()?;
    // SAFETY: `rgba` holds `height` rows of `width * BYTES_PER_PIXEL` bytes and outlives the
    // context, which is dropped before the buffer is read.
    let context = unsafe {
        CGBitmapContextCreate(
            rgba.as_mut_ptr().cast(),
            width,
            height,
            BITS_PER_COMPONENT,
            width * BYTES_PER_PIXEL,
            Some(&color_space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    CGContext::set_text_position(Some(&context), pen_x, baseline_from_bottom);
    // SAFETY: both objects are valid for the duration of the call.
    unsafe { line.draw(&context) };
    drop(context);
    Some(rgba)
}

#[cfg(test)]
mod tests {
    use egui::epaint::text::{FontDefinitions, Fonts, TextOptions};
    use egui::{Color32, FontFamily, FontId};

    use super::*;

    const FONT_SIZE_PX: f32 = 44.0;

    /// What the rasterizer at `index` of [`rasterizers`] draws for `cluster`.
    fn glyph_from(index: usize, cluster: &str) -> Option<RasterizedGlyph> {
        (rasterizers()[index].rasterize)(&GlyphRasterizerRequest {
            cluster,
            family: &FontFamily::Proportional,
            font_size_px: FONT_SIZE_PX,
            subpixel_offset_px: 0.0,
        })
    }

    fn glyph(cluster: &str) -> Option<RasterizedGlyph> {
        glyph_from(0, cluster)
    }

    #[test]
    fn emoji_are_drawn_in_color() {
        for cluster in ["😀", "👍🏽", "❤\u{FE0F}", "🇩🇪", "👨\u{200D}👩\u{200D}👧"]
        {
            let drawn = glyph(cluster).expect(cluster);
            let colored = drawn.bitmap.image.pixels.iter().any(|pixel: &Color32| {
                pixel.a() > 0 && (pixel.r() != pixel.g() || pixel.g() != pixel.b())
            });
            assert!(colored, "{cluster}");
            // One picture per cluster, not one per code point.
            assert!(drawn.advance_px < 1.5 * FONT_SIZE_PX, "{cluster}");
        }
    }

    #[test]
    fn egui_layout_takes_emoji_from_coretext() {
        let mut fonts = Fonts::new(TextOptions::default(), FontDefinitions::default());
        fonts.set_glyph_rasterizers(rasterizers().into());
        let galley = fonts.with_pixels_per_point(2.0).layout_no_wrap(
            "a😀✌".to_owned(),
            FontId::proportional(FONT_SIZE_PX / 2.0),
            Color32::WHITE,
        );
        let colored: Vec<bool> = galley.rows[0]
            .glyphs
            .iter()
            .map(|glyph| glyph.is_color)
            .collect();
        assert_eq!(colored, [false, true, true]);
    }

    #[test]
    fn the_fallback_draws_only_what_the_emoji_font_has() {
        assert!(glyph_from(1, "✌").is_some());
        assert!(glyph_from(1, "漢").is_none());
    }

    #[test]
    fn text_and_oversized_clusters_stay_with_egui() {
        let oversized = "👨\u{200D}".repeat(MAX_CLUSTER_BYTES);
        for cluster in ["a", "1", "✔", "♥", oversized.as_str()] {
            assert!(glyph(cluster).is_none(), "{cluster}");
        }
    }
}
