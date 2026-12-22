//! The Quick Panel: status and model route, three session tiles, then rows.
use cosmic_text::{Align, Color, FontSystem, SwashCache, Weight};
use tiny_skia::{PathBuilder, Pixmap};

use super::*;
use crate::{
    daemon::{WatchState, WatchStatus},
    overlay::{
        OverlayError,
        render::{
            ButtonState, SYSTEM_GRAY, SYSTEM_GREEN, SYSTEM_ORANGE, SYSTEM_YELLOW, TEXT, TEXT_2,
            Tone, button_shape, draw_text, fill, glyph, squircle, stroke, surface, text_width,
        },
    },
    recording::{RecordingErrorCode, RecordingState, RecordingStatus},
};

impl WatchStatus {
    pub(crate) fn ui_state(&self) -> Option<MsgKey> {
        Some(match self.state {
            WatchState::Idle if self == &Self::default() => return None,
            WatchState::Idle => MsgKey::WatchIdle,
            WatchState::Watching => MsgKey::WatchActive,
            WatchState::Matched => MsgKey::WatchMatched,
            WatchState::LocalOnly => MsgKey::WatchLocalOnly,
            WatchState::Unavailable => MsgKey::WatchUnavailable,
        })
    }
}

// The console shares status semantics, including the ASCII catalog.
impl RecordingStatus {
    pub(crate) fn ui_status(&self, text: impl Fn(MsgKey) -> &'static str) -> String {
        if self.is_active() {
            text(MsgKey::RecActive).replace("{elapsed}", &self.formatted_elapsed())
        } else if self.state == RecordingState::Unavailable {
            text(MsgKey::RecUnavailable).into()
        } else {
            text(MsgKey::RecOff).into()
        }
    }

    pub(crate) fn ui_notice(&self) -> Option<MsgKey> {
        use MsgKey::*;
        match self.error_code {
            Some(RecordingErrorCode::DiskFull) => Some(RecDiskFull),
            Some(RecordingErrorCode::NoFfmpeg) => Some(RecNoFfmpeg),
            Some(RecordingErrorCode::CleanUnsupported) => Some(RecCleanUnsupported),
            _ if self.state == RecordingState::ProtectedPaused => Some(RecProtectedPaused),
            Some(_) => Some(RecNoticeFailed),
            None if self.state == RecordingState::Failed => Some(RecNoticeFailed),
            None => None,
        }
    }
}

impl QuickPanel {
    /// Bind the label and the explicit action to the same menu snapshot.
    pub fn recording_action(&self) -> Option<(&'static str, PanelAction)> {
        let catalog = I18nCatalog::new(self.settings.locale);
        if self.recording.is_active() {
            Some((catalog.text(MsgKey::RecStop), PanelAction::StopRecording))
        } else if self.recording.state == RecordingState::Unavailable {
            None
        } else {
            Some((catalog.text(MsgKey::RecStart), PanelAction::StartRecording))
        }
    }
}

pub fn render(
    panel: &QuickPanel,
    locale: Locale,
    anchor: Rect,
    workspace: Rect,
    scale: f32,
    fonts: &mut FontSystem,
) -> Result<PanelView, OverlayError> {
    let mut model = panel.clone();
    model.settings.locale = locale;
    Popover::default().render(
        &model,
        model.settings.hud_style,
        anchor,
        workspace,
        scale,
        fonts,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Symbol {
    Pause,
    Resume,
    Mic(bool),
    Stop,
    Start,
    NewConversation,
    Compact,
    Quit,
}

/// A tile toggles session state and leaves the panel open.
struct Tile {
    label: MsgKey,
    symbol: Symbol,
    action: Option<PanelAction>,
    tone: TileTone,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TileTone {
    Plain,
    Warning,
    Destructive,
    Primary,
}

fn tiles(panel: &QuickPanel) -> [Tile; 3] {
    let stopped = panel.state() == SessionState::Terminated;
    let paused = panel.state() == SessionState::Paused;
    [
        if paused {
            Tile {
                label: MsgKey::BtnResume,
                symbol: Symbol::Resume,
                action: Some(PanelAction::Resume),
                tone: TileTone::Plain,
            }
        } else {
            Tile {
                label: MsgKey::BtnPause,
                symbol: Symbol::Pause,
                action: (!stopped).then_some(PanelAction::Pause),
                tone: TileTone::Plain,
            }
        },
        Tile {
            label: if panel.settings.muted {
                MsgKey::PanelMicOff
            } else {
                MsgKey::PanelMicOn
            },
            symbol: Symbol::Mic(panel.settings.muted),
            action: Some(PanelAction::ToggleMute),
            tone: if panel.settings.muted {
                TileTone::Warning
            } else {
                TileTone::Plain
            },
        },
        if stopped {
            Tile {
                label: MsgKey::BtnStart,
                symbol: Symbol::Start,
                action: Some(PanelAction::Resume),
                tone: TileTone::Primary,
            }
        } else {
            Tile {
                label: MsgKey::BtnStop,
                symbol: Symbol::Stop,
                action: Some(PanelAction::Stop),
                tone: TileTone::Destructive,
            }
        },
    ]
}

/// A row runs one action and closes the panel. Without an action it is
/// dimmed and takes no clicks.
struct Row {
    label: MsgKey,
    symbol: Symbol,
    action: Option<PanelAction>,
}

/// Session rows under the tiles. Add a row here; the sheet grows.
fn rows(panel: &QuickPanel) -> Vec<Row> {
    vec![
        Row {
            label: MsgKey::PanelNewConversation,
            symbol: Symbol::NewConversation,
            action: Some(PanelAction::ResetSession),
        },
        Row {
            label: MsgKey::PanelCompactConversation,
            symbol: Symbol::Compact,
            action: panel
                .can_compact()
                .then_some(PanelAction::CompactConversation),
        },
    ]
}

/// Actions that keep the panel open, so the tile shows its new state.
pub(in crate::overlay) fn keeps_open(action: &PanelAction) -> bool {
    matches!(
        action,
        PanelAction::Pause | PanelAction::Resume | PanelAction::Stop | PanelAction::ToggleMute
    )
}

// Layout units.
const PAD: f32 = 14.;
const HEADER: f32 = 32.;
const TILE_H: f32 = 64.;
const TILE_GAP: f32 = 8.;
const ROW_H: f32 = 34.;
const ROW_INSET: f32 = 6.;
const GROUP_GAP: f32 = 10.;
const MIN_WIDTH: f32 = 272.;
const MAX_WIDTH: f32 = 340.;

fn position(style: HudStyle, anchor: Rect, host: Rect, width: u32, height: u32, s: f32) -> Rect {
    if style == HudStyle::Jupie {
        // The anchor is Jupie's character box, centred on the orb.
        let center = (
            anchor.x + (anchor.width / 2) as i32,
            anchor.y + (anchor.height / 2) as i32,
        );
        let side = crate::overlay::jupie::geometry::side_for(center, host);
        return crate::overlay::jupie::geometry::menu(center, side, (width, height), host, s).rect;
    }
    let gap = (8. * s).round() as i32;
    let right = host.x + host.width as i32;
    let bottom = host.y + host.height as i32;
    let center = anchor.x + (anchor.width / 2) as i32;
    let mut x = center - (width / 2) as i32;
    let mut y;
    let height = height.min(host.height);
    let left_side = anchor.x - gap - width as i32;
    let right_side = anchor.x + anchor.width as i32 + gap;
    if style == HudStyle::TrayOnly {
        let inset = (12. * s).round() as i32;
        x = right - width as i32 - inset;
        y = host.y + inset;
    } else if style == HudStyle::Companion
        && (left_side >= host.x || right_side + width as i32 <= right)
    {
        x = if center < host.x + host.width as i32 / 2 {
            right_side
        } else {
            left_side
        };
        y = anchor.y + anchor.height as i32 / 2 - height as i32 / 2;
    } else {
        let under = anchor.y + anchor.height as i32 + gap;
        let above = anchor.y - gap - host.y;
        let below = bottom - under;
        y = if below < height as i32 && above > below {
            anchor.y - gap - height as i32
        } else {
            under
        };
    }
    y = y.clamp(host.y, bottom - height as i32);
    Rect {
        x: x.clamp(host.x, right - width as i32),
        y,
        width,
        height,
    }
}

struct Painter<'a> {
    fonts: &'a mut FontSystem,
    cache: &'a mut SwashCache,
    pixels: Pixmap,
    s: f32,
    hits: Vec<(Rect, PanelTarget)>,
    hovered: Option<&'a PanelTarget>,
    pressed: Option<&'a PanelTarget>,
}

impl Painter<'_> {
    fn px(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }

    /// Logical rectangle to device pixels, rounding each edge once.
    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        let (left, top) = (self.px(x), self.px(y));
        Rect {
            x: left,
            y: top,
            width: (self.px(x + w) - left).max(0) as u32,
            height: (self.px(y + h) - top).max(0) as u32,
        }
    }

    fn text(&mut self, b: Rect, text: &str, color: Color, size: f32, weight: Weight, align: Align) {
        self.text_ex(b, text, color, (size, weight, align), false);
    }

    fn text_ex(
        &mut self,
        b: Rect,
        text: &str,
        color: Color,
        (size, weight, align): (f32, Weight, Align),
        keep_end: bool,
    ) {
        draw_text(
            (self.fonts, self.cache),
            &mut self.pixels,
            b,
            text,
            color,
            (size * self.s, weight, align),
            keep_end,
        );
    }

    fn interaction(&self, target: &PanelTarget) -> ButtonState {
        ButtonState {
            hover: self.hovered == Some(target),
            pressed: self.pressed == Some(target),
        }
    }

    fn tile(&mut self, locale: I18nCatalog, b: Rect, tile: &Tile) {
        let s = self.s;
        let enabled = tile.action.is_some();
        let state = tile
            .action
            .clone()
            .map(PanelTarget::Action)
            .map_or_else(ButtonState::default, |t| self.interaction(&t));
        let dim = if enabled { 1. } else { 0.35 };
        let (tone, glyph_color) = match tile.tone {
            TileTone::Plain => (Tone::Neutral, TEXT),
            TileTone::Warning => (Tone::Neutral, SYSTEM_ORANGE),
            TileTone::Destructive => (Tone::Destructive, Color::rgb(255, 105, 97)),
            TileTone::Primary => (Tone::Primary, TEXT),
        };
        button_shape(&mut self.pixels, b, tone, state, dim, 14. * s);
        let cx = b.x as f32 + b.width as f32 / 2.;
        let cy = b.y as f32 + 24. * s;
        let color = fade(glyph_color, dim);
        tile.symbol.draw(&mut self.pixels, (cx, cy), s, color);
        let label = Rect {
            x: b.x + self.px(4.),
            y: b.y + self.px(40.),
            width: b.width.saturating_sub(self.px(8.) as u32),
            height: self.px(18.) as u32,
        };
        self.text(
            label,
            locale.text(tile.label),
            fade(TEXT, dim),
            12.,
            Weight::MEDIUM,
            Align::Center,
        );
        if let Some(action) = &tile.action {
            self.hits.push((b, PanelTarget::Action(action.clone())));
        }
    }

    fn row(&mut self, b: Rect, label: &str, symbol: Symbol, action: Option<PanelAction>) {
        let s = self.s;
        let target = action.map(PanelTarget::Action);
        let state = target
            .as_ref()
            .map_or_else(ButtonState::default, |t| self.interaction(t));
        if (state.hover || state.pressed)
            && let Some(path) = squircle(b, 8. * s)
        {
            let a = if state.pressed { 46 } else { 28 };
            fill(&mut self.pixels, &path, Color::rgba(255, 255, 255, a));
        }
        // A disabled row dims like a disabled tile.
        let dim = if target.is_some() { 1. } else { 0.35 };
        let cy = b.y as f32 + b.height as f32 / 2.;
        symbol.draw(
            &mut self.pixels,
            (b.x as f32 + 18. * s, cy),
            s,
            fade(TEXT_2, dim),
        );
        let text = Rect {
            x: b.x + self.px(38.),
            width: b.width.saturating_sub(self.px(46.) as u32),
            ..b
        };
        self.text(text, label, fade(TEXT, dim), 13., Weight::NORMAL, Align::Left);
        if let Some(target) = target {
            self.hits.push((b, target));
        }
    }
}

fn fade(c: Color, opacity: f32) -> Color {
    Color::rgba(c.r(), c.g(), c.b(), (c.a() as f32 * opacity) as u8)
}

fn status_tint(state: SessionState) -> Color {
    match state {
        SessionState::Listening => SYSTEM_GREEN,
        SessionState::Running | SessionState::Reviewing => SYSTEM_ORANGE,
        SessionState::Paused => SYSTEM_YELLOW,
        SessionState::Terminated => SYSTEM_GRAY,
        SessionState::Ready | SessionState::Editing => TEXT,
    }
}

impl Popover {
    pub(in crate::overlay) fn render(
        &mut self,
        model: &QuickPanel,
        style: HudStyle,
        anchor: Rect,
        host: Rect,
        scale: f32,
        fonts: &mut FontSystem,
    ) -> Result<PanelView, OverlayError> {
        let s = if scale.is_finite() {
            scale.clamp(0.5, 3.)
        } else {
            1.
        };
        let px = |v: f32| (v * s).round() as u32;
        let locale = I18nCatalog::new(model.settings.locale);
        let tiles = tiles(model);
        let rows = rows(model);
        // Size each tile for its label and keep all three equal.
        let widest = tiles
            .iter()
            .map(|t| text_width(fonts, locale.text(t.label), 12. * s, Weight::MEDIUM) as f32 / s)
            .fold(0_f32, f32::max);
        let natural = 2. * PAD + 3. * (widest + 20.) + 2. * TILE_GAP;
        let width = px(natural.clamp(MIN_WIDTH, MAX_WIDTH)).min(host.width);
        let w = width as f32 / s;
        let rows_top = PAD + HEADER + PAD + TILE_H + GROUP_GAP;
        let quit_top = rows_top + rows.len() as f32 * ROW_H + GROUP_GAP;
        let height = px(quit_top + ROW_H + ROW_INSET);
        let bounds = position(style, anchor, host, width, height, s);
        let mut pixels = Pixmap::new(width, bounds.height)
            .ok_or_else(|| OverlayError::Backend(format!("panel pixmap {bounds:?}")))?;
        let radius_px = px(18.).min(width.min(bounds.height) / 2);
        surface(&mut pixels, radius_px, self.material);
        let cache = self.cache.get_or_insert_with(SwashCache::new);
        let mut painter = Painter {
            fonts,
            cache,
            pixels,
            s,
            hits: Vec::new(),
            hovered: self.hovered.as_ref(),
            pressed: self.pressed.as_ref(),
        };

        // Header: state glyph in a tinted circle, status, then the model route.
        let state = model.state();
        let tint = status_tint(state);
        let (gx, gy) = ((PAD + HEADER / 2.) * s, (PAD + HEADER / 2.) * s);
        if let Some(circle) = PathBuilder::from_circle(gx, gy, HEADER / 2. * s) {
            fill(&mut painter.pixels, &circle, fade(tint, 0.2));
        }
        let pixmap = &mut painter.pixels;
        match state {
            SessionState::Listening if model.settings.muted => {
                glyph::mic_off(pixmap, (gx, gy), s, TEXT)
            }
            SessionState::Listening => glyph::wave(pixmap, (gx, gy), s, tint),
            SessionState::Running | SessionState::Reviewing => {
                glyph::activity(pixmap, (gx, gy), s, tint)
            }
            SessionState::Paused => glyph::pause(pixmap, (gx, gy), s, tint),
            SessionState::Terminated => glyph::stop(pixmap, (gx, gy), s, tint),
            SessionState::Editing => glyph::pencil(pixmap, (gx, gy), s, tint),
            SessionState::Ready => glyph::ring(pixmap, (gx, gy), s, tint),
        }
        let text_x = PAD + HEADER + 10.;
        let text_w = w - text_x - PAD;
        // The screen watcher is part of the status: a quiet trailing label.
        let mut title_w = text_w;
        if let Some(key) = model.watch.ui_state() {
            let label = locale.text(key);
            let lw = (text_width(painter.fonts, label, 12. * s, Weight::NORMAL) as f32 / s + 1.)
                .min(text_w * 0.45);
            let b = painter.rect(text_x + text_w - lw, PAD + 1., lw, 16.);
            painter.text_ex(b, label, TEXT_2, (12., Weight::NORMAL, Align::Right), false);
            title_w -= lw + 8.;
        }
        let title = painter.rect(text_x, PAD - 1., title_w, 19.);
        painter.text(
            title,
            model.status_label(),
            TEXT,
            15.,
            Weight::SEMIBOLD,
            Align::Left,
        );
        let route = painter.rect(text_x, PAD + 17., text_w, 16.);
        painter.text_ex(
            route,
            model.route(),
            TEXT_2,
            (12., Weight::NORMAL, Align::Left),
            true,
        );

        // Tiles.
        let tile_w = (w - 2. * PAD - 2. * TILE_GAP) / 3.;
        let top = PAD + HEADER + PAD;
        for (i, tile) in tiles.iter().enumerate() {
            let x = PAD + i as f32 * (tile_w + TILE_GAP);
            let b = painter.rect(x, top, tile_w, TILE_H);
            painter.tile(locale, b, tile);
        }

        // Rows, then Quit on its own.
        for (i, row) in rows.into_iter().enumerate() {
            let b = painter.rect(
                ROW_INSET,
                rows_top + i as f32 * ROW_H,
                w - 2. * ROW_INSET,
                ROW_H,
            );
            painter.row(b, locale.text(row.label), row.symbol, row.action);
        }
        let quit = painter.rect(ROW_INSET, quit_top, w - 2. * ROW_INSET, ROW_H);
        painter.row(
            quit,
            locale.text(MsgKey::PanelQuit),
            Symbol::Quit,
            Some(PanelAction::Quit),
        );
        let visible = Rect {
            x: 0,
            y: 0,
            width,
            height: bounds.height,
        };
        let hits = painter
            .hits
            .into_iter()
            .filter_map(|(r, t)| super::super::layout::intersection(r, visible).map(|r| (r, t)))
            .collect();
        Ok(PanelView {
            pixels: painter.pixels,
            bounds,
            radius_px,
            hits,
        })
    }
}

impl Symbol {
    fn draw(self, p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
        let line = |p: &mut Pixmap, points: &[(f32, f32)], width: f32| {
            let mut path = PathBuilder::new();
            path.move_to(x + points[0].0 * s, y + points[0].1 * s);
            for &(u, v) in &points[1..] {
                path.line_to(x + u * s, y + v * s);
            }
            if let Some(path) = path.finish() {
                stroke(p, &path, color, width * s);
            }
        };
        match self {
            Self::Pause => glyph::pause(p, (x, y), s, color),
            Self::Resume | Self::Start => glyph::play(p, (x, y), s, color),
            Self::Stop => glyph::stop(p, (x, y), s, color),
            Self::Mic(true) => glyph::mic_off(p, (x, y), s, color),
            Self::Mic(false) => {
                line(p, &[(0., -5.), (0., -1.)], 4.4);
                line(
                    p,
                    &[(-5., -1.5), (-4., 2.), (0., 4.), (4., 2.), (5., -1.5)],
                    1.6,
                );
                line(p, &[(0., 4.), (0., 7.)], 1.6);
            }
            Self::NewConversation => {
                // A square and pencil, as in Compose.
                line(
                    p,
                    &[(1., -6.), (-5., -6.), (-6., -5.), (-6., 5.), (-5., 6.), (5., 6.), (6., 5.), (6., -1.)],
                    1.5,
                );
                line(p, &[(-1.5, 1.5), (5.5, -5.5)], 2.2);
            }
            Self::Compact => {
                // Two arrows meeting in the middle, on Compose's 12-unit box.
                // Open quadrants carry less ink, so the stroke is a touch
                // heavier than the ring's.
                line(p, &[(-6.5, -6.5), (-1.5, -1.5)], 1.75);
                line(p, &[(-6., -1.5), (-1.5, -1.5), (-1.5, -6.)], 1.75);
                line(p, &[(6.5, 6.5), (1.5, 1.5)], 1.75);
                line(p, &[(6., 1.5), (1.5, 1.5), (1.5, 6.)], 1.75);
            }
            Self::Quit => {
                // A power symbol: an open ring with a stem.
                let mut arc = PathBuilder::new();
                let r = 5.5 * s;
                let steps = 24;
                for i in 0..=steps {
                    let t = (40. + i as f32 * (280. / steps as f32)).to_radians();
                    let (px, py) = (x + r * t.sin(), y - r * t.cos());
                    if i == 0 {
                        arc.move_to(px, py);
                    } else {
                        arc.line_to(px, py);
                    }
                }
                if let Some(path) = arc.finish() {
                    stroke(p, &path, color, 1.6 * s);
                }
                line(p, &[(0., -7.), (0., -1.5)], 1.6);
            }
        }
    }
}
