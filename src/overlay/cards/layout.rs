//! Where cards rest. A pure function of the screens, the HUD's own surfaces
//! and the cards' sizes and wishes: the same input always gives the same
//! arrangement, and no two resting rectangles ever come closer than the gap.
//!
//! Each card is placed in turn: cards placed near a point first, then the
//! default stack beside the indicator (the Pill today, the Jupie orb next),
//! then the named anchors, each in the order the cards were created. A card
//! takes its wished-for spot when that spot is free; otherwise the best free
//! spot among the candidates below.
//!
//! The default stack lines up under or over the indicator's body, centred on
//! it and kept inside the work area, and grows away from it: downward when
//! it attaches below, upward when above. It attaches on the indicator's
//! preferred side unless the stack does not fit there and the other side
//! has more room. Every rectangle the indicator occupies (orb, caption,
//! open panel) blocks every card.
//!
//! The candidates are complete: any free spot can slide up, then left, then
//! up again until both its top and its left edge touch the work area or a gap
//! around something already there. Those touching positions are exactly the
//! x values {area left, every blocker's right + gap} crossed with the y values
//! {area top, every blocker's bottom + gap}, so if a card fits anywhere, one
//! of those candidates is free. The mirrored edges are added too, so the best
//! candidate can hug a blocker from any side.
use crate::desktop::Rect;

use super::{Anchor, Attach};

/// An edge-based rectangle in global physical pixels: left, top, right, bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Bx {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl Bx {
    pub fn new(x: i32, y: i32, w: u32, h: u32) -> Self {
        Self {
            l: x,
            t: y,
            r: x.saturating_add_unsigned(w),
            b: y.saturating_add_unsigned(h),
        }
    }

    pub fn from_rect(r: Rect) -> Self {
        Self::new(r.x, r.y, r.width, r.height)
    }

    pub fn rect(self) -> Rect {
        Rect {
            x: self.l,
            y: self.t,
            width: self.w(),
            height: self.h(),
        }
    }

    pub fn w(self) -> u32 {
        self.r.saturating_sub(self.l).max(0) as u32
    }

    pub fn h(self) -> u32 {
        self.b.saturating_sub(self.t).max(0) as u32
    }

    /// True when the interiors overlap. Touching edges do not.
    pub fn overlaps(self, o: Bx) -> bool {
        self.l < o.r && o.l < self.r && self.t < o.b && o.t < self.b
    }

    pub fn inflate(self, d: i32) -> Self {
        Self {
            l: self.l - d,
            t: self.t - d,
            r: self.r + d,
            b: self.b + d,
        }
    }

    pub fn inside(self, o: Bx) -> bool {
        self.l >= o.l && self.t >= o.t && self.r <= o.r && self.b <= o.b
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }

    fn at(self, x: i32, y: i32) -> Self {
        Self::new(x, y, self.w(), self.h())
    }

    /// Distance from a point to the nearest point of this rectangle.
    pub fn distance(self, x: i32, y: i32) -> f32 {
        let dx = (self.l - x).max(0).max(x - self.r) as f32;
        let dy = (self.t - y).max(0).max(y - self.b) as f32;
        dx.hypot(dy)
    }
}

/// A display: its full bounds and the part cards may use, which leaves out
/// the menu bar, the notch and the Dock. Physical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub id: String,
    pub bounds: Rect,
    pub usable: Rect,
    /// Physical pixels per point.
    pub scale: f32,
}

impl Screen {
    pub fn px(&self, points: f32) -> i32 {
        (points * self.scale).round() as i32
    }
}

/// Spacing in points, scaled per display.
pub const MARGIN_PT: f32 = 12.;
pub const GAP_PT: f32 = 10.;
/// Half the side of the square kept clear around a point a card is placed
/// near, so the card never covers the control it is about.
pub const GUARD_PT: f32 = 18.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// The default stack beside the indicator; the top left without one.
    Indicator,
    Anchor(Anchor),
    Near {
        x: i32,
        y: i32,
    },
}

/// The indicator as the layout sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    /// Index into the screens.
    pub screen: usize,
    /// What the stack lines up with: the orb or the Pill body.
    pub body: Bx,
    /// Everything it occupies, the body included.
    pub occupied: Vec<Bx>,
    pub attach: Attach,
}

impl Spot {
    fn extent(&self) -> Bx {
        self.occupied.iter().fold(self.body, |a, b| Bx {
            l: a.l.min(b.l),
            t: a.t.min(b.t),
            r: a.r.max(b.r),
            b: a.b.max(b.b),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub key: u64,
    pub w: u32,
    pub h: u32,
    pub want: Want,
}

/// Everything the arrangement depends on.
pub struct Input<'a> {
    pub screens: &'a [Screen],
    /// Index into `screens` for anchored cards.
    pub focus: usize,
    /// HUD surfaces other than the indicator that cards keep clear of.
    pub obstacles: &'a [Bx],
    /// Cards on their way out: they keep their place until they are gone.
    pub fixed: &'a [Bx],
    pub indicator: Option<&'a Spot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    pub key: u64,
    pub screen: usize,
    pub bx: Bx,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Arrangement {
    pub placed: Vec<Placed>,
    /// Cards with no free spot, in placement order.
    pub unplaced: Vec<u64>,
}

impl Arrangement {
    pub fn get(&self, key: u64) -> Option<&Placed> {
        self.placed.iter().find(|p| p.key == key)
    }
}

/// The screen a point is on, or the nearest one.
pub fn screen_at(screens: &[Screen], x: i32, y: i32) -> Option<usize> {
    screens
        .iter()
        .position(|s| Bx::from_rect(s.bounds).contains(x, y))
        .or_else(|| {
            (0..screens.len()).min_by(|&a, &b| {
                let da = Bx::from_rect(screens[a].bounds).distance(x, y);
                let db = Bx::from_rect(screens[b].bounds).distance(x, y);
                da.total_cmp(&db)
            })
        })
}

fn guard(screen: &Screen, x: i32, y: i32) -> Bx {
    let g = screen.px(GUARD_PT);
    Bx {
        l: x - g,
        t: y - g,
        r: x + g,
        b: y + g,
    }
}

/// Which way a group grows from its anchor.
fn flows_up(anchor: Anchor) -> bool {
    matches!(
        anchor,
        Anchor::BottomLeft | Anchor::Bottom | Anchor::BottomRight
    )
}

fn anchor_x(anchor: Anchor, area: Bx, w: i32) -> i32 {
    match anchor {
        Anchor::TopLeft | Anchor::Left | Anchor::BottomLeft => area.l,
        Anchor::TopRight | Anchor::Right | Anchor::BottomRight => area.r - w,
        Anchor::Top | Anchor::Center | Anchor::Bottom => area.l + (area.r - area.l - w) / 2,
    }
}

fn anchor_y(anchor: Anchor, area: Bx, h: i32) -> i32 {
    match anchor {
        Anchor::TopLeft | Anchor::Top | Anchor::TopRight => area.t,
        Anchor::Left | Anchor::Center | Anchor::Right => area.t + (area.b - area.t - h) / 2,
        Anchor::BottomLeft | Anchor::Bottom | Anchor::BottomRight => area.b - h,
    }
}

/// The groups that stack: one per anchor and one beside the indicator.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Anchor(Anchor),
    Indicator,
}

/// Whether the default stack grows upward from the indicator's top.
fn indicator_up(spot: &Spot, area: Bx, gap: i32, need: i32) -> bool {
    let extent = spot.extent();
    let below = area.b - (extent.b + gap);
    let above = (extent.t - gap) - area.t;
    match spot.attach {
        Attach::Auto => above > below,
        Attach::Below => below < need && above > below,
        Attach::Above => !(above < need && below > above),
    }
}

enum Goal {
    /// Stay in the group's column, moving along its flow before across it.
    Flow { x: i32, y: i32, up: bool },
    /// As close to the point as the guard allows.
    Near { x: i32, y: i32 },
}

impl Goal {
    fn score(&self, c: Bx) -> f32 {
        match *self {
            Goal::Flow { x, y, up } => {
                let dx = (c.l - x).abs() as f32;
                let along = if up { y - c.t } else { c.t - y };
                let dy = if along >= 0 {
                    along as f32
                } else {
                    // Against the flow costs more: a stack keeps its order.
                    -along as f32 * 4.
                };
                dx * 2. + dy
            }
            Goal::Near { x, y } => {
                // Prefer below, then right, as a tooltip would sit.
                let above = if c.b <= y { 6. } else { 0. };
                let left = if c.r <= x { 3. } else { 0. };
                c.distance(x, y) + above + left
            }
        }
    }
}

/// Placement order: near points, then the default stack, then the anchors.
fn rank(want: Want) -> u8 {
    match want {
        Want::Near { .. } => 0,
        Want::Indicator => 1,
        Want::Anchor(_) => 2,
    }
}

/// Place every item. See the module comment for the guarantee.
pub fn arrange(input: &Input<'_>, items: &[Item]) -> Arrangement {
    let mut out = Arrangement::default();
    if input.screens.is_empty() {
        out.unplaced = items.iter().map(|i| i.key).collect();
        return out;
    }
    let focus = input.focus.min(input.screens.len() - 1);
    let spot = input.indicator.filter(|s| s.screen < input.screens.len());
    // The side the default stack takes, from the room its cards need.
    let up = spot.map(|spot| {
        let screen = &input.screens[spot.screen];
        let gap = screen.px(GAP_PT);
        let area = Bx::from_rect(screen.usable).inflate(-screen.px(MARGIN_PT));
        let need = items
            .iter()
            .filter(|i| i.want == Want::Indicator)
            .map(|i| i.h as i32 + gap)
            .sum();
        indicator_up(spot, area, gap, need)
    });
    // Near points stay visible: their guards block every card.
    let guards: Vec<Bx> = items
        .iter()
        .filter_map(|item| match item.want {
            Want::Near { x, y } => {
                let s = screen_at(input.screens, x, y)?;
                Some(guard(&input.screens[s], x, y))
            }
            Want::Anchor(_) | Want::Indicator => None,
        })
        .collect();
    let mut order: Vec<&Item> = items.iter().collect();
    order.sort_by_key(|i| (rank(i.want), i.key));
    // The last card placed in each group, per screen.
    let mut tails: Vec<(usize, Group, Bx)> = Vec::new();
    for item in order {
        // Without an indicator the default stack is the top-left group.
        let want = match (item.want, spot) {
            (Want::Indicator, None) => Want::Anchor(Anchor::TopLeft),
            (want, _) => want,
        };
        let screen_index = match (want, spot) {
            (Want::Near { x, y }, _) => screen_at(input.screens, x, y).unwrap_or(focus),
            (Want::Indicator, Some(spot)) => spot.screen,
            _ => focus,
        };
        let screen = &input.screens[screen_index];
        let margin = screen.px(MARGIN_PT);
        let gap = screen.px(GAP_PT);
        let area = Bx::from_rect(screen.usable).inflate(-margin);
        let (w, h) = (item.w as i32, item.h as i32);
        if w <= 0 || h <= 0 || w > area.r - area.l || h > area.b - area.t {
            out.unplaced.push(item.key);
            continue;
        }
        let mut blockers: Vec<Bx> = Vec::new();
        blockers.extend_from_slice(input.obstacles);
        blockers.extend_from_slice(input.fixed);
        blockers.extend_from_slice(&guards);
        if let Some(spot) = spot {
            blockers.extend_from_slice(&spot.occupied);
            blockers.push(spot.body);
        }
        blockers.extend(out.placed.iter().map(|p| p.bx));
        let shape = Bx::new(0, 0, item.w, item.h);
        let tail = |group: Group| {
            tails
                .iter()
                .rev()
                .find(|(s, g, _)| *s == screen_index && *g == group)
                .map(|(_, _, bx)| *bx)
        };
        let (desired, goal) = match want {
            Want::Near { x, y } => {
                let g = screen.px(GUARD_PT);
                (shape.at(x + g + gap, y + g + gap), Goal::Near { x, y })
            }
            Want::Indicator => {
                let spot = spot.expect("mapped to the top left without one");
                let up = up.unwrap_or(false);
                let centre = (spot.body.l + spot.body.r) / 2;
                let x = (centre - w / 2).clamp(area.l, (area.r - w).max(area.l));
                let extent = spot.extent();
                let y = match tail(Group::Indicator) {
                    Some(last) if up => last.t - gap - h,
                    Some(last) => last.b + gap,
                    None if up => (extent.t - gap - h).min(area.b - h),
                    None => (extent.b + gap).max(area.t),
                };
                (shape.at(x, y), Goal::Flow { x, y, up })
            }
            Want::Anchor(anchor) => {
                let up = flows_up(anchor);
                let x = anchor_x(anchor, area, w);
                let tail = tail(Group::Anchor(anchor));
                let y = match tail {
                    Some(last) if up => last.t - gap - h,
                    Some(last) => last.b + gap,
                    None => anchor_y(anchor, area, h),
                };
                (shape.at(x, y), Goal::Flow { x, y, up })
            }
        };
        let free = |c: Bx| c.inside(area) && blockers.iter().all(|b| !c.overlaps(b.inflate(gap)));
        let chosen = if free(desired) {
            Some(desired)
        } else {
            let mut xs = vec![area.l, area.r - w, desired.l];
            let mut ys = vec![area.t, area.b - h, desired.t];
            for b in &blockers {
                xs.extend([b.r + gap, b.l - gap - w]);
                ys.extend([b.b + gap, b.t - gap - h]);
            }
            xs.sort_unstable();
            xs.dedup();
            ys.sort_unstable();
            ys.dedup();
            let mut best: Option<(f32, Bx)> = None;
            for &y in &ys {
                for &x in &xs {
                    let c = shape.at(x, y);
                    if !free(c) {
                        continue;
                    }
                    let score = goal.score(c);
                    // Ties keep the first in (y, x) order: deterministic.
                    if best.is_none_or(|(s, _)| score < s) {
                        best = Some((score, c));
                    }
                }
            }
            best.map(|(_, c)| c)
        };
        match chosen {
            Some(bx) => {
                match want {
                    Want::Anchor(anchor) => tails.push((screen_index, Group::Anchor(anchor), bx)),
                    Want::Indicator => tails.push((screen_index, Group::Indicator, bx)),
                    Want::Near { .. } => {}
                }
                out.placed.push(Placed {
                    key: item.key,
                    screen: screen_index,
                    bx,
                });
            }
            None => out.unplaced.push(item.key),
        }
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A tiny deterministic generator, so property tests need no new crate.
    pub struct Rng(u64);

    impl Rng {
        pub fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
        }
        pub fn next(&mut self) -> u64 {
            // xorshift64*
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        pub fn range(&mut self, lo: i64, hi: i64) -> i64 {
            if hi <= lo {
                return lo;
            }
            lo + (self.next() % (hi - lo + 1) as u64) as i64
        }
        pub fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
        pub fn chance(&mut self, percent: u64) -> bool {
            self.next() % 100 < percent
        }
    }

    pub fn screen(id: &str, x: i32, w_pt: u32, h_pt: u32, scale: f32) -> Screen {
        let (w, h) = ((w_pt as f32 * scale) as u32, (h_pt as f32 * scale) as u32);
        let menu = (24. * scale) as u32;
        let dock = (70. * scale) as u32;
        Screen {
            id: id.into(),
            bounds: Rect {
                x,
                y: 0,
                width: w,
                height: h,
            },
            usable: Rect {
                x,
                y: menu as i32,
                width: w,
                height: h - menu - dock,
            },
            scale,
        }
    }

    fn anchors() -> [Anchor; 9] {
        [
            Anchor::TopLeft,
            Anchor::Top,
            Anchor::TopRight,
            Anchor::Left,
            Anchor::Center,
            Anchor::Right,
            Anchor::BottomLeft,
            Anchor::Bottom,
            Anchor::BottomRight,
        ]
    }

    /// Every invariant the overlay promises, for one arrangement.
    pub fn check(input: &Input<'_>, items: &[Item], out: &Arrangement) {
        let gap_of = |s: usize| input.screens[s].px(GAP_PT);
        for (i, p) in out.placed.iter().enumerate() {
            let s = &input.screens[p.screen];
            let area = Bx::from_rect(s.usable).inflate(-s.px(MARGIN_PT));
            assert!(
                p.bx.inside(area),
                "card {} off its work area: {:?} vs {area:?}",
                p.key,
                p.bx
            );
            let item = items.iter().find(|it| it.key == p.key).unwrap();
            assert_eq!((p.bx.w(), p.bx.h()), (item.w, item.h), "card resized");
            let gap = gap_of(p.screen);
            let indicator: Vec<Bx> = input
                .indicator
                .map(|s| s.occupied.iter().copied().chain([s.body]).collect())
                .unwrap_or_default();
            for o in input.obstacles.iter().chain(input.fixed).chain(&indicator) {
                assert!(
                    !p.bx.overlaps(o.inflate(gap)),
                    "card {} on an obstacle {o:?}",
                    p.key
                );
            }
            for it in items {
                if let Want::Near { x, y } = it.want
                    && let Some(si) = screen_at(input.screens, x, y)
                {
                    let g = guard(&input.screens[si], x, y);
                    assert!(
                        !p.bx.overlaps(g.inflate(gap)),
                        "card {} covers a near point",
                        p.key
                    );
                }
            }
            for q in &out.placed[i + 1..] {
                let gap = gap_of(p.screen).min(gap_of(q.screen));
                assert!(
                    !p.bx.overlaps(q.bx.inflate(gap)),
                    "cards {} and {} overlap: {:?} {:?}",
                    p.key,
                    q.key,
                    p.bx,
                    q.bx
                );
            }
        }
        assert_eq!(out.placed.len() + out.unplaced.len(), items.len());
    }

    #[test]
    fn default_stack_runs_down_from_the_top_left_corner() {
        let screens = [screen("a", 0, 1512, 982, 2.)];
        let input = Input {
            screens: &screens,
            focus: 0,
            obstacles: &[],
            fixed: &[],
            indicator: None,
        };
        let items: Vec<Item> = (0..3)
            .map(|k| Item {
                key: k,
                w: 560,
                h: 120 + 40 * k as u32,
                want: Want::Anchor(Anchor::TopLeft),
            })
            .collect();
        let out = arrange(&input, &items);
        check(&input, &items, &out);
        let s = &screens[0];
        let (m, g) = (s.px(MARGIN_PT), s.px(GAP_PT));
        assert_eq!(out.placed[0].bx.l, m);
        assert_eq!(out.placed[0].bx.t, s.usable.y + m);
        for pair in out.placed.windows(2) {
            assert_eq!(pair[1].bx.l, pair[0].bx.l, "a stack keeps one column");
            assert_eq!(pair[1].bx.t, pair[0].bx.b + g, "and one gap");
        }
    }

    fn spot_at(s: &Screen, x: i32, y: i32, panel: Option<bool>, attach: Attach) -> Spot {
        let size = s.px(56.);
        let body = Bx::new(x, y, size as u32, size as u32);
        let usable = Bx::from_rect(s.usable);
        let occupied = panel
            .map(|below| {
                let (w, h) = (s.px(340.), s.px(300.));
                let l = ((body.l + body.r) / 2 - w / 2).clamp(usable.l, usable.r - w);
                let t = if below {
                    body.b + s.px(8.)
                } else {
                    body.t - s.px(8.) - h
                };
                Bx::new(l, t, w as u32, h as u32)
            })
            .into_iter()
            .collect();
        Spot {
            screen: 0,
            body,
            occupied,
            attach,
        }
    }

    #[test]
    fn property_the_default_stack_follows_the_indicator_to_every_edge() {
        let mut rng = Rng::new(0x0A1B);
        for (w_pt, h_pt) in [(1280, 800), (1512, 982), (1920, 1080)] {
            for scale in [1., 2.] {
                let screens = [screen("a", 0, w_pt, h_pt, scale)];
                let s = &screens[0];
                let usable = Bx::from_rect(s.usable);
                let size = s.px(56.);
                let inset = s.px(8.);
                let xs = [
                    usable.l + inset,
                    (usable.l + usable.r - size) / 2,
                    usable.r - inset - size,
                ];
                let ys = [
                    usable.t + inset,
                    (usable.t + usable.b - size) / 2,
                    usable.b - inset - size,
                ];
                for &x in &xs {
                    for &y in &ys {
                        for panel in [None, Some(true), Some(false)] {
                            // A panel needs room on its side of the orb.
                            if panel == Some(false) && y - usable.t < s.px(320.)
                                || panel == Some(true) && usable.b - y < s.px(380.)
                            {
                                continue;
                            }
                            for attach in [Attach::Auto, Attach::Below, Attach::Above] {
                                let spot = spot_at(s, x, y, panel, attach);
                                let input = Input {
                                    screens: &screens,
                                    focus: 0,
                                    obstacles: &[],
                                    fixed: &[],
                                    indicator: Some(&spot),
                                };
                                let items: Vec<Item> = (0..rng.range(1, 5) as u64)
                                    .map(|key| Item {
                                        key,
                                        w: s.px(rng.range(200, 340) as f32) as u32,
                                        h: s.px(rng.range(40, 140) as f32) as u32,
                                        want: Want::Indicator,
                                    })
                                    .collect();
                                let out = arrange(&input, &items);
                                check(&input, &items, &out);
                                assert_eq!(arrange(&input, &items), out, "deterministic");
                                let area = usable.inflate(-s.px(MARGIN_PT));
                                let gap = s.px(GAP_PT);
                                let extent = spot.extent();
                                let need: i32 = items.iter().map(|i| i.h as i32 + gap).sum();
                                let room_below = area.b - (extent.b + gap);
                                let room_above = (extent.t - gap) - area.t;
                                let up = indicator_up(&spot, area, gap, need);
                                match attach {
                                    Attach::Below if need <= room_below => assert!(!up),
                                    Attach::Above if need <= room_above => assert!(up),
                                    _ => {}
                                }
                                let room = if up { room_above } else { room_below };
                                if need > room {
                                    continue;
                                }
                                // It all fits on that side: one column in order,
                                // the first card one gap from the indicator.
                                assert!(out.unplaced.is_empty());
                                let first = out.placed[0].bx;
                                if up {
                                    assert_eq!(first.b, extent.t - gap);
                                } else {
                                    assert_eq!(first.t, extent.b + gap);
                                }
                                let centre = (spot.body.l + spot.body.r) / 2;
                                for p in &out.placed {
                                    let c = (p.bx.l + p.bx.r) / 2;
                                    let clamped = p.bx.l == area.l || p.bx.r == area.r;
                                    assert!(
                                        (c - centre).abs() <= 1 || clamped,
                                        "centred on the orb"
                                    );
                                    if up {
                                        assert!(p.bx.b <= extent.t - gap);
                                    } else {
                                        assert!(p.bx.t >= extent.b + gap);
                                    }
                                }
                                for pair in out.placed.windows(2) {
                                    if up {
                                        assert_eq!(pair[1].bx.b, pair[0].bx.t - gap);
                                    } else {
                                        assert_eq!(pair[1].bx.t, pair[0].bx.b + gap);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn without_an_indicator_the_default_stack_is_the_top_left_column() {
        let screens = [screen("a", 0, 1512, 982, 2.)];
        let input = Input {
            screens: &screens,
            focus: 0,
            obstacles: &[],
            fixed: &[],
            indicator: None,
        };
        let items = [Item {
            key: 1,
            w: 400,
            h: 100,
            want: Want::Indicator,
        }];
        let out = arrange(&input, &items);
        let s = &screens[0];
        assert_eq!(
            (out.placed[0].bx.l, out.placed[0].bx.t),
            (s.px(MARGIN_PT), s.usable.y + s.px(MARGIN_PT))
        );
    }

    #[test]
    fn a_pill_dragged_to_the_corner_pushes_the_stack_below_it() {
        let screens = [screen("a", 0, 1512, 982, 2.)];
        let s = &screens[0];
        let pill = Bx::new(s.px(20.), s.usable.y + s.px(14.), 480, 88);
        let input = Input {
            screens: &screens,
            focus: 0,
            obstacles: &[pill],
            fixed: &[],
            indicator: None,
        };
        let items = [Item {
            key: 1,
            w: 560,
            h: 140,
            want: Want::Anchor(Anchor::TopLeft),
        }];
        let out = arrange(&input, &items);
        check(&input, &items, &out);
        let bx = out.placed[0].bx;
        assert_eq!(bx.l, s.px(MARGIN_PT), "stays in its column");
        assert_eq!(bx.t, pill.b + s.px(GAP_PT), "directly under the Pill");
    }

    #[test]
    fn a_card_near_a_point_sits_beside_it_without_covering_it() {
        let screens = [screen("a", 0, 1512, 982, 2.)];
        let s = &screens[0];
        let input = Input {
            screens: &screens,
            focus: 0,
            obstacles: &[],
            fixed: &[],
            indicator: None,
        };
        for (x, y) in [
            (1500, 900),
            (40, 120),
            (2980, 100),
            (2980, 1700),
            (1512, 1800),
        ] {
            let items = [Item {
                key: 7,
                w: 560,
                h: 160,
                want: Want::Near { x, y },
            }];
            let out = arrange(&input, &items);
            check(&input, &items, &out);
            let bx = out.placed[0].bx;
            assert!(!bx.contains(x, y));
            let reach = s.px(GUARD_PT + GAP_PT) as f32 * std::f32::consts::SQRT_2 + 2.;
            assert!(
                bx.distance(x, y) <= reach,
                "card at {bx:?} is {} px from ({x},{y})",
                bx.distance(x, y)
            );
        }
    }

    #[test]
    fn a_point_at_the_corner_works_as_an_anchor() {
        let screens = [screen("a", 0, 1512, 982, 2.)];
        let s = &screens[0];
        let input = Input {
            screens: &screens,
            focus: 0,
            obstacles: &[],
            fixed: &[],
            indicator: None,
        };
        let corner = (s.bounds.width as i32 - 1, s.usable.y);
        let items = [Item {
            key: 1,
            w: 560,
            h: 160,
            want: Want::Near {
                x: corner.0,
                y: corner.1,
            },
        }];
        let out = arrange(&input, &items);
        check(&input, &items, &out);
        let bx = out.placed[0].bx;
        assert!(bx.r <= corner.0 && bx.t < s.usable.y + s.px(80.), "{bx:?}");
    }

    #[test]
    fn groups_grow_away_from_their_edge() {
        let screens = [screen("a", 0, 1512, 982, 1.)];
        let input = Input {
            screens: &screens,
            focus: 0,
            obstacles: &[],
            fixed: &[],
            indicator: None,
        };
        for anchor in anchors() {
            let items: Vec<Item> = (0..3)
                .map(|k| Item {
                    key: k,
                    w: 300,
                    h: 80,
                    want: Want::Anchor(anchor),
                })
                .collect();
            let out = arrange(&input, &items);
            check(&input, &items, &out);
            let tops: Vec<i32> = out.placed.iter().map(|p| p.bx.t).collect();
            if flows_up(anchor) {
                assert!(tops.windows(2).all(|w| w[1] < w[0]), "{anchor:?} {tops:?}");
            } else {
                assert!(tops.windows(2).all(|w| w[1] > w[0]), "{anchor:?} {tops:?}");
            }
        }
    }

    #[test]
    fn leaving_cards_keep_their_place_until_gone() {
        let screens = [screen("a", 0, 1512, 982, 2.)];
        let s = &screens[0];
        let first = Bx::new(s.px(MARGIN_PT), s.usable.y + s.px(MARGIN_PT), 560, 120);
        let input = Input {
            screens: &screens,
            focus: 0,
            obstacles: &[],
            fixed: &[first],
            indicator: None,
        };
        let items = [Item {
            key: 2,
            w: 560,
            h: 120,
            want: Want::Anchor(Anchor::TopLeft),
        }];
        let out = arrange(&input, &items);
        check(&input, &items, &out);
        assert_eq!(out.placed[0].bx.t, first.b + s.px(GAP_PT));
    }

    #[test]
    fn oversized_and_crowded_cards_are_reported_not_squeezed() {
        let screens = [screen("a", 0, 400, 300, 1.)];
        let input = Input {
            screens: &screens,
            focus: 0,
            obstacles: &[],
            fixed: &[],
            indicator: None,
        };
        let items: Vec<Item> = (0..6)
            .map(|k| Item {
                key: k,
                w: 340,
                h: 60,
                want: Want::Anchor(Anchor::TopLeft),
            })
            .chain([Item {
                key: 99,
                w: 900,
                h: 40,
                want: Want::Anchor(Anchor::TopLeft),
            }])
            .collect();
        let out = arrange(&input, &items);
        check(&input, &items, &out);
        assert!(out.unplaced.contains(&99));
        assert!(!out.unplaced.is_empty() && out.placed.len() < 6);
    }

    fn random_case(rng: &mut Rng) -> (Vec<Screen>, Vec<Bx>, Vec<Bx>, Vec<Item>, usize) {
        let scale = if rng.chance(50) { 2. } else { 1. };
        let sizes = [
            (1280, 800),
            (1440, 900),
            (1512, 982),
            (1728, 1117),
            (1920, 1080),
            (2560, 1440),
        ];
        let (w, h) = sizes[rng.range(0, sizes.len() as i64 - 1) as usize];
        let mut screens = vec![screen("main", 0, w, h, scale)];
        if rng.chance(35) {
            let (w2, h2) = sizes[rng.range(0, sizes.len() as i64 - 1) as usize];
            let scale2 = if rng.chance(50) { 2. } else { 1. };
            screens.push(screen(
                "side",
                screens[0].bounds.width as i32,
                w2,
                h2,
                scale2,
            ));
        }
        let mut obstacles = Vec::new();
        for s in &screens {
            if rng.chance(70) {
                // A Pill anywhere it can be dragged.
                let (pw, ph) = (s.px(rng.range(150, 420) as f32), s.px(44.));
                let x = rng.range(
                    s.usable.x as i64,
                    (s.usable.x + s.usable.width as i32 - pw) as i64,
                );
                let y = rng.range(
                    s.usable.y as i64,
                    (s.usable.y + s.usable.height as i32 - ph) as i64,
                );
                let pill = Bx::new(x as i32, y as i32, pw as u32, ph as u32);
                obstacles.push(pill);
                if rng.chance(30) {
                    let panel = Bx::new(
                        pill.l,
                        pill.b + s.px(8.),
                        s.px(300.) as u32,
                        s.px(330.) as u32,
                    );
                    obstacles.push(panel);
                }
            }
        }
        let mut fixed = Vec::new();
        if rng.chance(20) {
            let s = &screens[0];
            fixed.push(Bx::new(
                s.usable.x + s.px(12.),
                s.usable.y + s.px(12.),
                s.px(300.) as u32,
                s.px(70.) as u32,
            ));
        }
        let n = rng.range(1, 8) as u64;
        let items = (0..n)
            .map(|key| {
                let s = &screens[rng.range(0, screens.len() as i64 - 1) as usize];
                let want = if rng.chance(30) {
                    let x = rng.range(
                        s.bounds.x as i64,
                        (s.bounds.x + s.bounds.width as i32 - 1) as i64,
                    );
                    let y = rng.range(
                        s.bounds.y as i64,
                        (s.bounds.y + s.bounds.height as i32 - 1) as i64,
                    );
                    Want::Near {
                        x: x as i32,
                        y: y as i32,
                    }
                } else if rng.chance(30) {
                    Want::Indicator
                } else {
                    Want::Anchor(anchors()[rng.range(0, 8) as usize])
                };
                Item {
                    key: key * 3 + 1,
                    w: s.px(rng.range(200, 340) as f32) as u32,
                    h: s.px(rng.range(40, 240) as f32) as u32,
                    want,
                }
            })
            .collect();
        let focus = rng.range(0, screens.len() as i64 - 1) as usize;
        (screens, obstacles, fixed, items, focus)
    }

    #[test]
    fn property_no_overlap_never_off_screen_and_deterministic() {
        let mut rng = Rng::new(0xD35C_D1E5);
        for case in 0..3000 {
            let (screens, obstacles, fixed, items, focus) = random_case(&mut rng);
            let input = Input {
                screens: &screens,
                focus,
                obstacles: &obstacles,
                fixed: &fixed,
                indicator: None,
            };
            let out = arrange(&input, &items);
            check(&input, &items, &out);
            assert_eq!(
                arrange(&input, &items),
                out,
                "case {case} is not deterministic"
            );
            // Adding a card never moves the cards placed before it in order.
            let mut more = items.clone();
            more.push(Item {
                key: 10_000,
                w: screens[focus].px(300.) as u32,
                h: screens[focus].px(80.) as u32,
                want: Want::Anchor(Anchor::TopLeft),
            });
            let grown = arrange(&input, &more);
            check(&input, &more, &grown);
            for p in &out.placed {
                assert_eq!(
                    grown.get(p.key).map(|q| q.bx),
                    Some(p.bx),
                    "case {case}: card {} moved",
                    p.key
                );
            }
        }
    }

    #[test]
    fn property_a_card_left_unplaced_had_no_free_spot_at_all() {
        let mut rng = Rng::new(42);
        for _ in 0..400 {
            // Small screens so a brute-force scan of every pixel stays cheap.
            let screens = [Screen {
                id: "s".into(),
                bounds: Rect {
                    x: 0,
                    y: 0,
                    width: 220,
                    height: 160,
                },
                usable: Rect {
                    x: 0,
                    y: 10,
                    width: 220,
                    height: 140,
                },
                scale: 1.,
            }];
            let obstacles: Vec<Bx> = (0..rng.range(0, 3))
                .map(|_| {
                    Bx::new(
                        rng.range(0, 200) as i32,
                        rng.range(0, 140) as i32,
                        rng.range(10, 90) as u32,
                        rng.range(10, 50) as u32,
                    )
                })
                .collect();
            let items: Vec<Item> = (0..rng.range(1, 7) as u64)
                .map(|key| Item {
                    key,
                    w: rng.range(30, 120) as u32,
                    h: rng.range(15, 60) as u32,
                    want: if rng.chance(25) {
                        Want::Near {
                            x: rng.range(0, 219) as i32,
                            y: rng.range(0, 159) as i32,
                        }
                    } else {
                        Want::Anchor(anchors()[rng.range(0, 8) as usize])
                    },
                })
                .collect();
            let input = Input {
                screens: &screens,
                focus: 0,
                obstacles: &obstacles,
                fixed: &[],
                indicator: None,
            };
            let out = arrange(&input, &items);
            check(&input, &items, &out);
            // Replay the order: a card is unplaced only if nothing was free
            // among the blockers placed before it.
            let mut order: Vec<&Item> = items.iter().collect();
            order.sort_by_key(|i| (rank(i.want), i.key));
            let s = &screens[0];
            let gap = s.px(GAP_PT);
            let area = Bx::from_rect(s.usable).inflate(-s.px(MARGIN_PT));
            let guards: Vec<Bx> = items
                .iter()
                .filter_map(|i| match i.want {
                    Want::Near { x, y } => Some(guard(s, x, y)),
                    _ => None,
                })
                .collect();
            let mut before: Vec<Bx> = Vec::new();
            for item in order {
                if let Some(p) = out.get(item.key) {
                    before.push(p.bx);
                    continue;
                }
                let blockers: Vec<Bx> = obstacles
                    .iter()
                    .chain(&guards)
                    .chain(&before)
                    .copied()
                    .collect();
                for y in area.t..=area.b - item.h as i32 {
                    for x in area.l..=area.r - item.w as i32 {
                        let c = Bx::new(x, y, item.w, item.h);
                        let free = blockers.iter().all(|b| !c.overlaps(b.inflate(gap)));
                        assert!(
                            !free,
                            "card {} left out although ({x},{y}) was free",
                            item.key
                        );
                    }
                }
            }
        }
    }
}
