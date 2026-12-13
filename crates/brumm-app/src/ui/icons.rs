//! Minimal line icons drawn as vector strokes on a 24×24 grid (like an SVG `viewBox`).
//! No font glyphs or rasterized assets, so they stay crisp at any scale and follow the theme colors.

use egui::{Color32, Painter, Pos2, Rect, Stroke, Vec2, vec2};
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

const GRID: f32 = 24.0;
const STROKE_WIDTH: f32 = 1.7;
const ARC_SEGMENTS: usize = 14;
const GRID_CENTER: Pos2 = Pos2::new(12.0, 12.0);

/// Maps grid coordinates into the target rect.
struct Canvas<'a> {
    painter: &'a Painter,
    rect: Rect,
    stroke: Stroke,
}

impl<'a> Canvas<'a> {
    fn new(painter: &'a Painter, rect: Rect, color: Color32) -> Self {
        let scale = rect.width().min(rect.height()) / GRID;
        Self {
            painter,
            rect,
            stroke: Stroke::new(STROKE_WIDTH * scale, color),
        }
    }

    fn scale(&self) -> f32 {
        self.rect.width().min(self.rect.height()) / GRID
    }

    fn map(&self, point: Pos2) -> Pos2 {
        self.rect.center() + (point - GRID_CENTER) * self.scale()
    }

    fn polyline(&self, points: &[Pos2]) {
        let mapped = points.iter().map(|&point| self.map(point)).collect();
        self.painter.add(egui::Shape::line(mapped, self.stroke));
    }
}

/// Appends an arc around `center` from `from` to `to` (radians, y points down).
fn arc_to(path: &mut Vec<Pos2>, center: Pos2, radius: f32, from: f32, to: f32) {
    for step in 0..=ARC_SEGMENTS {
        let angle = from + (to - from) * step as f32 / ARC_SEGMENTS as f32;
        path.push(center + radius * vec2(angle.cos(), angle.sin()));
    }
}

fn rotate_around_center(path: &mut [Pos2], angle: f32) {
    let (sin, cos) = angle.sin_cos();
    for point in path {
        let offset: Vec2 = *point - GRID_CENTER;
        *point = GRID_CENTER
            + vec2(
                offset.x * cos - offset.y * sin,
                offset.x * sin + offset.y * cos,
            );
    }
}

/// Paperclip: outer and inner loop of one wire, tilted 45°.
pub fn paperclip(painter: &Painter, rect: Rect, color: Color32) {
    let mut path = vec![Pos2::new(17.0, 7.0), Pos2::new(17.0, 16.0)];
    arc_to(&mut path, Pos2::new(12.5, 16.0), 4.5, 0.0, PI);
    path.push(Pos2::new(8.0, 6.0));
    arc_to(&mut path, Pos2::new(11.5, 6.0), 3.5, PI, TAU);
    path.push(Pos2::new(15.0, 15.0));
    arc_to(&mut path, Pos2::new(12.5, 15.0), 2.5, 0.0, PI);
    path.push(Pos2::new(10.0, 9.0));
    rotate_around_center(&mut path, FRAC_PI_4);
    Canvas::new(painter, rect, color).polyline(&path);
}

/// Paper plane flying right: a notched arrowhead plus the fold line from the notch toward the tip.
pub fn send_plane(painter: &Painter, rect: Rect, color: Color32) {
    let canvas = Canvas::new(painter, rect, color);
    let tip = Pos2::new(21.5, 12.0);
    let notch = Pos2::new(7.0, 12.0);
    canvas.polyline(&[tip, Pos2::new(3.0, 3.5), notch, Pos2::new(3.0, 20.5), tip]);
    canvas.polyline(&[notch, Pos2::new(13.0, 12.0)]);
}

/// Pencil: a tilted body with its tip at the lower left.
pub fn pencil(painter: &Painter, rect: Rect, color: Color32) {
    let canvas = Canvas::new(painter, rect, color);
    let outline = [
        Pos2::new(4.0, 20.0),
        Pos2::new(5.0, 15.5),
        Pos2::new(16.0, 4.5),
        Pos2::new(19.5, 8.0),
        Pos2::new(8.5, 19.0),
        Pos2::new(4.0, 20.0),
    ];
    canvas.polyline(&outline);
    canvas.polyline(&[Pos2::new(14.0, 6.5), Pos2::new(17.5, 10.0)]);
}

/// Reply: an arrow that turns back on itself.
pub fn reply(painter: &Painter, rect: Rect, color: Color32) {
    let canvas = Canvas::new(painter, rect, color);
    canvas.polyline(&[
        Pos2::new(10.0, 5.5),
        Pos2::new(4.0, 11.5),
        Pos2::new(10.0, 17.5),
    ]);
    canvas.polyline(&[
        Pos2::new(4.5, 11.5),
        Pos2::new(14.0, 11.5),
        Pos2::new(19.5, 14.0),
        Pos2::new(19.5, 19.0),
    ]);
}

/// Check mark.
pub fn check(painter: &Painter, rect: Rect, color: Color32) {
    Canvas::new(painter, rect, color).polyline(&[
        Pos2::new(4.5, 12.5),
        Pos2::new(9.5, 17.5),
        Pos2::new(19.5, 6.5),
    ]);
}

/// Outline of a telephone handset, earpiece at the top left.
const HANDSET: [Pos2; 26] = [
    Pos2::new(21.0, 16.5),
    Pos2::new(21.0, 19.5),
    Pos2::new(20.4, 20.6),
    Pos2::new(19.0, 21.0),
    Pos2::new(14.8, 20.2),
    Pos2::new(10.7, 17.9),
    Pos2::new(7.8, 15.3),
    Pos2::new(5.1, 12.4),
    Pos2::new(3.2, 8.4),
    Pos2::new(3.0, 5.0),
    Pos2::new(3.6, 3.6),
    Pos2::new(5.0, 3.0),
    Pos2::new(8.0, 3.0),
    Pos2::new(9.3, 3.8),
    Pos2::new(9.7, 5.6),
    Pos2::new(10.2, 7.3),
    Pos2::new(9.8, 8.9),
    Pos2::new(8.6, 10.2),
    Pos2::new(10.2, 12.4),
    Pos2::new(11.9, 14.3),
    Pos2::new(13.8, 15.4),
    Pos2::new(15.1, 14.2),
    Pos2::new(16.7, 13.8),
    Pos2::new(18.4, 14.3),
    Pos2::new(20.2, 14.7),
    Pos2::new(21.0, 16.5),
];

/// Telephone handset (call, accept).
pub fn phone(painter: &Painter, rect: Rect, color: Color32) {
    Canvas::new(painter, rect, color).polyline(&HANDSET);
}

/// Handset turned down (hang up, decline).
pub fn phone_down(painter: &Painter, rect: Rect, color: Color32) {
    let mut handset = HANDSET;
    rotate_around_center(&mut handset, 3.0 * FRAC_PI_4);
    Canvas::new(painter, rect, color).polyline(&handset);
}

/// Microphone: capsule, holder arc and stand.
pub fn mic(painter: &Painter, rect: Rect, color: Color32) {
    let canvas = Canvas::new(painter, rect, color);
    let mut capsule = Vec::new();
    arc_to(&mut capsule, Pos2::new(12.0, 6.0), 3.0, PI, TAU);
    arc_to(&mut capsule, Pos2::new(12.0, 10.0), 3.0, 0.0, PI);
    capsule.push(capsule[0]);
    canvas.polyline(&capsule);
    let mut holder = Vec::new();
    arc_to(&mut holder, Pos2::new(12.0, 10.0), 6.0, 0.0, PI);
    canvas.polyline(&holder);
    canvas.polyline(&[Pos2::new(12.0, 16.0), Pos2::new(12.0, 20.5)]);
    canvas.polyline(&[Pos2::new(8.5, 20.5), Pos2::new(15.5, 20.5)]);
}

/// Play: a filled triangle, nudged right so it looks centered in a round button.
pub fn play(painter: &Painter, rect: Rect, color: Color32) {
    let canvas = Canvas::new(painter, rect, color);
    let points = [
        Pos2::new(8.5, 5.5),
        Pos2::new(19.0, 12.0),
        Pos2::new(8.5, 18.5),
    ]
    .map(|point| canvas.map(point))
    .to_vec();
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

/// Pause: two filled bars.
pub fn pause(painter: &Painter, rect: Rect, color: Color32) {
    let canvas = Canvas::new(painter, rect, color);
    let radius = canvas.scale();
    for (left, right) in [(7.0, 10.5), (13.5, 17.0)] {
        let bar = Rect::from_min_max(
            canvas.map(Pos2::new(left, 6.0)),
            canvas.map(Pos2::new(right, 18.0)),
        );
        painter.rect_filled(bar, radius, color);
    }
}

/// Microphone struck through (muted).
pub fn mic_off(painter: &Painter, rect: Rect, color: Color32) {
    mic(painter, rect, color);
    Canvas::new(painter, rect, color).polyline(&[Pos2::new(4.0, 3.5), Pos2::new(20.0, 21.0)]);
}

/// Cog wheel (settings): toothed rim and hub.
pub fn cog(painter: &Painter, rect: Rect, color: Color32) {
    const TEETH: usize = 8;
    const OUTER_RADIUS: f32 = 9.5;
    const INNER_RADIUS: f32 = 7.0;
    const HUB_RADIUS: f32 = 3.0;
    /// Share of a tooth's angle taken by its flat top.
    const TOP_SHARE: f32 = 0.4;
    let canvas = Canvas::new(painter, rect, color);
    let tooth = TAU / TEETH as f32;
    let at = |angle: f32, radius: f32| GRID_CENTER + radius * vec2(angle.cos(), angle.sin());
    let mut rim = Vec::with_capacity(TEETH * 4 + 1);
    for index in 0..TEETH {
        let start = index as f32 * tooth;
        let top = tooth * TOP_SHARE;
        // Rising flank, flat top, falling flank, then the valley up to the next tooth.
        rim.push(at(start, INNER_RADIUS));
        rim.push(at(start + tooth * 0.1, OUTER_RADIUS));
        rim.push(at(start + tooth * 0.1 + top, OUTER_RADIUS));
        rim.push(at(start + tooth * 0.2 + top, INNER_RADIUS));
    }
    rim.push(rim[0]);
    canvas.polyline(&rim);
    let mut hub = Vec::new();
    arc_to(&mut hub, GRID_CENTER, HUB_RADIUS, 0.0, TAU);
    canvas.polyline(&hub);
}

/// Cross (✕).
pub fn close(painter: &Painter, rect: Rect, color: Color32) {
    let canvas = Canvas::new(painter, rect, color);
    canvas.polyline(&[Pos2::new(5.0, 5.0), Pos2::new(19.0, 19.0)]);
    canvas.polyline(&[Pos2::new(19.0, 5.0), Pos2::new(5.0, 19.0)]);
}

/// Smiley: outline, two eyes and a smile.
pub fn smiley(painter: &Painter, rect: Rect, color: Color32) {
    const FACE_RADIUS: f32 = 9.0;
    const EYE_RADIUS: f32 = 1.0;
    const SMILE_RADIUS: f32 = 5.0;
    const SMILE_HALF_SPAN: f32 = FRAC_PI_2 * 0.75;
    let canvas = Canvas::new(painter, rect, color);

    let mut face = Vec::new();
    arc_to(&mut face, GRID_CENTER, FACE_RADIUS, 0.0, TAU);
    canvas.polyline(&face);

    for eye in [Pos2::new(9.0, 9.5), Pos2::new(15.0, 9.5)] {
        painter.circle_filled(canvas.map(eye), EYE_RADIUS * canvas.scale() * 1.2, color);
    }

    let mut smile = Vec::new();
    arc_to(
        &mut smile,
        GRID_CENTER,
        SMILE_RADIUS,
        FRAC_PI_2 - SMILE_HALF_SPAN,
        FRAC_PI_2 + SMILE_HALF_SPAN,
    );
    canvas.polyline(&smile);
}

/// Clock: outline plus minute and hour hand ("still on its way").
pub fn clock(painter: &Painter, rect: Rect, color: Color32) {
    const FACE_RADIUS: f32 = 9.5;
    let canvas = Canvas::new(painter, rect, color);
    let mut face = Vec::new();
    arc_to(&mut face, GRID_CENTER, FACE_RADIUS, 0.0, TAU);
    canvas.polyline(&face);
    canvas.polyline(&[Pos2::new(12.0, 6.0), GRID_CENTER, Pos2::new(16.0, 14.5)]);
}

/// SVG assets for symbols no bundled font has (the system fonts differ per platform, iOS has none
/// loaded). Rendered by `egui_extras`' SVG loader and tinted with the caller's color.
pub mod svg {
    use egui::{Button, Color32, Image, ImageSource, Vec2, include_image};

    /// Three bars: the main menu.
    pub const MENU: ImageSource<'static> = include_image!("../../assets/icons/menu.svg");
    /// A cross: close or dismiss.
    pub const CLOSE: ImageSource<'static> = include_image!("../../assets/icons/close.svg");
    /// Check mark: a sent or delivered tick.
    pub const CHECK: ImageSource<'static> = include_image!("../../assets/icons/check.svg");
    /// Triangle with an exclamation mark: a failed delivery.
    pub const WARNING: ImageSource<'static> = include_image!("../../assets/icons/warning.svg");
    /// Three dots: a row's overflow menu.
    pub const MORE: ImageSource<'static> = include_image!("../../assets/icons/more.svg");

    /// Paints `source` into `rect`, tinted `color` (for custom-painted rows).
    pub fn paint(ui: &egui::Ui, source: ImageSource<'static>, rect: egui::Rect, color: Color32) {
        Image::new(source).tint(color).paint_at(ui, rect);
    }

    /// A button showing `source` at `size` points, tinted `color`.
    pub fn button(source: ImageSource<'static>, size: f32, color: Color32) -> Button<'static> {
        Button::image(
            Image::new(source)
                .fit_to_exact_size(Vec2::splat(size))
                .tint(color),
        )
    }
}
