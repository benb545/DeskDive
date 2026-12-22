//! Both native windows and the in-memory preview use premultiplied RGBA.

use cosmic_text::{
    Align, Attrs, Buffer, Color, Ellipsize, EllipsizeHeightLimit, FontSystem, Metrics, Shaping,
    SwashCache, Weight, Wrap,
};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

use super::caption::CaptionFrame;
use super::layout::PillPart;
use super::*;
use crate::i18n::{I18nCatalog, MsgKey};

mod caption;
pub(super) use caption::SCRIPT_FAMILIES;

const INK: Color = Color::rgb(244, 241, 234);
const ACCENT: Color = Color::rgb(217, 78, 40);
const GLASS_GLOW: Color = Color::rgb(125, 211, 252);
const GLASS_LINE: Color = Color::rgb(240, 249, 255);
const SOFT_SHADOW: Color = Color::rgb(15, 23, 42);
const DARK: Color = Color::rgba(20, 21, 24, 250);
const RIM: Color = Color::rgb(116, 116, 119);
const COAL: Color = Color::rgb(20, 21, 24);

// Font discovery scans the whole system. Share that immutable inventory
// between offscreen previews and the owner, keeping shaping caches local.
pub(super) fn font_system() -> FontSystem {
    static FONTS: std::sync::OnceLock<(String, cosmic_text::fontdb::Database)> =
        std::sync::OnceLock::new();
    let (locale, db) = FONTS.get_or_init(|| {
        let (locale, mut db) = FontSystem::new().into_locale_and_db();
        let families = if cfg!(target_os = "windows") {
            ["Segoe UI", "Arial"]
        } else if cfg!(target_os = "macos") {
            // fontdb lists SF Pro (SFNS.ttf) as "System Font".
            ["System Font", "Helvetica Neue"]
        } else {
            ["Noto Sans", "DejaVu Sans"]
        };
        for name in families {
            if db
                .faces()
                .any(|f| f.families.iter().any(|(family, _)| family == name))
            {
                db.set_sans_serif_family(name);
                break;
            }
        }
        (locale, db)
    });
    FontSystem::new_with_locale_and_db(locale.clone(), db.clone())
}

fn line_path(a: (f32, f32), b: (f32, f32)) -> Option<Path> {
    let mut p = PathBuilder::new();
    p.move_to(a.0, a.1);
    p.line_to(b.0, b.1);
    p.finish()
}

// Apple's dark-material palette. Text and glyphs sit on a translucent fill.
pub(super) const TEXT: Color = Color::rgb(245, 245, 247);
pub(super) const TEXT_2: Color = Color::rgba(235, 235, 245, 158);
pub(super) const SYSTEM_RED: Color = Color::rgb(255, 69, 58);
pub(super) const SYSTEM_ORANGE: Color = Color::rgb(255, 159, 10);
pub(super) const SYSTEM_YELLOW: Color = Color::rgb(255, 214, 10);
pub(super) const SYSTEM_GREEN: Color = Color::rgb(48, 209, 88);
pub(super) const SYSTEM_BLUE: Color = Color::rgb(10, 132, 255);
pub(super) const SYSTEM_GRAY: Color = Color::rgb(142, 142, 147);

/// The Pill and Quick Panel fill. Over a native blur it only deepens the
/// material; elsewhere it stands alone and stays nearly opaque.
pub(super) fn material_tint(material: bool) -> Color {
    if material {
        Color::rgba(20, 20, 22, 96)
    } else {
        Color::rgba(30, 30, 32, 242)
    }
}

/// Fill the whole pixmap with one continuous-corner surface and return it.
pub(super) fn surface(pixels: &mut Pixmap, radius_px: u32, material: bool) -> Option<Path> {
    let b = Rect {
        x: 0,
        y: 0,
        width: pixels.width(),
        height: pixels.height(),
    };
    let path = squircle(b, radius_px as f32)?;
    fill(pixels, &path, material_tint(material));
    Some(path)
}

/// An opaque mask of the same surface, for a native material view.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
// Only the macOS backend has a native material to mask.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn surface_mask(width: u32, height: u32, radius_px: u32) -> Option<Pixmap> {
    let mut mask = Pixmap::new(width, height)?;
    let path = squircle(
        Rect {
            x: 0,
            y: 0,
            width,
            height,
        },
        radius_px as f32,
    )?;
    fill(&mut mask, &path, Color::rgb(255, 255, 255));
    Some(mask)
}

/// A rounded rectangle with continuous ("squircle") corners, after Figma's
/// corner smoothing. The curvature eases into each straight edge instead
/// of jumping at a circular arc. A capsule keeps its circular ends.
pub(super) fn squircle(b: Rect, radius: f32) -> Option<Path> {
    const SMOOTHING: f32 = 0.6;
    let (x, y, w, h) = (b.x as f32, b.y as f32, b.width as f32, b.height as f32);
    if w <= 0. || h <= 0. {
        return None;
    }
    let budget = w.min(h) / 2.;
    let r = radius.clamp(0., budget);
    if r <= 0. {
        let mut p = PathBuilder::new();
        p.push_rect(tiny_skia::Rect::from_xywh(x, y, w, h)?);
        return p.finish();
    }
    let smoothing = SMOOTHING.min(budget / r - 1.).max(0.);
    let p_len = ((1. + smoothing) * r).min(budget);
    let arc = 90. * (1. - smoothing);
    let section = (arc / 2.).to_radians().sin() * r * std::f32::consts::SQRT_2;
    let alpha = ((90. - arc) / 2.).to_radians();
    let p3_p4 = r * (alpha / 2.).tan();
    let beta = (45. * smoothing).to_radians();
    let c = p3_p4 * beta.cos();
    let d = c * beta.tan();
    let bb = ((p_len - section - c - d) / 3.).max(0.);
    let a = 2. * bb;
    let k = 4. / 3. * (arc.to_radians() / 4.).tan() * r;
    // One corner in a local frame: u runs along the incoming edge, v along
    // the outgoing one, both from the corner point.
    let corner = |path: &mut PathBuilder, (cx, cy): (f32, f32), u: (f32, f32), v: (f32, f32)| {
        let at = |lu: f32, lv: f32| (cx + lu * u.0 + lv * v.0, cy + lu * u.1 + lv * v.1);
        let p1 = (-p_len + a + bb + c, d);
        let p2 = (-d, p_len - a - bb - c);
        let pts = [
            at(-p_len + a, 0.),
            at(-p_len + a + bb, 0.),
            at(p1.0, p1.1),
            at(p1.0 + k * alpha.cos(), p1.1 + k * alpha.sin()),
            at(p2.0 - k * alpha.sin(), p2.1 - k * alpha.cos()),
            at(p2.0, p2.1),
            at(p2.0 + d, p2.1 + c),
            at(p2.0 + d, p2.1 + bb + c),
            at(0., p_len),
        ];
        let start = at(-p_len, 0.);
        path.line_to(start.0, start.1);
        for seg in pts.chunks(3) {
            path.cubic_to(seg[0].0, seg[0].1, seg[1].0, seg[1].1, seg[2].0, seg[2].1);
        }
    };
    let mut path = PathBuilder::new();
    path.move_to(x + p_len, y);
    corner(&mut path, (x + w, y), (1., 0.), (0., 1.));
    corner(&mut path, (x + w, y + h), (0., 1.), (-1., 0.));
    corner(&mut path, (x, y + h), (-1., 0.), (0., -1.));
    corner(&mut path, (x, y), (0., -1.), (1., 0.));
    path.close();
    path.finish()
}


/// Interaction state the Pill paints but layout does not depend on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PillLook {
    pub hover: Option<PillPart>,
    pub pressed: Option<PillPart>,
    /// A phase that dims the Pill and makes its body inert.
    pub disabled: bool,
    /// The last command failed and the session paused.
    pub error: bool,
    /// The user is dragging the Pill.
    pub lifted: bool,
    /// A native material blurs the desktop behind the Pill.
    pub material: bool,
}

#[derive(Clone, Copy, Default)]
pub(super) struct ButtonState {
    pub hover: bool,
    pub pressed: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Tone {
    Neutral,
    Destructive,
    Primary,
}

const STOP_GLYPH: Color = Color::rgb(255, 105, 97);

fn mid(r: Rect, y: f32) -> (f32, f32) {
    (r.x as f32 + r.width as f32 / 2., y)
}

/// A filled control: a circle, a capsule or, with `radius`, a rounded rectangle.
pub(super) fn button_shape(
    p: &mut Pixmap,
    r: Rect,
    tone: Tone,
    state: ButtonState,
    dim: f32,
    radius: f32,
) {
    let fill_color = match tone {
        Tone::Neutral => Color::rgba(
            255,
            255,
            255,
            if state.pressed {
                64
            } else if state.hover {
                44
            } else {
                26
            },
        ),
        Tone::Destructive => Color::rgba(
            255,
            69,
            58,
            if state.pressed {
                112
            } else if state.hover {
                84
            } else {
                56
            },
        ),
        Tone::Primary => {
            if state.pressed {
                Color::rgb(0, 106, 218)
            } else if state.hover {
                Color::rgb(56, 156, 255)
            } else {
                SYSTEM_BLUE
            }
        }
    };
    if let Some(path) = squircle(r, radius) {
        fill(p, &path, alpha(fill_color, dim));
    }
}

pub(super) fn button(p: &mut Pixmap, r: Rect, tone: Tone, state: ButtonState, dim: f32) {
    button_shape(p, r, tone, state, dim, r.height.min(r.width) as f32 / 2.);
}

/// Pill glyphs on a 16 LU grid, centered on the given point.
pub(super) mod glyph {
    use super::*;

    fn line(p: &mut Pixmap, points: &[(f32, f32)], color: Color, width: f32) {
        let mut path = PathBuilder::new();
        path.move_to(points[0].0, points[0].1);
        for &(x, y) in &points[1..] {
            path.line_to(x, y);
        }
        if let Some(path) = path.finish() {
            stroke(p, &path, color, width);
        }
    }

    pub fn ring(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        if let Some(path) = PathBuilder::from_circle(x, y, 5. * s) {
            stroke(p, &path, color, 1.6 * s);
        }
    }

    pub fn stop(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        // Snap to whole pixels so the square stays crisp at 1x.
        let side = (11. * s).round();
        let r = Rect {
            x: (x - side / 2.).round() as i32,
            y: (y - side / 2.).round() as i32,
            width: side as u32,
            height: side as u32,
        };
        if let Some(path) = squircle(r, 3. * s) {
            fill(p, &path, color);
        }
    }

    pub fn play(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        // Optical center: the triangle's centroid sits a third from its base.
        let (w, h) = (9. * s, 11. * s);
        let left = x - w * 0.4;
        let mut path = PathBuilder::new();
        path.move_to(left, y - h / 2.);
        path.line_to(left + w, y);
        path.line_to(left, y + h / 2.);
        path.close();
        if let Some(path) = path.finish() {
            fill(p, &path, color);
            p.stroke_path(
                &path,
                &super::paint(color),
                &Stroke {
                    width: 2. * s,
                    line_join: LineJoin::Round,
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }
    }

    pub fn pause(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        for dx in [-2.75, 2.75] {
            line(
                p,
                &[(x + dx * s, y - 5. * s), (x + dx * s, y + 5. * s)],
                color,
                3. * s,
            );
        }
    }

    pub fn wave(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        for (dx, h) in [(-6.4, 2.5), (-3.2, 5.), (0., 7.), (3.2, 4.5), (6.4, 2.)] {
            line(
                p,
                &[(x + dx * s, y - h * s), (x + dx * s, y + h * s)],
                color,
                2.2 * s,
            );
        }
    }

    pub fn mic_off(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        line(p, &[(x, y - 5. * s), (x, y - 1. * s)], color, 4.4 * s);
        line(
            p,
            &[
                (x - 5. * s, y - 1.5 * s),
                (x - 4. * s, y + 2. * s),
                (x, y + 4. * s),
                (x + 4. * s, y + 2. * s),
                (x + 5. * s, y - 1.5 * s),
            ],
            color,
            1.6 * s,
        );
        line(p, &[(x, y + 4. * s), (x, y + 7. * s)], color, 1.6 * s);
        line(
            p,
            &[(x - 6. * s, y - 6. * s), (x + 6. * s, y + 6. * s)],
            Color::rgb(30, 30, 32),
            4. * s,
        );
        line(
            p,
            &[(x - 6. * s, y - 6. * s), (x + 6. * s, y + 6. * s)],
            TEXT,
            1.6 * s,
        );
    }

    pub fn activity(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        if let Some(halo) = PathBuilder::from_circle(x, y, 7.5 * s) {
            fill(p, &halo, alpha(color, 0.28));
        }
        if let Some(dot) = PathBuilder::from_circle(x, y, 4.5 * s) {
            fill(p, &dot, color);
        }
    }

    pub fn alert(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        if let Some(dot) = PathBuilder::from_circle(x, y, 7.5 * s) {
            fill(p, &dot, color);
        }
        line(p, &[(x, y - 3.8 * s), (x, y + 0.8 * s)], TEXT, 2. * s);
        if let Some(dot) = PathBuilder::from_circle(x, y + 3.6 * s, 1.15 * s) {
            fill(p, &dot, TEXT);
        }
    }

    /// A pencil pointing down-left, drawn as body, tip and eraser.
    pub fn pencil(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        let d = (std::f32::consts::FRAC_1_SQRT_2, -std::f32::consts::FRAC_1_SQRT_2);
        let n = (std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2);
        let k = 1.15 * s;
        let at = |t: f32, w: f32| (x + (t * d.0 + w * n.0) * k, y + (t * d.1 + w * n.1) * k);
        let half = 1.6;
        let mut body = PathBuilder::new();
        let pts = [at(-3.4, -half), at(4.2, -half), at(4.2, half), at(-3.4, half), at(-6.6, 0.)];
        body.move_to(pts[0].0, pts[0].1);
        for pt in &pts[1..] {
            body.line_to(pt.0, pt.1);
        }
        body.close();
        if let Some(path) = body.finish() {
            fill(p, &path, color);
        }
        let mut cap = PathBuilder::new();
        let pts = [at(5.4, -half), at(6.6, -half), at(6.6, half), at(5.4, half)];
        cap.move_to(pts[0].0, pts[0].1);
        for pt in &pts[1..] {
            cap.line_to(pt.0, pt.1);
        }
        cap.close();
        if let Some(path) = cap.finish() {
            fill(p, &path, color);
        }
    }
}

/// Width of one unwrapped label at `size_pt` points.
pub(super) fn text_width(fonts: &mut FontSystem, text: &str, size: f32, weight: Weight) -> u32 {
    let mut buffer = Buffer::new_empty(Metrics::new(size, size * 1.3));
    buffer.set_size(None, None);
    buffer.set_wrap(Wrap::None);
    buffer.set_text(
        text,
        &Attrs::new().weight(weight),
        Shaping::Advanced,
        Some(Align::Left),
    );
    buffer.shape_until_scroll(fonts, false);
    buffer
        .layout_runs()
        .map(|r| r.line_w.ceil() as u32)
        .max()
        .unwrap_or(0)
}

/// Pill label size: 13 pt.
pub(super) const LABEL_PT: f32 = 13.;
/// Space between the Pill's label and a notice after it, in points.
pub(super) const NOTICE_GAP: f32 = 8.;

pub(super) fn label_width(fonts: &mut FontSystem, text: &str, s: f32, weight: Weight) -> u32 {
    text_width(fonts, text, LABEL_PT * s, weight)
}

/// The Pill's running label for each phase.
pub(super) fn phase_label(phase: Option<HudPhase>) -> MsgKey {
    use MsgKey::*;
    match phase {
        Some(HudPhase::Thinking) => PhaseThinking,
        Some(HudPhase::Locating) => PhaseLocating,
        Some(HudPhase::Moving) => PhaseMoving,
        Some(HudPhase::Clicking) => PhaseClicking,
        Some(HudPhase::Dragging) => PhaseDragging,
        Some(HudPhase::Scrolling) => PhaseScrolling,
        Some(HudPhase::Typing) => PhaseTyping,
        Some(HudPhase::Checking) => PhaseChecking,
        Some(HudPhase::Compacting) => PhaseCompacting,
        None => StatusRunning,
    }
}

/// The Pill's label for a state. `error` marks a pause after a failed command.
pub(super) fn state_label(
    state: &PillState,
    phase: Option<HudPhase>,
    error: bool,
    muted: bool,
) -> MsgKey {
    use MsgKey::*;
    match state {
        PillState::Editing | PillState::Reviewing(_) => StatusEditing,
        PillState::Listening if muted => StatusMicMuted,
        PillState::Listening => StatusListening,
        PillState::Paused if error => CliLabelError,
        PillState::Paused => StatusPausedShort,
        PillState::Running => phase_label(phase),
        PillState::Ready => StatusReady,
        PillState::Terminated => StatusStopped,
    }
}

pub(super) fn label_size(
    fonts: &mut FontSystem,
    text: &str,
    s: f32,
    area: Rect,
    index: bool,
) -> (u32, u32) {
    let px = |n: f32| (n * s).round() as u32;
    let (pad, min, weight) = if index {
        (px(8.), px(28.), Weight::BOLD)
    } else {
        (px(10.), px(32.), Weight::NORMAL)
    };
    let natural = if index {
        measure_text(fonts, text, None, s, weight).0
    } else {
        crate::i18n::measure_width(fonts, text, 14. * s).ceil() as u32
    };
    let w = (natural + pad * 2).max(min).min(px(320.)).min(area.width);
    let (_, h) = measure_text(
        fonts,
        text,
        Some(w.saturating_sub(pad * 2).max(1)),
        s,
        weight,
    );
    (w, (h + px(8.)).max(min).min(area.height))
}

pub struct RenderedScene {
    pub canvas: Pixmap,
    pub pill: Pixmap,
    pub layout: PillLayout,
}

pub(super) struct Renderer {
    pub(super) fonts: FontSystem,
    cache: SwashCache,
    pub(super) displays: Vec<crate::desktop::MonitorInfo>,
    recording_type: Option<RecordingType>,
    /// Caption word rasters by text, scale and height.
    words: std::collections::HashMap<(String, u32, u32), caption::WordRaster>,
    /// Whether a script's own face is installed.
    families: std::collections::HashMap<&'static str, bool>,
    /// The space between caption words at a scale.
    caption_gap: Option<(f32, f32)>,
}

#[derive(Clone, Copy)]
struct RecordingType {
    scale: f32,
    digit: f32,
    colon: f32,
}

impl RecordingType {
    fn measure(fonts: &mut FontSystem, scale: f32) -> Self {
        let size = scale * 12. / 14.;
        // Reserve the 00:00 run once. Some system sans faces have proportional
        // figures, so give every digit the widest advance in that face.
        let sample = wrap_text(fonts, "00:00\n0123456789\n:", None, size, Weight::MEDIUM);
        let mut runs = sample.layout_runs();
        let width = runs.next().map_or(0., |run| run.line_w);
        let digits = runs.next().into_iter().flat_map(|run| run.glyphs);
        let colon = runs.next().map_or(0., |run| run.line_w);
        let digit = digits.fold((width - colon) / 4., |w, g| w.max(g.w));
        Self {
            scale,
            digit,
            colon,
        }
    }
}

fn paint(color: Color) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.r(), color.g(), color.b(), color.a());
    paint
}

pub(super) fn stroke(pixels: &mut Pixmap, path: &Path, color: Color, width: f32) {
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixels.stroke_path(path, &paint(color), &stroke, Transform::identity(), None);
}

fn outline(canvas: &mut Pixmap, path: &Path, scale: f32) {
    stroke(canvas, path, alpha(COAL, 0.9), 3.5 * scale);
    stroke(canvas, path, INK, 1.5 * scale);
}

pub(super) fn fill(pixels: &mut Pixmap, path: &Path, color: Color) {
    pixels.fill_path(
        path,
        &paint(color),
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

pub(super) fn rounded(b: Rect, radius: f32) -> Option<Path> {
    let (x, y, w, h) = (b.x as f32, b.y as f32, b.width as f32, b.height as f32);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.min(w.min(h) * 0.5);
    let mut p = PathBuilder::new();
    let d = r * 0.44771525;
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.cubic_to(x + w - d, y, x + w, y + d, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.cubic_to(x + w, y + h - d, x + w - d, y + h, x + w - r, y + h);
    p.line_to(x + r, y + h);
    p.cubic_to(x + d, y + h, x, y + h - d, x, y + h - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + d, x + d, y, x + r, y);
    p.close();
    p.finish()
}

fn inset(b: Rect, dx: u32, dy: u32) -> Rect {
    Rect {
        x: b.x.saturating_add_unsigned(dx),
        y: b.y.saturating_add_unsigned(dy),
        width: b.width.saturating_sub(2 * dx),
        height: b.height.saturating_sub(2 * dy),
    }
}

fn raster(bounds: Rect) -> Result<Pixmap, OverlayError> {
    Pixmap::new(bounds.width, bounds.height)
        .ok_or_else(|| OverlayError::Backend(format!("pixmap {bounds:?}")))
}

fn arrow(a: (f32, f32), b: (f32, f32), scale: f32) -> Option<Path> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx.hypot(dy);
    if len < 1.0 {
        return PathBuilder::from_circle(a.0, a.1, 2.0);
    }
    let (ux, uy) = (dx / len, dy / len);
    let head = (0.42 * len).min(14.0 * scale);
    let mut p = PathBuilder::new();
    p.move_to(a.0, a.1);
    p.line_to(b.0, b.1);
    for side in [-0.55, 0.55] {
        p.move_to(b.0, b.1);
        p.line_to(b.0 - head * (ux + side * uy), b.1 - head * (uy - side * ux));
    }
    p.finish()
}

/// Source-over compositing into the premultiplied tiny-skia byte buffer.
pub(super) fn draw_text(
    (fonts, cache): (&mut FontSystem, &mut SwashCache),
    pixels: &mut Pixmap,
    b: Rect,
    text: &str,
    color: Color,
    style: (f32, Weight, Align),
    keep_end: bool,
) -> i32 {
    if b.width == 0 || b.height == 0 || text.is_empty() {
        return 0;
    }
    let (size, weight, align) = style;
    let mut buffer = Buffer::new_empty(Metrics::new(size, b.height as f32));
    buffer.set_size(Some(b.width as f32), Some(b.height as f32));
    buffer.set_wrap(Wrap::None);
    let limit = EllipsizeHeightLimit::Lines(1);
    buffer.set_ellipsize(if keep_end {
        Ellipsize::Start(limit)
    } else {
        Ellipsize::End(limit)
    });
    buffer.set_text(
        text.lines().next().unwrap_or_default(),
        &Attrs::new().weight(weight),
        Shaping::Advanced,
        Some(align),
    );
    buffer.shape_until_scroll(fonts, false);
    let width = buffer
        .layout_runs()
        .next()
        .map_or(0, |r| r.line_w.ceil() as i32);
    draw_buffer((fonts, cache), pixels, b, color, &mut buffer);
    width
}

fn wrap_text(
    fonts: &mut FontSystem,
    text: &str,
    width: Option<u32>,
    scale: f32,
    weight: Weight,
) -> Buffer {
    let mut buffer = Buffer::new_empty(Metrics::new(14. * scale, 20. * scale));
    buffer.set_size(width.map(|value| value as f32), None);
    buffer.set_wrap(Wrap::WordOrGlyph);
    buffer.set_text(
        text,
        &Attrs::new().weight(weight),
        Shaping::Advanced,
        Some(Align::Left),
    );
    buffer.shape_until_scroll(fonts, false);
    buffer
}

pub(super) fn measure_text(
    fonts: &mut FontSystem,
    text: &str,
    width: Option<u32>,
    scale: f32,
    weight: Weight,
) -> (u32, u32) {
    wrap_text(fonts, text, width, scale, weight)
        .layout_runs()
        .fold((0, 0), |(w, _), r| {
            (
                w.max(r.line_w.ceil() as u32),
                (r.line_top + r.line_height).ceil() as u32,
            )
        })
}

pub(super) fn draw_buffer(
    (fonts, cache): (&mut FontSystem, &mut SwashCache),
    pixels: &mut Pixmap,
    b: Rect,
    color: Color,
    buffer: &mut Buffer,
) {
    let (pw, ph) = (pixels.width() as i32, pixels.height() as i32);
    let dst = pixels.data_mut();
    buffer.draw(fonts, cache, color, |x, y, w, h, c| {
        for py in y..y + h as i32 {
            for px in x..x + w as i32 {
                let (dx, dy) = (b.x + px, b.y + py);
                if px < 0
                    || py < 0
                    || px >= b.width as i32
                    || py >= b.height as i32
                    || !(0..pw).contains(&dx)
                    || !(0..ph).contains(&dy)
                {
                    continue;
                }
                let i = 4 * (dy as usize * pw as usize + dx as usize);
                // cosmic-text replaces the requested alpha with glyph coverage.
                let alpha = u32::from(c.a()) * u32::from(color.a()) / 255;
                for (d, s) in dst[i..i + 4].iter_mut().zip([c.r(), c.g(), c.b(), 255]) {
                    *d = ((u32::from(s) * alpha + u32::from(*d) * (255 - alpha) + 127) / 255) as u8;
                }
            }
        }
    });
}

impl Renderer {
    pub(super) fn new() -> Self {
        Self {
            fonts: font_system(),
            cache: SwashCache::new(),
            displays: vec![],
            recording_type: None,
            words: Default::default(),
            families: Default::default(),
            caption_gap: None,
        }
    }

    fn text(
        &mut self,
        pixels: &mut Pixmap,
        b: Rect,
        text: &str,
        color: Color,
        style: (f32, Weight, Align),
        keep_end: bool,
    ) -> i32 {
        draw_text(
            (&mut self.fonts, &mut self.cache),
            pixels,
            b,
            text,
            color,
            style,
            keep_end,
        )
    }

    #[cfg(test)]
    pub(super) fn render(
        &mut self,
        scene: &Scene,
        workspace: Rect,
        dock: Rect,
        presentation: &HudPresentation,
        top_offset: u32,
    ) -> Result<RenderedScene, OverlayError> {
        let layout = PillLayout::live_with_fonts(
            scene,
            dock,
            HudOptions {
                top_offset,
                ..Default::default()
            },
            presentation,
            &mut self.fonts,
        );
        let canvas = self.annotations(scene, workspace, presentation, layout.scale)?;
        let pill = self.pill(&scene.pill, &layout, "", None)?;
        Ok(RenderedScene {
            canvas,
            pill,
            layout,
        })
    }

    fn scale_at(&self, (x, y): (i32, i32), fallback: f32) -> f32 {
        self.displays
            .iter()
            .find(|m| m.bounds.contains(x, y))
            .map_or(fallback, |m| (m.scale_factor as f32).clamp(0.5, 3.))
    }

    // Physical displays need not tile their bounding rectangle. Only clear
    // scanline spans in gaps that a new path could have crossed.
    fn clip_outputs(&self, pixels: &mut Pixmap, workspace: Rect, damage: &[Rect]) {
        if self.displays.len() < 2 {
            return;
        }
        let stride = pixels.width() as usize;
        for rect in damage {
            let end = rect.x as usize + rect.width as usize;
            for row in rect.y as usize..rect.y as usize + rect.height as usize {
                let y = workspace.y + row as i32;
                let mut x = rect.x as usize;
                for m in &self.displays {
                    if !m.bounds.contains(m.bounds.x, y) {
                        continue;
                    }
                    let left = (m.bounds.x - workspace.x).max(0) as usize;
                    if left > x {
                        pixels.pixels_mut()[row * stride + x..row * stride + left.min(end)]
                            .fill(tiny_skia::PremultipliedColorU8::TRANSPARENT);
                    }
                    x = x.max(left + m.bounds.width as usize);
                    if x >= end {
                        break;
                    }
                }
                if x < end {
                    pixels.pixels_mut()[row * stride + x..row * stride + end]
                        .fill(tiny_skia::PremultipliedColorU8::TRANSPARENT);
                }
            }
        }
    }

    fn area(&self, workspace: Rect, (x, y): (i32, i32)) -> Rect {
        let b = self
            .displays
            .iter()
            .find(|m| m.bounds.contains(x, y))
            .map_or(workspace, |m| m.bounds);
        let b = layout::intersection(b, workspace).unwrap_or(workspace);
        Rect {
            x: b.x - workspace.x,
            y: b.y - workspace.y,
            ..b
        }
    }

    fn marker(
        &mut self,
        marks: &mut Marks<'_>,
        workspace: Rect,
        point: (i32, i32),
        text: &str,
        color: Color,
        occupied: &mut Vec<Rect>,
    ) {
        let s = marks.scale;
        let area = self.area(workspace, point);
        let (width, height) = label_size(&mut self.fonts, text, s, area, true);
        let x = point.0 - workspace.x;
        let y = point.1 - workspace.y;
        let (w, h) = (width as i32, height as i32);
        let gap = (27. * s).round() as i32;
        let candidates = [
            (x - w / 2, y - h - gap),
            (x - w / 2, y + gap),
            (x + gap, y - h / 2),
            (x - w - gap, y - h / 2),
        ];
        let position = |(x, y): (i32, i32)| Rect {
            x: x.clamp(area.x, area.x + (area.width - width) as i32),
            y: y.clamp(area.y, area.y + (area.height - height) as i32),
            width,
            height,
        };
        let b = candidates
            .into_iter()
            .map(position)
            .find(|b| {
                !b.contains(x, y)
                    && !occupied
                        .iter()
                        .any(|r| layout::intersection(*b, *r).is_some())
            })
            .unwrap_or_else(|| position(candidates[0]));
        occupied.push(b);
        if let Some(path) = rounded(b, height as f32 * 0.5) {
            marks.mark(&path, 2.);
            fill(marks.pixels, &path, DARK);
            stroke(marks.pixels, &path, color, 1.5 * s);
            self.wrapped(
                marks.pixels,
                inset(b, (8. * s).round() as u32, 0),
                text,
                s,
                Weight::BOLD,
                Align::Center,
            );
        }
    }

    fn previews(
        &mut self,
        canvas: &mut Pixmap,
        workspace: Rect,
        steps: &[ConfirmPreview],
        scale: f32,
        numbered: bool,
    ) {
        let local = |(x, y): (i32, i32)| {
            (
                (x - workspace.x) as f32 + 0.5,
                (y - workspace.y) as f32 + 0.5,
            )
        };
        let ends = |step: &ConfirmPreview| match step.geometry {
            PreviewGeometry::Target(t) => (t.point, t.point),
            PreviewGeometry::Drag { from, to } => (from, to),
        };
        for pair in steps.windows(2) {
            let from = local(ends(&pair[0]).1);
            let to = local(ends(&pair[1]).0);
            if let Some(path) = line_path(from, to) {
                let mut style = Stroke {
                    dash: tiny_skia::StrokeDash::new(vec![5. * scale, 4. * scale], 0.),
                    ..Default::default()
                };
                for (width, color) in [(3.5, alpha(COAL, 0.9)), (1.5, ACCENT)] {
                    style.width = width * scale;
                    canvas.stroke_path(&path, &paint(color), &style, Transform::identity(), None);
                }
            }
        }
        let mut marks = Marks {
            pixels: canvas,
            damage: vec![],
            scale,
        };
        let mut occupied = Vec::new();
        for step in steps {
            let scale = self.scale_at(ends(step).1, scale);
            marks.scale = scale;
            let mut draw = |path: Option<Path>, width: f32| {
                if let Some(path) = path {
                    stroke(marks.pixels, &path, alpha(COAL, 0.9), (width + 2.) * scale);
                    stroke(marks.pixels, &path, ACCENT, width * scale);
                }
            };
            match step.geometry {
                PreviewGeometry::Target(HudTarget {
                    bounds: Some(b), ..
                }) => {
                    draw(
                        rounded(
                            Rect {
                                x: b.x - workspace.x,
                                y: b.y - workspace.y,
                                ..b
                            },
                            4. * scale,
                        ),
                        2.,
                    );
                }
                PreviewGeometry::Drag { from, to } => {
                    let (x, y) = local(from);
                    let (u, v) = local(to);
                    let len = (u - x).hypot(v - y);
                    if len > 5. * scale {
                        let t = 5. * scale / len;
                        draw(
                            arrow((x + t * (u - x), y + t * (v - y)), (u, v), scale),
                            2.5,
                        );
                    }
                    draw(PathBuilder::from_circle(x, y, 5. * scale), 2.5);
                }
                _ => {}
            }
            let point = ends(step).1;
            let (x, y) = local(point);
            draw(PathBuilder::from_circle(x, y, 21. * scale), 2.5);
            if numbered && let Some(index) = step.step_index {
                let label = match step.label.as_deref().filter(|t| !t.trim().is_empty()) {
                    Some(t) => format!("{index}  {t}"),
                    None => index.to_string(),
                };
                self.marker(&mut marks, workspace, point, &label, ACCENT, &mut occupied);
            }
        }
    }
    pub(super) fn annotations(
        &mut self,
        scene: &Scene,
        workspace: Rect,
        presentation: &HudPresentation,
        scale: f32,
    ) -> Result<Pixmap, OverlayError> {
        let mut canvas = raster(workspace)?;
        if let HudPresentation::Trusted(TrustedPresentation::DesktopReview {
            preview: Some(preview),
            ..
        }) = presentation
        {
            self.previews(
                &mut canvas,
                workspace,
                std::slice::from_ref(preview),
                scale,
                false,
            );
        }
        if let HudPresentation::DryRun(steps) = presentation {
            self.previews(&mut canvas, workspace, steps, scale, true);
        }
        if !matches!(presentation, HudPresentation::None)
            || matches!(scene.pill, PillState::Reviewing(_))
        {
            self.clip_outputs(
                &mut canvas,
                workspace,
                &[Rect {
                    x: 0,
                    y: 0,
                    ..workspace
                }],
            );
            return Ok(canvas);
        }
        // Annotation sizes and coordinates are physical desktop pixels. Lines
        // follow the scale factor of the display under each shape.
        let display = |(x, y): (f32, f32)| (workspace.x + x as i32, workspace.y + y as i32);
        let pos = |p: NormPoint| -> Result<_, OverlayError> {
            let (x, y) = p
                .to_pixel(scene.bounds)
                .map_err(|e| OverlayError::Backend(e.to_string()))?;
            Ok((
                (i64::from(x) - i64::from(workspace.x)) as f32 + 0.5,
                (i64::from(y) - i64::from(workspace.y)) as f32 + 0.5,
            ))
        };
        for shape in &scene.shapes {
            let (path, lines) = match shape {
                OverlayShape::Circle { center, radius_px } => {
                    let (x, y) = pos(*center)?;
                    if !radius_px.is_finite() || *radius_px <= 0.0 {
                        return Err(OverlayError::Backend(format!("radius_px {radius_px}")));
                    }
                    let lines = self.scale_at(display((x, y)), 1.);
                    (PathBuilder::from_circle(x, y, *radius_px as f32), lines)
                }
                OverlayShape::Box { bounds } => {
                    let middle = (
                        bounds.x.saturating_add((bounds.width / 2) as i32),
                        bounds.y.saturating_add((bounds.height / 2) as i32),
                    );
                    let lines = self.scale_at(middle, 1.);
                    let local = Rect {
                        x: bounds.x.saturating_sub(workspace.x),
                        y: bounds.y.saturating_sub(workspace.y),
                        ..*bounds
                    };
                    (rounded(local, 6. * lines), lines)
                }
                OverlayShape::Arrow { from, to } => {
                    let from = pos(*from)?;
                    let lines = self.scale_at(display(from), 1.);
                    (arrow(from, pos(*to)?, lines), lines)
                }
                OverlayShape::Label { at, text } => {
                    let (x, y) = pos(*at)?;
                    let anchor = (workspace.x + x as i32, workspace.y + y as i32);
                    let scale = self.scale_at(anchor, scale);
                    let area = self.area(workspace, anchor);
                    let (width, height) = label_size(&mut self.fonts, text, scale, area, false);
                    let b = Rect {
                        x: (x as i32).clamp(area.x, area.x + (area.width - width) as i32),
                        y: (y as i32).clamp(area.y, area.y + (area.height - height) as i32),
                        width,
                        height,
                    };
                    if let Some(bg) = rounded(b, 9. * scale) {
                        fill(&mut canvas, &bg, DARK);
                        stroke(&mut canvas, &bg, RIM, scale);
                        self.wrapped(
                            &mut canvas,
                            inset(b, (10. * scale).round() as u32, 0),
                            text,
                            scale,
                            Weight::NORMAL,
                            Align::Center,
                        );
                    }
                    continue;
                }
            };
            let path = path.ok_or_else(|| OverlayError::Backend("annotation path".into()))?;
            outline(&mut canvas, &path, lines);
        }
        Ok(canvas)
    }

    fn recording_mark(
        &mut self,
        p: &mut Pixmap,
        layout: &PillLayout,
        mark: &layout::RecordingMark,
    ) {
        let s = layout.scale;
        let px = |n: f32| (n * s).round() as u32;
        let metrics = match self.recording_type {
            Some(m) if m.scale == s => m,
            _ => {
                let m = RecordingType::measure(&mut self.fonts, s);
                self.recording_type = Some(m);
                m
            }
        };
        let (x, y) = if let Some(card) = &layout.card {
            let summary = card.summary;
            let bottom = summary.y as f32 + summary.height as f32 - card.overflow as f32;
            (
                summary.x as f32 + summary.width as f32 + 12. * s,
                (summary.y as f32 + 10. * s).min(bottom - 8. * s),
            )
        } else {
            // A second line under the status label: a red dot and the time.
            (layout.status.x as f32 + 3. * s, p.height() as f32 - 13. * s)
        };
        if mark.paused {
            for dx in [-1.75, 1.75] {
                let x = x + dx * s;
                stroke(
                    p,
                    &line_path((x, y - 3. * s), (x, y + 3. * s)).unwrap(),
                    SYSTEM_YELLOW,
                    1.75 * s,
                );
            }
        } else {
            fill(p, &PathBuilder::from_circle(x, y, 3.5 * s).unwrap(), SYSTEM_RED);
        }
        let mut cell = Rect {
            x: (x + 8. * s).round() as i32,
            y: (y - 8. * s).round() as i32,
            width: 0,
            height: px(16.),
        };
        let mut left = cell.x as f32;
        for (i, byte) in mark.elapsed.bytes().enumerate() {
            let advance = if byte == b':' {
                metrics.colon
            } else {
                metrics.digit
            };
            cell.x = left.round() as i32;
            cell.width = advance.ceil() as u32;
            self.text(
                p,
                cell,
                &mark.elapsed[i..i + 1],
                TEXT_2,
                (12. * s, Weight::MEDIUM, Align::Center),
                false,
            );
            left += advance;
        }
    }

    pub(super) fn pill(
        &mut self,
        state: &PillState,
        layout: &PillLayout,
        command: &str,
        phase: Option<HudPhase>,
    ) -> Result<Pixmap, OverlayError> {
        self.pill_with(state, layout, command, phase, None, PillLook::default())
    }

    /// `command` is the draft while editing and the heard speech while
    /// listening. `notice` is a line shown after the state label, such as the
    /// start of a compaction summary.
    pub(super) fn pill_with(
        &mut self,
        state: &PillState,
        layout: &PillLayout,
        command: &str,
        phase: Option<HudPhase>,
        notice: Option<&str>,
        look: PillLook,
    ) -> Result<Pixmap, OverlayError> {
        self.pill_frame(state, layout, command, phase, notice, look, None)
    }

    /// The Pill with a live caption in place of its label, if there is one.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn pill_frame(
        &mut self,
        state: &PillState,
        layout: &PillLayout,
        command: &str,
        phase: Option<HudPhase>,
        notice: Option<&str>,
        look: PillLook,
        caption: Option<&CaptionFrame>,
    ) -> Result<Pixmap, OverlayError> {
        use MsgKey::*;
        // A caption never shows over the editor or a muted microphone.
        let caption = caption.filter(|_| *state != PillState::Editing && !layout.muted);
        let s = layout.scale;
        let c = I18nCatalog::new(layout.locale);
        let mut p = raster(layout.bounds)?;
        let Some(shape) = surface(&mut p, layout.radius(), look.material) else {
            return Ok(p);
        };
        let state_of = |part| ButtonState {
            hover: look.hover == Some(part),
            pressed: look.pressed == Some(part),
        };
        if !look.disabled && layout.card.is_none() {
            let body = state_of(PillPart::Body);
            if body.pressed || body.hover || look.lifted {
                let a = if body.pressed || look.lifted { 22 } else { 12 };
                fill(&mut p, &shape, Color::rgba(255, 255, 255, a));
            }
        }
        if let Some(card) = &layout.card {
            self.card(&mut p, state, layout, card, look);
        } else {
            let dim = if look.disabled { 0.4 } else { 1. };
            let ink = alpha(TEXT, dim);
            let x = 22. * s;
            let center = p.height() as f32 / 2.;
            // The leading glyph stays centered when a recording line is below.
            let y = if layout.recording.is_some() {
                center
            } else {
                layout.status.height as f32 / 2.
            };
            let error = look.error && *state == PillState::Paused;
            let key = state_label(state, phase, error, layout.muted);
            match state {
                PillState::Editing => glyph::pencil(&mut p, (x, y), s, ink),
                PillState::Listening if layout.muted => {
                    glyph::mic_off(&mut p, (x, y), s, alpha(TEXT_2, dim));
                }
                PillState::Listening if caption.is_some() => {
                    self.wake_icon(&mut p, (x, y), s, caption.unwrap(), dim);
                }
                PillState::Listening => {
                    let heard = !command.is_empty();
                    glyph::wave(&mut p, (x, y), s, alpha(if heard { SYSTEM_GREEN } else { TEXT }, dim));
                }
                PillState::Paused if error => {
                    glyph::alert(&mut p, (x, y), s, alpha(SYSTEM_RED, dim));
                }
                PillState::Paused => glyph::pause(&mut p, (x, y), s, alpha(SYSTEM_YELLOW, dim)),
                PillState::Running => {
                    glyph::activity(&mut p, (x, y), s, alpha(SYSTEM_ORANGE, dim));
                }
                PillState::Ready => glyph::ring(&mut p, (x, y), s, alpha(TEXT, 0.85 * dim)),
                PillState::Terminated => glyph::stop(&mut p, (x, y), s, SYSTEM_GRAY),
                PillState::Reviewing(_) => {}
            }
            let size = LABEL_PT * s;
            match (state, layout.editor) {
                (PillState::Editing, Some(r)) => {
                    let pending = command.is_empty();
                    // The placeholder starts after the caret, not under it.
                    let field = if pending {
                        let inset = (4. * s).round() as i32;
                        Rect {
                            x: r.x + inset,
                            width: r.width.saturating_sub(inset as u32),
                            ..r
                        }
                    } else {
                        r
                    };
                    let width = self.text(
                        &mut p,
                        field,
                        if pending { c.text(PlaceholderInput) } else { command },
                        if pending { TEXT_2 } else { TEXT },
                        (size, Weight::NORMAL, Align::Left),
                        !pending,
                    );
                    let caret = r.x + if pending { 0 } else { width.min(r.width as i32) };
                    if let Some(cursor) = tiny_skia::Rect::from_xywh(
                        caret as f32,
                        y - 8. * s,
                        (1.5 * s).max(1.),
                        16. * s,
                    ) {
                        p.fill_rect(cursor, &paint(SYSTEM_BLUE), Transform::identity(), None);
                    }
                }
                (PillState::Listening, _)
                    if !layout.muted && !command.is_empty() && caption.is_none() =>
                {
                    self.text(
                        &mut p,
                        layout.status,
                        command,
                        TEXT,
                        (size, Weight::MEDIUM, Align::Right),
                        true,
                    );
                }
                _ => {
                    // The caption takes the label's place, cross-fading.
                    let shown = 1. - caption.map_or(0., |c| c.presence);
                    let label = if shown > 0.004 {
                        self.text(
                            &mut p,
                            layout.status,
                            c.text(key),
                            alpha(
                                if *state == PillState::Terminated { alpha(TEXT, 0.72) } else { ink },
                                shown,
                            ),
                            (size, Weight::SEMIBOLD, Align::Left),
                            false,
                        )
                    } else {
                        0
                    };
                    // A notice follows the label as secondary text and keeps
                    // its start; the end gives way to an ellipsis.
                    if let Some(notice) = notice
                        .filter(|n| !n.trim().is_empty())
                        .filter(|_| shown > 0.004)
                    {
                        let r = layout.status;
                        let x = r.x + label + (NOTICE_GAP * s).round() as i32;
                        let rest = Rect {
                            x,
                            width: (r.x + r.width as i32 - x).max(0) as u32,
                            ..r
                        };
                        self.text(
                            &mut p,
                            rest,
                            notice,
                            alpha(alpha(TEXT_2, dim), shown),
                            (size, Weight::NORMAL, Align::Left),
                            false,
                        );
                    }
                }
            }
            if let Some(frame) = caption {
                self.caption(&mut p, layout, frame);
            }
            if *state != PillState::Editing
                && let Some(r) = layout.editor
            {
                let b = if look.disabled { ButtonState::default() } else { state_of(PillPart::Edit) };
                button(&mut p, r, Tone::Neutral, b, dim);
                glyph::pencil(&mut p, mid(r, center), s, ink);
            }
            if let Some(r) = layout.resume {
                let b = state_of(PillPart::Resume);
                if *state == PillState::Terminated {
                    button(&mut p, r, Tone::Primary, b, 1.);
                    // Glyph and label share the capsule's optical center
                    // line; the glyph is sized to the label's cap height.
                    let glyph_x = r.x as f32 + 18. * s;
                    glyph::play(&mut p, (glyph_x, center), 0.8 * s, TEXT);
                    let lx = r.x + (29. * s).round() as i32;
                    let label = Rect {
                        x: lx,
                        width: (r.x + r.width as i32 - lx).max(0) as u32,
                        ..r
                    };
                    self.text(
                        &mut p,
                        label,
                        c.text(BtnStart),
                        TEXT,
                        (size, Weight::SEMIBOLD, Align::Left),
                        false,
                    );
                } else {
                    button(&mut p, r, Tone::Neutral, b, dim);
                    glyph::play(&mut p, mid(r, center), s, ink);
                }
            }
        }
        if let Some(mark) = &layout.recording {
            self.recording_mark(&mut p, layout, mark);
        }
        if let Some(r) = layout.stop {
            button(&mut p, r, Tone::Destructive, state_of(PillPart::Stop), 1.);
            glyph::stop(&mut p, mid(r, r.y as f32 + r.height as f32 / 2.), s, STOP_GLYPH);
        }
        Ok(p)
    }

    fn card(
        &mut self,
        p: &mut Pixmap,
        state: &PillState,
        layout: &PillLayout,
        card: &layout::CardLayout,
        look: PillLook,
    ) {
        let s = layout.scale;
        let px = |n: f32| (s * n).round() as u32;
        let c = I18nCatalog::new(layout.locale);
        let b = Rect {
            x: 0,
            y: 0,
            ..layout.bounds
        };
        let bottom = (card.summary.y as u32 + card.summary.height).saturating_sub(card.overflow);
        let pinned = card.summary.y as u32 + px(20.) <= bottom;
        let mut write = |p: &mut Pixmap, b: Rect, text: &str, color, weight, size| {
            let mut buffer = wrap_text(&mut self.fonts, text, Some(b.width), size, weight);
            let mut viewport = b;
            if !pinned || b == card.summary {
                viewport.y -= card.scroll as i32;
            }
            let top = if pinned && b == card.summary {
                card.summary.y
            } else {
                px(14.) as i32
            };
            let start = viewport.y.max(top);
            let end = (viewport.y + viewport.height as i32).min(bottom as i32);
            if end <= start {
                return;
            }
            let mut scroll = buffer.scroll();
            scroll.vertical = (start - viewport.y) as f32;
            viewport.y = start;
            viewport.height = (end - start) as u32;
            buffer.set_size(Some(b.width as f32), Some(viewport.height as f32));
            buffer.set_scroll(scroll);
            buffer.shape_until_scroll(&mut self.fonts, false);
            draw_buffer(
                (&mut self.fonts, &mut self.cache),
                p,
                viewport,
                color,
                &mut buffer,
            );
        };
        write(
            p,
            layout.status,
            &card.title,
            TEXT,
            Weight::SEMIBOLD,
            s * 16. / 14.,
        );
        write(p, card.summary, &card.detail, TEXT_2, Weight::NORMAL, s);
        if card.overflow > 0 {
            let top = px(54.);
            let height =
                (card.summary.y as u32 + card.summary.height).saturating_sub(card.overflow + top);
            let thumb = height as f32 * height as f32 / (height + card.overflow) as f32;
            let y =
                top as f32 + (height as f32 - thumb) * card.scroll as f32 / card.overflow as f32;
            if let Some(path) = squircle(
                Rect {
                    x: (b.width - px(8.)) as i32,
                    y: y as i32,
                    width: px(3.).max(2),
                    height: thumb.max(1.) as u32,
                },
                1.5 * s,
            ) {
                fill(p, &path, alpha(TEXT, 0.3));
            }
        }
        if let Some(timer) = card.timer
            && let Some(secs) = state.review_seconds(Instant::now())
        {
            self.text(
                p,
                timer,
                &c.format_auto_cancel(secs),
                TEXT_2,
                (13. * s, Weight::MEDIUM, Align::Left),
                false,
            );
        }
        let state_of = |part| ButtonState {
            hover: look.hover == Some(part),
            pressed: look.pressed == Some(part),
        };
        for (r, label, tone, part) in [
            (layout.cancel, card.decline, Tone::Neutral, PillPart::Cancel),
            (layout.confirm, card.accept, Tone::Primary, PillPart::Confirm),
        ] {
            if let Some(r) = r {
                button_shape(p, r, tone, state_of(part), 1., 10. * s);
                self.text(
                    p,
                    r,
                    label,
                    TEXT,
                    (14. * s, Weight::SEMIBOLD, Align::Center),
                    false,
                );
            }
        }
    }

    fn wrapped(
        &mut self,
        pixels: &mut Pixmap,
        mut b: Rect,
        text: &str,
        s: f32,
        weight: Weight,
        align: Align,
    ) {
        let mut buffer = wrap_text(&mut self.fonts, text, Some(b.width), s, weight);
        if align == Align::Center {
            for line in &mut buffer.lines {
                line.set_align(Some(align));
            }
            buffer.shape_until_scroll(&mut self.fonts, false);
        }
        let h = buffer
            .layout_runs()
            .last()
            .map_or(0, |r| (r.line_top + r.line_height).ceil() as u32);
        let inset = b.height.saturating_sub(h) / 2;
        b.y += inset as i32;
        b.height -= inset;
        draw_buffer(
            (&mut self.fonts, &mut self.cache),
            pixels,
            b,
            INK,
            &mut buffer,
        );
    }
}

fn alpha(c: Color, opacity: f32) -> Color {
    Color::rgba(c.r(), c.g(), c.b(), (c.a() as f32 * opacity) as u8)
}

struct Marks<'a> {
    pixels: &'a mut Pixmap,
    damage: Vec<Rect>,
    scale: f32,
}

impl Marks<'_> {
    fn mark(&mut self, path: &Path, padding: f32) {
        let b = path.bounds();
        let pad = padding * self.scale + 1.;
        let x = (b.left() - pad).floor().max(0.) as i32;
        let y = (b.top() - pad).floor().max(0.) as i32;
        let right = ((b.right() + pad).ceil() as u32).min(self.pixels.width());
        let bottom = ((b.bottom() + pad).ceil() as u32).min(self.pixels.height());
        if right > x as u32 && bottom > y as u32 {
            self.damage.push(Rect {
                x,
                y,
                width: right - x as u32,
                height: bottom - y as u32,
            });
        }
    }

    fn ring(&mut self, (x, y): (f32, f32), radius: f32, opacity: f32) {
        let s = self.scale;
        if let Some(path) = PathBuilder::from_circle(x, y, radius * s) {
            self.mark(&path, 3.);
            stroke(self.pixels, &path, alpha(COAL, opacity), 3.5 * s);
            stroke(self.pixels, &path, alpha(INK, opacity), 1.5 * s);
        }
    }

    fn target(&mut self, b: Option<Rect>, (x, y): (f32, f32), opacity: f32) {
        let s = self.scale;
        if let Some(rect) = b {
            if let Some(path) = rounded(rect, 8. * s) {
                self.mark(&path, 3.);
                fill(self.pixels, &path, alpha(GLASS_GLOW, opacity * 0.08));
                stroke(
                    self.pixels,
                    &path,
                    alpha(SOFT_SHADOW, opacity * 0.18),
                    2.6 * s,
                );
                stroke(
                    self.pixels,
                    &path,
                    alpha(GLASS_LINE, opacity * 0.85),
                    1.4 * s,
                );
            }
        } else if let Some(path) = PathBuilder::from_circle(x, y, 21.0 * s) {
            self.mark(&path, 4.);
            stroke(
                self.pixels,
                &path,
                alpha(GLASS_GLOW, opacity * 0.22),
                4. * s,
            );
            stroke(
                self.pixels,
                &path,
                alpha(SOFT_SHADOW, opacity * 0.18),
                2.4 * s,
            );
            stroke(
                self.pixels,
                &path,
                alpha(GLASS_LINE, opacity * 0.78),
                1.35 * s,
            );
        }
    }
}

impl Renderer {
    pub(super) fn cues(
        &mut self,
        pixels: &mut Pixmap,
        cues: &native::Cues,
        workspace: Rect,
        layout: &PillLayout,
    ) -> Vec<Rect> {
        let s = layout.scale;
        let point = |(x, y): (i32, i32)| {
            (
                x.saturating_sub(workspace.x) as f32 + 0.5,
                y.saturating_sub(workspace.y) as f32 + 0.5,
            )
        };
        let mut marks = Marks {
            pixels,
            damage: vec![],
            scale: s,
        };
        // #7DD3FC. Taper by sample order even for a single burst of equal timestamps.
        for (i, pair) in cues.trail.windows(2).enumerate() {
            let (x, y) = point(pair[0].0);
            let (u, v) = point(pair[1].0);
            let weight = (i + 1) as f32 / (cues.trail.len() - 1) as f32;
            let mut line = PathBuilder::new();
            line.move_to(x, y);
            line.line_to(u, v);
            if let Some(path) = line.finish() {
                marks.mark(&path, 3.);
                stroke(
                    marks.pixels,
                    &path,
                    alpha(GLASS_GLOW, (0.2 + 0.6 * weight) * pair[0].1),
                    (1. + 4. * weight) * s,
                );
            }
        }
        if let Some(&(p, opacity)) = cues.trail.last() {
            let (x, y) = point(p);
            if let Some(dot) = PathBuilder::from_circle(x, y, 3. * s) {
                marks.mark(&dot, 1.);
                fill(marks.pixels, &dot, alpha(GLASS_GLOW, opacity));
            }
        }
        for &(from, to) in &cues.paths {
            let s = self.scale_at(to, s);
            marks.scale = s;
            if let Some(path) = arrow(point(from), point(to), s) {
                marks.mark(&path, 3.);
                stroke(marks.pixels, &path, alpha(COAL, 0.9), 4.5 * s);
                stroke(marks.pixels, &path, alpha(GLASS_GLOW, 0.9), 2.5 * s);
            }
        }
        if let Some((p, t)) = cues.landing {
            let s = self.scale_at(p, s);
            marks.scale = s;
            let (x, y) = point(p);
            if let Some(ring) = PathBuilder::from_circle(x, y, (8. + 24. * t) * s) {
                marks.mark(&ring, 2.);
                stroke(marks.pixels, &ring, alpha(GLASS_GLOW, 1. - t), 2. * s);
            }
        }
        let mut occupied = Vec::new();
        for &(p, index) in &cues.badges {
            marks.scale = self.scale_at(p, s);
            marks.ring(point(p), 12., 1.);
            self.marker(
                &mut marks,
                workspace,
                p,
                &index.to_string(),
                GLASS_GLOW,
                &mut occupied,
            );
        }
        marks.scale = s;
        if let Some((target, opacity)) = cues.target {
            let b = target.bounds.map(|r| Rect {
                x: r.x.saturating_sub(workspace.x),
                y: r.y.saturating_sub(workspace.y),
                ..r
            });
            marks.target(b, point(target.point), opacity);
        }
        if let Some((from, to)) = cues.drag {
            let (x, y) = point(from);
            let (u, v) = point(to);
            let mut path = PathBuilder::new();
            path.move_to(x, y);
            path.line_to(u, v);
            if let Some(path) = path.finish() {
                marks.mark(&path, 2.);
                stroke(marks.pixels, &path, alpha(SOFT_SHADOW, 0.22), 2.4 * s);
                stroke(marks.pixels, &path, alpha(GLASS_GLOW, 0.85), 1.5 * s);
            }
            marks.ring((u, v), 8., 1.);
        }
        if let Some((p, t)) = cues.ripple {
            marks.ring(point(p), 28. - 20. * (1. - t).powi(3), 1. - t);
        }
        if let Some(text) = &cues.shortcut {
            let mut badge = layout.badge(&mut self.fonts, text);
            badge.x -= workspace.x;
            badge.y -= workspace.y;
            if let Some(path) = rounded(badge, 10. * s) {
                marks.mark(&path, 2.);
                fill(marks.pixels, &path, DARK);
                stroke(marks.pixels, &path, RIM, 1.5 * s);
                self.wrapped(
                    marks.pixels,
                    inset(badge, (10. * s).round() as u32, 0),
                    text,
                    s,
                    Weight::NORMAL,
                    Align::Center,
                );
            }
        }
        if !cues.paths.is_empty() {
            self.clip_outputs(marks.pixels, workspace, &marks.damage);
        }
        marks.damage
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{AgentPermissionRequest, JobRef};

    #[test]
    fn disabled_look_dims_the_pill_ignores_hover_and_keeps_stop_live() {
        let mut renderer = Renderer::new();
        let host = Rect {
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
        };
        let scene = Scene {
            revision: 1,
            bounds: host,
            shapes: vec![],
            pill: PillState::Running,
        };
        let layout = PillLayout::live_with_fonts(
            &scene,
            host,
            HudOptions::default(),
            &HudPresentation::None,
            &mut renderer.fonts,
        );
        let mut paint = |look| {
            renderer
                .pill_with(&scene.pill, &layout, "", Some(HudPhase::Thinking), None, look)
                .unwrap()
        };
        let normal = paint(PillLook::default());
        let disabled = paint(PillLook {
            disabled: true,
            ..Default::default()
        });
        let poked = paint(PillLook {
            disabled: true,
            hover: Some(PillPart::Edit),
            ..Default::default()
        });
        let stop_hover = paint(PillLook {
            disabled: true,
            hover: Some(PillPart::Stop),
            ..Default::default()
        });
        assert!(normal.data() != disabled.data());
        assert!(disabled.data() == poked.data());
        let edit = layout.editor.unwrap();
        let bright = |p: &Pixmap| {
            let c = p
                .pixel((edit.x + edit.width as i32 / 2) as u32, (edit.y + 6) as u32)
                .unwrap();
            u32::from(c.red()) + u32::from(c.green()) + u32::from(c.blue())
        };
        assert!(bright(&disabled) < bright(&normal));
        // Stop looks and reacts the same.
        let stop = layout.stop.unwrap();
        let region = |p: &Pixmap| {
            (stop.y..stop.y + stop.height as i32)
                .flat_map(|y| (stop.x..stop.x + stop.width as i32).map(move |x| (x, y)))
                .map(|(x, y)| p.pixel(x as u32, y as u32).unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(region(&normal), region(&disabled));
        assert!(region(&stop_hover) != region(&disabled));
    }

    fn cards(summary: &str) -> [(PillState, HudPresentation); 2] {
        let prompt = ReviewPrompt {
            review_id: 1,
            presentation_id: 12,
            details: ReviewDetails::from_summary(summary),
            deadline: Instant::now() + std::time::Duration::from_secs(30),
        };
        [
            (
                PillState::Reviewing(prompt.clone()),
                HudPresentation::Trusted(TrustedPresentation::DesktopReview {
                    prompt,
                    preview: None,
                }),
            ),
            (
                PillState::Running,
                HudPresentation::Trusted(TrustedPresentation::AgentPermission {
                    presentation_id: 13,
                    uplink_name: "codex".into(),
                    request: AgentPermissionRequest {
                        job_ref: JobRef(uuid::Uuid::nil()),
                        request_id: "request".into(),
                        title: summary.into(),
                        allow_once: Some("once".into()),
                        reject_once: None,
                    },
                }),
            ),
        ]
    }

    #[test]
    fn speech_preview_keeps_stop_and_the_spoken_end_at_the_trailing_edge() {
        let mut renderer = Renderer::new();
        for (width, scale) in [(1200, 1.), (1200, 1.5), (320, 1.), (220, 1.)] {
            let host = Rect {
                x: -800,
                y: 22,
                width,
                height: 600,
            };
            let scene = Scene {
                revision: 0,
                bounds: host,
                shapes: vec![],
                pill: PillState::Listening,
            };
            let mut layout = PillLayout::live_with_fonts(
                &scene,
                host,
                HudOptions {
                    scale: Some(scale),
                    ..Default::default()
                },
                &HudPresentation::None,
                &mut renderer.fonts,
            );
            let rest = layout.clone();
            let anchor = rest.bounds.x + rest.stop.unwrap().x;
            let mut previous = rest.bounds.width;
            for t in [0.25, 0.5, 0.75, 1.] {
                layout.speech_width(t);
                let b = layout.bounds;
                assert_eq!((b.y, b.height), (rest.bounds.y, rest.bounds.height));
                if width >= 320 {
                    assert_eq!(b.height, (44. * scale).round() as u32);
                }
                assert!(b.x >= host.x && b.width >= previous);
                assert_eq!(b.x + layout.stop.unwrap().x, anchor);
                assert_eq!(
                    b.y + layout.stop.unwrap().y,
                    rest.bounds.y + rest.stop.unwrap().y
                );
                previous = b.width;
            }
            assert_eq!(
                previous,
                ((448. * scale) as u32).min((width + rest.bounds.width) / 2)
            );
            if width == 1200 && scale == 1. {
                let mut paint =
                    |text: &str| renderer.pill(&scene.pill, &layout, text, None).unwrap();
                let short = paint("last");
                // Heard speech turns the waveform green.
                let mic = short.pixel(22, 22).unwrap();
                assert!(mic.green() > 150 && mic.red() < 120, "{mic:?}");
                let text = layout.status;
                let right = (text.x as u32) + text.width;
                let has_ink = |x| (3..41).any(|y| short.pixel(x, y).unwrap().red() > 140);
                assert!(!(text.x as u32..right - 64).any(has_ink));
                assert!((right - 8..right).any(has_ink));
                let long = "speech ".repeat(40);
                let a = paint(&format!("A {long}today"));
                let b = paint(&format!("B {long}today"));
                let c = paint(&format!("A {long}later"));
                assert!(a.data() == b.data());
                assert!(a.data() != c.data());
            }
            layout.speech_width(0.);
            assert_eq!(layout.bounds, rest.bounds);
            assert_eq!(layout.status, rest.status);
            assert_eq!(layout.editor, rest.editor);
            assert_eq!(layout.stop, rest.stop);
        }
    }

    #[test]
    fn hud_sans_shapes_russian_letters_at_body_and_control_weights() {
        let mut fonts = font_system();
        for weight in [Weight::NORMAL, Weight::MEDIUM, Weight::SEMIBOLD] {
            let text = "ЁёЙйЩщЪъЫы";
            let buffer = wrap_text(&mut fonts, text, None, 1., weight);
            let glyphs = buffer.layout_runs().flat_map(|run| run.glyphs);
            assert_eq!(
                glyphs.filter(|g| g.glyph_id != 0).count(),
                text.chars().count()
            );
        }
    }

    #[test]
    fn trusted_cards_start_with_text_and_have_no_outline() {
        let mut renderer = Renderer::new();
        let host = Rect {
            x: -800,
            y: 40,
            width: 800,
            height: 600,
        };
        for (pill, presentation) in cards("Send report") {
            let scene = Scene {
                revision: 1,
                bounds: host,
                shapes: vec![],
                pill,
            };
            let frame = renderer
                .render(&scene, host, host, &presentation, 0)
                .unwrap();
            let color = |x, y| frame.pill.pixel(x, y).unwrap();
            // One flat material up to the edge: no rim, no halo.
            let (w, h) = (frame.pill.width(), frame.pill.height());
            let fill = color(w / 2, h - 2);
            for (x, y) in [(1, 38), (w - 2, 38), (40, h - 1), (w / 2, 0)] {
                assert_eq!(color(x, y), fill, "({x}, {y})");
            }
            assert!((14..46).any(|y| (18..60).any(|x| color(x, y).green() > 190)));
            assert_eq!(frame.layout.status.x, 18);
        }
    }

    #[test]
    fn localized_card_controls_fit_and_stop_stays_put() {
        use crate::{desktop::InputSource, i18n::Locale};
        let mut renderer = Renderer::new();
        for scale in [1., 1.5, 2.] {
            for logical_width in [280, 640, 800] {
                let host = Rect {
                    x: -2048,
                    y: 10,
                    width: (logical_width as f32 * scale) as u32,
                    height: 1080,
                };

                for locale in Locale::ALL {
                    for (pill, presentation) in
                        cards("Enviar informe | 送信前に内容を確認してください")
                    {
                        let scene = Scene {
                            revision: 1,
                            bounds: host,
                            shapes: vec![],
                            pill,
                        };
                        let layout = PillLayout::live_with_fonts(
                            &scene,
                            host,
                            HudOptions {
                                locale,
                                scale: Some(scale),
                                ..Default::default()
                            },
                            &presentation,
                            &mut renderer.fonts,
                        );
                        let card = layout.card.as_ref().unwrap();

                        let stop = layout.stop.unwrap();
                        assert_eq!(
                            stop.x as u32 + stop.width + (18. * scale).round() as u32,
                            layout.bounds.width
                        );
                        let buttons = [
                            (layout.confirm.unwrap(), card.accept),
                            (layout.cancel.unwrap(), card.decline),
                            // Stop is a 32 LU circle with a glyph, no label.
                            (stop, ""),
                        ];
                        for (r, label) in buttons {
                            assert!(r.x >= 0 && r.x as u32 + r.width <= layout.bounds.width);
                            assert!(r.y >= 0 && r.y as u32 + r.height <= layout.bounds.height);
                            let mut sample =
                                Buffer::new_empty(Metrics::new(14. * scale, 36. * scale));
                            sample.set_text(
                                label,
                                &Attrs::new().weight(Weight::BOLD),
                                Shaping::Advanced,
                                None,
                            );
                            sample.shape_until_scroll(&mut renderer.fonts, false);
                            assert!(
                                sample.layout_runs().all(|run| run.line_w <= r.width as f32),
                                "{label:?} {r:?}"
                            );
                            for b in [
                                Some(layout.status),
                                card.timer,
                                Some(card.summary),
                                layout.confirm,
                                layout.cancel,
                                layout.stop,
                            ]
                            .into_iter()
                            .flatten()
                            .filter(|b| *b != r)
                            {
                                assert!(
                                    r.x + r.width as i32 <= b.x
                                        || b.x + b.width as i32 <= r.x
                                        || r.y + r.height as i32 <= b.y
                                        || b.y + b.height as i32 <= r.y,
                                    "{locale:?} {r:?} overlaps {b:?}"
                                );
                            }
                        }
                        assert_eq!(
                            layout.hit_test(
                                &scene.pill,
                                stop.x + 5,
                                stop.y + 5,
                                Instant::now(),
                                InputSource::Physical
                            ),
                            Some(OverlayEvent::StopClicked)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn narrow_cards_display_the_end_of_a_wrapped_summary() {
        let mut renderer = Renderer::new();
        let host = Rect {
            x: -280,
            y: 50,
            width: 280,
            height: 600,
        };
        let a = cards("Enviar el informe del proyecto al equipo de revisión A");
        let b = cards("Enviar el informe del proyecto al equipo de revisión B");
        for (first, second) in a.into_iter().zip(b) {
            let mut paint = |(pill, presentation)| {
                let scene = Scene {
                    revision: 1,
                    bounds: host,
                    shapes: vec![],
                    pill,
                };
                let layout = PillLayout::live_with_fonts(
                    &scene,
                    host,
                    HudOptions {
                        locale: crate::i18n::Locale::Es,
                        ..Default::default()
                    },
                    &presentation,
                    &mut renderer.fonts,
                );
                renderer.pill(&scene.pill, &layout, "", None).unwrap()
            };
            assert!(paint(first).data() != paint(second).data());
        }
    }
}
