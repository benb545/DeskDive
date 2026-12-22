//! Where Jupie, its caption pill and the quick panel go, in physical pixels.
//!
//! Every size is the prototype's stylesheet, in layout units or in orb sizes
//! (`--size`). Global rectangles are virtual-desktop pixels like the rest of
//! the overlay; local ones are relative to the Jupie surface.

use crate::config::HudPosition;
use crate::desktop::Rect;

/// The orb size in layout units: the prototype's default `--size`.
pub const ORB: f32 = 64.;
/// The character box, `.jupie`: 2.6 orb sizes square. Mostly the aura's room.
pub const BOX: f32 = 2.6;
/// The click target, `.hit`: the orb circle scaled by 1.15.
pub const HIT: f32 = 1.15;
/// How far the drawn character reaches from its centre, in orb sizes. Measured
/// on the renders: 0.85 sideways (the ring), 0.81 up and down (a loud aura).
/// The orb keeps this far from the screen edges, so nothing is cut off.
pub const REACH: f32 = 0.86;
/// Caption pill height: `max(34px, size * .6)`.
pub const CAP_HEIGHT: f32 = 0.6;
pub const CAP_MIN_HEIGHT: f32 = 34.;
/// The pill's end hides under the orb, this far past the centre (`50% - size * .56`).
pub const CAP_TUCK: f32 = 0.56;
/// Padding on the orb's side of the text (`size * 1.42`) and on the open side (18px).
pub const CAP_INNER: f32 = 1.42;
pub const CAP_OUTER: f32 = 18.;
/// The text area: the room on that side less `size * .9 + 34`, within 70 to 400.
pub const TEXT_ROOM: f32 = 0.9;
pub const TEXT_ROOM_FIXED: f32 = 34.;
pub const TEXT_MIN: f32 = 70.;
pub const TEXT_MAX: f32 = 400.;
/// Room past the pill's open end and below it for its soft shadow (`0 8px 26px`).
pub const SHADOW: f32 = 18.;
/// The menu: `size * .62 + 10` from the orb centre, 8px from screen edges.
pub const MENU_GAP: f32 = 0.62;
pub const MENU_GAP_FIXED: f32 = 10.;
pub const MARGIN: f32 = 8.;
/// The eyes turn fully toward a menu this far to the side.
pub const GAZE_SPAN: f32 = 140.;

/// Which way the caption pill grows from the orb: toward the roomier side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The pill grows to the left (the prototype's `data-side="left"`).
    Left,
    Right,
}

/// Jupie inside its surface, in local pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JupieLayout {
    pub side: Side,
    /// The orb size in pixels.
    pub size: u32,
    /// The orb centre.
    pub center: (i32, i32),
    /// The character box, where the page is shown.
    pub orb: Rect,
    /// The bounds of the circular click target.
    pub hit: Rect,
    /// The widest the caption text may grow.
    pub text_max: u32,
    pub scale: f32,
}

fn px(scale: f32, lu: f32) -> f32 {
    lu * scale
}

/// The orb size in pixels at a layout scale.
pub fn size_px(scale: f32) -> u32 {
    px(scale, ORB).round().max(8.) as u32
}

fn reach(size: u32) -> i32 {
    (REACH * size as f32).round() as i32
}

fn right(r: Rect) -> i32 {
    r.x.saturating_add_unsigned(r.width)
}

fn bottom(r: Rect) -> i32 {
    r.y.saturating_add_unsigned(r.height)
}

/// Clamp `v` into `[lo, hi]`, or the middle when the range is empty.
fn clamp_or_middle(v: i32, lo: i32, hi: i32) -> i32 {
    if hi < lo {
        (lo + hi) / 2
    } else {
        v.clamp(lo, hi)
    }
}

/// The orb centre for a stored position: fractions of the room the centre
/// can move in, which keeps the drawn character inside the work area. With
/// none, the orb sits centred at the top, `top_offset` below the work area.
pub fn center_for(
    position: Option<&HudPosition>,
    dock: Rect,
    scale: f32,
    top_offset: u32,
) -> (i32, i32) {
    let k = reach(size_px(scale));
    let along = |f: f32, start: i32, extent: u32| {
        let room = extent as i32 - 2 * k;
        if room > 0 {
            start + k + (f.clamp(0., 1.) * room as f32).round() as i32
        } else {
            start + extent as i32 / 2
        }
    };
    match position {
        Some(p) => (
            along(p.x, dock.x, dock.width),
            along(p.y, dock.y, dock.height),
        ),
        None => (
            along(0.5, dock.x, dock.width),
            clamp_or_middle(dock.y + k + top_offset as i32, dock.y + k, bottom(dock) - k),
        ),
    }
}

/// The stored position for an orb centre, the inverse of [`center_for`].
pub fn position_for(monitor: &str, center: (i32, i32), dock: Rect, scale: f32) -> HudPosition {
    let k = reach(size_px(scale));
    let fraction = |v: i32, start: i32, extent: u32| {
        let room = extent as i32 - 2 * k;
        if room > 0 {
            (v - start - k) as f32 / room as f32
        } else {
            0.5
        }
    };
    HudPosition::new(
        monitor,
        fraction(center.0, dock.x, dock.width),
        fraction(center.1, dock.y, dock.height),
    )
}

/// The caption grows toward the roomier side: left of an orb right of the middle.
pub fn side_for(center: (i32, i32), dock: Rect) -> Side {
    if 2 * (center.0 - dock.x) > dock.width as i32 {
        Side::Left
    } else {
        Side::Right
    }
}

/// The widest caption text on `side`, in pixels.
pub fn text_max(center: (i32, i32), side: Side, dock: Rect, scale: f32) -> u32 {
    let size = size_px(scale) as f32 / scale;
    let room = match side {
        Side::Left => center.0 - dock.x,
        Side::Right => right(dock) - center.0,
    } as f32
        / scale;
    let lu = (room - size * TEXT_ROOM - TEXT_ROOM_FIXED).clamp(TEXT_MIN, TEXT_MAX);
    px(scale, lu).round() as u32
}

/// The caption pill height in pixels.
pub fn cap_height(size: u32, scale: f32) -> u32 {
    (size as f32 * CAP_HEIGHT)
        .max(px(scale, CAP_MIN_HEIGHT))
        .round() as u32
}

/// The Jupie surface for an orb centre: the character box and the widest
/// caption pill on `side`. Returns its global bounds and the local layout.
pub fn layout(center: (i32, i32), side: Side, dock: Rect, scale: f32) -> (Rect, JupieLayout) {
    let size = size_px(scale);
    let half_box = (BOX * size as f32 / 2.).round() as i32;
    let text = text_max(center, side, dock, scale);
    let tuck = (CAP_TUCK * size as f32).round() as i32;
    let reach_out = (CAP_INNER * size as f32 + px(scale, CAP_OUTER + SHADOW)).round() as i32
        + text as i32
        - tuck;
    let (left, right) = match side {
        Side::Right => (
            center.0 - half_box,
            (center.0 + reach_out).max(center.0 + half_box),
        ),
        Side::Left => (
            (center.0 - reach_out).min(center.0 - half_box),
            center.0 + half_box,
        ),
    };
    let bounds = Rect {
        x: left,
        y: center.1 - half_box,
        width: (right - left) as u32,
        height: (2 * half_box) as u32,
    };
    let local = (center.0 - left, half_box);
    let hit = (HIT * size as f32).round() as i32;
    let jupie = JupieLayout {
        side,
        size,
        center: local,
        orb: Rect {
            x: local.0 - half_box,
            y: 0,
            width: (2 * half_box) as u32,
            height: (2 * half_box) as u32,
        },
        hit: Rect {
            x: local.0 - hit / 2,
            y: local.1 - hit / 2,
            width: hit as u32,
            height: hit as u32,
        },
        text_max: text,
        scale,
    };
    (bounds, jupie)
}

/// The caption pill around a text of `text` pixels: the pill and its text area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capsule {
    pub pill: Rect,
    pub text: Rect,
}

impl JupieLayout {
    /// Inside the circular click target.
    pub fn hits(&self, x: i32, y: i32) -> bool {
        let r = self.hit.width as f32 / 2.;
        let dx = (x - self.hit.x) as f32 + 0.5 - r;
        let dy = (y - self.hit.y) as f32 + 0.5 - r;
        dx * dx + dy * dy <= r * r
    }

    /// The hit circle's radius, for the surface's input shape.
    pub fn radius(&self) -> u32 {
        self.hit.width / 2
    }

    /// The caption pill for a text width, clamped to the widest it may be.
    pub fn capsule(&self, text: u32) -> Capsule {
        let s = self.scale;
        let text = text.min(self.text_max);
        let height = cap_height(self.size, s);
        let tuck = (CAP_TUCK * self.size as f32).round() as i32;
        let inner = (CAP_INNER * self.size as f32).round() as i32;
        let outer = px(s, CAP_OUTER).round() as i32;
        let width = (inner + text as i32 + outer) as u32;
        let y = self.center.1 - height as i32 / 2;
        let (x, text_x) = match self.side {
            Side::Right => {
                let x = self.center.0 - tuck;
                (x, x + inner)
            }
            Side::Left => {
                let x = self.center.0 + tuck - width as i32;
                (x, x + outer)
            }
        };
        Capsule {
            pill: Rect {
                x,
                y,
                width,
                height,
            },
            text: Rect {
                x: text_x,
                y,
                width: text,
                height,
            },
        }
    }

    /// The orb centre on the desktop, for a surface at `bounds`.
    pub fn center_in(&self, bounds: Rect) -> (i32, i32) {
        (bounds.x + self.center.0, bounds.y + self.center.1)
    }

    /// The character box on the desktop.
    pub fn orb_in(&self, bounds: Rect) -> Rect {
        Rect {
            x: bounds.x + self.orb.x,
            y: bounds.y + self.orb.y,
            ..self.orb
        }
    }

    /// The drawn character on the desktop: what cards must not cover.
    pub fn visible_in(&self, bounds: Rect) -> Rect {
        let (cx, cy) = self.center_in(bounds);
        let k = reach(self.size);
        Rect {
            x: cx - k,
            y: cy - k,
            width: 2 * k as u32,
            height: 2 * k as u32,
        }
    }

    /// The local orb centre's offset from the surface origin, to follow a drag.
    pub fn center_offset(&self) -> (i32, i32) {
        self.center
    }
}

/// Where the quick panel opens for an orb.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuPlacement {
    pub rect: Rect,
    /// The panel opens above the orb.
    pub up: bool,
    /// Where the eyes look while it is open: the prototype's gaze lock.
    pub gaze: [f32; 2],
}

/// The prototype's `placeMenu`: under the orb, on the caption's side of it,
/// above when there is no room below but room above, shifted sideways to
/// stay 8 layout units inside the work area.
pub fn menu(
    center: (i32, i32),
    side: Side,
    (width, height): (u32, u32),
    dock: Rect,
    scale: f32,
) -> MenuPlacement {
    let size = size_px(scale) as f32;
    let margin = px(scale, MARGIN).round() as i32;
    let gap = (MENU_GAP * size + px(scale, MENU_GAP_FIXED)).round() as i32;
    let half = (size / 2.).round() as i32;
    let (w, h) = (width as i32, height as i32);
    let x = match side {
        Side::Left => center.0 + half - w,
        Side::Right => center.0 - half,
    };
    let x = clamp_or_middle(x, dock.x + margin, right(dock) - w - margin);
    let below = center.1 + gap + h <= bottom(dock) - margin;
    let above = center.1 - gap - h >= dock.y + margin;
    let up = !below && above;
    let y = if up {
        center.1 - gap - h
    } else {
        center.1 + gap
    };
    // Neither fits: stay on screen, even over the orb.
    let y = clamp_or_middle(y, dock.y + margin, bottom(dock) - h - margin);
    let gaze_x = ((x + w / 2 - center.0) as f32 / px(scale, GAZE_SPAN)).clamp(-1., 1.);
    MenuPlacement {
        rect: Rect {
            x,
            y,
            width,
            height,
        },
        up,
        gaze: [gaze_x, if up { -1. } else { 1. }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCK: Rect = Rect {
        x: 0,
        y: 50,
        width: 3024,
        height: 1800,
    };

    fn at(center: (i32, i32), scale: f32) -> (Rect, JupieLayout) {
        layout(center, side_for(center, DOCK), DOCK, scale)
    }

    #[test]
    fn sizes_follow_the_prototype_stylesheet() {
        let (_, j) = at((1512, 600), 2.);
        assert_eq!(j.size, 128);
        // 2.6 orb sizes, 1.15 for the click target.
        assert_eq!(j.orb.width, 332);
        assert_eq!(j.orb.height, 332);
        assert_eq!(j.hit.width, 147);
        assert_eq!(cap_height(j.size, 2.), 77);
        assert_eq!(cap_height(size_px(1.), 1.), 38);
        // At half size the 34 LU minimum wins.
        assert_eq!(cap_height(32, 1.), 34);
    }

    #[test]
    fn caption_grows_toward_the_roomier_side() {
        assert_eq!(side_for((100, 600), DOCK), Side::Right);
        assert_eq!(side_for((1511, 600), DOCK), Side::Right);
        assert_eq!(side_for((1513, 600), DOCK), Side::Left);
        assert_eq!(side_for((2900, 600), DOCK), Side::Left);
        // A dock that starts left of the origin.
        let left = Rect {
            x: -1920,
            width: 1920,
            ..DOCK
        };
        assert_eq!(side_for((-100, 600), left), Side::Left);
        assert_eq!(side_for((-1800, 600), left), Side::Right);
    }

    #[test]
    fn caption_text_area_is_the_room_less_the_orb_within_70_and_400() {
        let s = 1.;
        let dock = Rect {
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
        };
        // Plenty of room: 400.
        assert_eq!(text_max((756, 400), Side::Right, dock, s), 400);
        // 200 LU of room: 200 - 57.6 - 34.
        assert_eq!(text_max((1312, 400), Side::Right, dock, s), 108);
        // Almost none: at least 70.
        assert_eq!(text_max((1480, 400), Side::Right, dock, s), 70);
        assert_eq!(text_max((150, 400), Side::Left, dock, s), 70);
        // Scales with the display.
        assert_eq!(text_max((1512, 400), Side::Right, DOCK, 2.), 800);
    }

    #[test]
    fn surface_holds_the_box_and_the_widest_caption() {
        for (center, side) in [((400, 600), Side::Right), ((2600, 600), Side::Left)] {
            let (bounds, j) = layout(center, side, DOCK, 2.);
            assert_eq!(j.center_in(bounds), center);
            let widest = j.capsule(u32::MAX);
            assert_eq!(widest.text.width, j.text_max);
            let inside = |r: Rect| {
                r.x >= 0
                    && r.y >= 0
                    && r.x + r.width as i32 <= bounds.width as i32
                    && r.y + r.height as i32 <= bounds.height as i32
            };
            assert!(
                inside(j.orb) && inside(j.hit) && inside(widest.pill),
                "{side:?}"
            );
            // The pill's inner end hides under the orb, its outer end is away from it.
            match side {
                Side::Right => {
                    assert!(widest.pill.x < j.center.0 && widest.text.x > j.center.0);
                    assert!(widest.pill.x > j.orb.x);
                }
                Side::Left => {
                    let end = widest.pill.x + widest.pill.width as i32;
                    assert!(
                        end > j.center.0 && widest.text.x + (widest.text.width as i32) < j.center.0
                    );
                    assert!(end < j.orb.x + j.orb.width as i32);
                }
            }
        }
    }

    #[test]
    fn capsule_text_hugs_the_orb_with_the_prototype_padding() {
        let (_, j) = layout((400, 600), Side::Right, DOCK, 1.);
        let c = j.capsule(100);
        // Pill starts 0.56 sizes left of the centre; text 1.42 sizes after that.
        assert_eq!(c.pill.x, j.center.0 - 36);
        assert_eq!(c.text.x, c.pill.x + 91);
        assert_eq!(c.pill.width, 91 + 100 + 18);
        assert_eq!(c.pill.y + c.pill.height as i32 / 2, j.center.1);
        let (_, j) = layout((2600, 600), Side::Left, DOCK, 1.);
        let c = j.capsule(100);
        assert_eq!(c.pill.x + c.pill.width as i32, j.center.0 + 36);
        assert_eq!(c.text.x, c.pill.x + 18);
    }

    #[test]
    fn hit_region_is_the_circle_only() {
        let (_, j) = at((400, 600), 2.);
        let (cx, cy) = j.center;
        let r = j.hit.width as i32 / 2;
        assert!(j.hits(cx, cy));
        assert!(j.hits(cx + r - 2, cy));
        assert!(j.hits(cx, cy - r + 1));
        // The square's corner is outside the circle.
        assert!(!j.hits(j.hit.x + 2, j.hit.y + 2));
        assert!(!j.hits(cx + r + 2, cy));
        // The rest of the box (the aura) and the caption take no clicks.
        assert!(!j.hits(j.orb.x + 4, j.orb.y + 4));
        let pill = j.capsule(200).pill;
        assert!(!j.hits(pill.x + pill.width as i32 - 10, cy));
        assert_eq!(j.radius(), j.hit.width / 2);
    }

    #[test]
    fn position_round_trips_and_keeps_the_character_on_screen() {
        for scale in [1., 1.5, 2.] {
            for (fx, fy) in [(0., 0.), (1., 1.), (0.25, 0.8), (0.5, 0.5)] {
                let p = HudPosition::new("2", fx, fy);
                let c = center_for(Some(&p), DOCK, scale, 18);
                let back = position_for("2", c, DOCK, scale);
                assert!(
                    (back.x - fx).abs() < 0.002 && (back.y - fy).abs() < 0.002,
                    "{back:?}"
                );
                let k = reach(size_px(scale));
                assert!(c.0 - k >= DOCK.x && c.0 + k <= right(DOCK));
                assert!(c.1 - k >= DOCK.y && c.1 + k <= bottom(DOCK));
            }
        }
        // A centre dragged past the edge saves as the edge.
        let p = position_for("1", (-500, 99_999), DOCK, 2.);
        assert_eq!((p.x, p.y), (0., 1.));
        // No position: centred, top_offset below the top of the work area.
        let (cx, cy) = center_for(None, DOCK, 2., 18);
        assert_eq!(cx, 1512);
        assert_eq!(cy, 50 + reach(128) + 18);
    }

    #[test]
    fn position_on_a_display_too_small_for_the_orb_centres_it() {
        let tiny = Rect {
            x: 10,
            y: 10,
            width: 100,
            height: 80,
        };
        let c = center_for(Some(&HudPosition::new("x", 1., 1.)), tiny, 1., 0);
        assert_eq!(c, (60, 50));
        assert_eq!(
            position_for("x", c, tiny, 1.),
            HudPosition::new("x", 0.5, 0.5)
        );
    }

    fn menu_at(center: (i32, i32), side: Side) -> MenuPlacement {
        menu(center, side, (544, 600), DOCK, 2.)
    }

    #[test]
    fn menu_opens_below_on_the_caption_side() {
        let m = menu_at((400, 400), Side::Right);
        assert!(!m.up);
        // Starts at the orb's left edge, size * .62 + 10 below the centre.
        assert_eq!(m.rect.x, 400 - 64);
        assert_eq!(m.rect.y, 400 + 99);
        assert_eq!(m.gaze[1], 1.);
        assert!(m.gaze[0] > 0.);
        let m = menu_at((2600, 400), Side::Left);
        assert_eq!(m.rect.x + m.rect.width as i32, 2600 + 64);
        assert!(m.gaze[0] < 0.);
    }

    #[test]
    fn menu_opens_above_without_room_below() {
        let m = menu_at((400, 1600), Side::Right);
        assert!(m.up);
        assert_eq!(m.rect.y + m.rect.height as i32, 1600 - 99);
        assert_eq!(m.gaze[1], -1.);
    }

    #[test]
    fn menu_shifts_sideways_to_stay_on_screen() {
        // Near the left edge, growing left: clamped to the margin.
        let m = menu_at((200, 400), Side::Left);
        assert_eq!(m.rect.x, DOCK.x + 16);
        // Near the right edge, growing right.
        let m = menu_at((2950, 400), Side::Right);
        assert_eq!(m.rect.x + m.rect.width as i32, right(DOCK) - 16);
        // The eyes follow the shifted panel.
        assert!(m.gaze[0] < 0.);
    }

    #[test]
    fn menu_stays_inside_every_edge() {
        let size = (544, 600);
        for cx in [0, 120, 1512, 2900, 3024] {
            for cy in [50, 200, 900, 1700, 1850] {
                for side in [Side::Left, Side::Right] {
                    let m = menu((cx, cy), side, size, DOCK, 2.);
                    let r = m.rect;
                    assert!(
                        r.x >= DOCK.x + 16 && right(r) <= right(DOCK) - 16,
                        "{cx},{cy}"
                    );
                    assert!(
                        r.y >= DOCK.y + 16 && bottom(r) <= bottom(DOCK) - 16,
                        "{cx},{cy}"
                    );
                    assert!((-1. ..=1.).contains(&m.gaze[0]));
                }
            }
        }
        // A panel taller than the free room above and below stays on screen.
        let m = menu((1512, 900), Side::Right, (544, 1700), DOCK, 2.);
        assert!(!m.up);
        assert_eq!(m.rect.y, bottom(DOCK) - 1700 - 16);
        // Wider than the screen: centred.
        let m = menu((1512, 900), Side::Right, (4000, 400), DOCK, 2.);
        assert_eq!(m.rect.x, (16 + 3024 - 4000 - 16) / 2);
    }
}
