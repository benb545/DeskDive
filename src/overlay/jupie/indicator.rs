//! Where the Jupie indicator is, for surfaces that must stay clear of it.
//!
//! Message cards stack next to the indicator: below it, or above it when the
//! orb is in the lower half of its screen. They must never cover the orb,
//! its caption pill or the open quick panel. [`Indicator`] lists those
//! rectangles and says which way to stack; [`Indicator::card`] places one
//! card of a stack by those rules. All rectangles are global physical pixels.

use crate::desktop::Rect;

/// Which way cards stack from the indicator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Attach {
    Below,
    Above,
}

/// The rectangles the indicator occupies right now.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Indicator {
    /// The display the indicator is on.
    pub display: String,
    /// The display's work area, which cards must stay inside.
    pub work_area: Rect,
    /// Physical pixels per layout unit on that display.
    pub scale: f32,
    /// The drawn character (not its transparent box).
    pub orb: Rect,
    /// The caption pill while it is visible, at its current width.
    pub caption: Option<Rect>,
    /// The quick panel while it is open.
    pub panel: Option<Rect>,
    /// Where cards go.
    pub attach: Attach,
    /// The horizontal line cards align with: the orb centre.
    pub anchor_x: i32,
}

fn right(r: Rect) -> i32 {
    r.x.saturating_add_unsigned(r.width)
}

fn bottom(r: Rect) -> i32 {
    r.y.saturating_add_unsigned(r.height)
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < right(b) && b.x < right(a) && a.y < bottom(b) && b.y < bottom(a)
}

/// Gap between the indicator and the first card, and between cards, in layout units.
pub const CARD_GAP: f32 = 10.;

impl Indicator {
    /// Cards stack below an orb in the upper half of its work area, else above.
    pub fn attach_for(orb: Rect, work_area: Rect) -> Attach {
        let room_below = bottom(work_area) - bottom(orb);
        let room_above = orb.y - work_area.y;
        if room_below >= room_above {
            Attach::Below
        } else {
            Attach::Above
        }
    }

    /// Every rectangle a card must not cover.
    pub fn occupied(&self) -> impl Iterator<Item = Rect> + '_ {
        std::iter::once(self.orb)
            .chain(self.caption)
            .chain(self.panel)
    }

    /// The smallest rectangle around everything occupied.
    pub fn bounds(&self) -> Rect {
        let mut it = self.occupied();
        let first = it.next().unwrap_or(self.orb);
        it.fold(first, |a, b| {
            let x = a.x.min(b.x);
            let y = a.y.min(b.y);
            Rect {
                x,
                y,
                width: (right(a).max(right(b)) - x) as u32,
                height: (bottom(a).max(bottom(b)) - y) as u32,
            }
        })
    }

    /// Whether a rectangle covers any part of the indicator.
    pub fn covers(&self, r: Rect) -> bool {
        self.occupied().any(|o| overlaps(o, r))
    }

    /// Where the next card of a stack goes. `stacked` is the height of the
    /// cards already placed, gaps included. Cards are centred on the orb,
    /// shifted to stay in the work area, and start past everything occupied
    /// in the stacking direction, so they never cover the indicator. None
    /// when the card does not fit on that side any more.
    pub fn card(&self, (width, height): (u32, u32), stacked: u32) -> Option<Rect> {
        let gap = (CARD_GAP * self.scale).round() as i32;
        let w = width.min(self.work_area.width) as i32;
        let x = (self.anchor_x - w / 2).clamp(self.work_area.x, right(self.work_area) - w);
        // Only what lies in the card's column pushes it away.
        let column = Rect {
            x,
            y: self.work_area.y,
            width: w as u32,
            height: self.work_area.height,
        };
        let blocking = self.occupied().filter(|o| overlaps(*o, column));
        let y = match self.attach {
            Attach::Below => {
                let edge = blocking.map(bottom).max().unwrap_or(bottom(self.orb));
                let y = edge + gap + stacked as i32;
                (y + height as i32 <= bottom(self.work_area)).then_some(y)?
            }
            Attach::Above => {
                let edge = blocking.map(|o| o.y).min().unwrap_or(self.orb.y);
                let y = edge - gap - stacked as i32 - height as i32;
                (y >= self.work_area.y).then_some(y)?
            }
        };
        Some(Rect {
            x,
            y,
            width: w as u32,
            height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect {
        x: 0,
        y: 50,
        width: 3024,
        height: 1800,
    };

    fn at(cx: i32, cy: i32) -> Indicator {
        let orb = Rect {
            x: cx - 110,
            y: cy - 110,
            width: 220,
            height: 220,
        };
        Indicator {
            display: "1".into(),
            work_area: WORK,
            scale: 2.,
            orb,
            caption: None,
            panel: None,
            attach: Indicator::attach_for(orb, WORK),
            anchor_x: cx,
        }
    }

    #[test]
    fn cards_stack_toward_the_roomier_side() {
        assert_eq!(at(1512, 300).attach, Attach::Below);
        assert_eq!(at(1512, 1600).attach, Attach::Above);
    }

    #[test]
    fn cards_never_cover_the_indicator() {
        let mut i = at(1512, 300);
        i.caption = Some(Rect { x: 1440, y: 262, width: 900, height: 77 });
        i.panel = Some(Rect { x: 1448, y: 399, width: 544, height: 600 });
        let mut stacked = 0;
        let mut cards = vec![];
        while let Some(card) = i.card((800, 240), stacked) {
            assert!(!i.covers(card), "{card:?}");
            assert!(card.y >= 999 + 20, "below the open panel");
            for other in &cards {
                assert!(!overlaps(card, *other));
            }
            cards.push(card);
            stacked += 240 + 20;
        }
        assert_eq!(cards.len(), 3);
        // Above, near the bottom.
        let mut i = at(1512, 1650);
        i.caption = Some(Rect { x: 700, y: 1611, width: 900, height: 77 });
        let card = i.card((800, 240), 0).unwrap();
        assert!(!i.covers(card));
        assert_eq!(bottom(card), 1650 - 110 - 20);
        assert_eq!(i.card((800, 240), 2000), None);
    }

    #[test]
    fn cards_stay_inside_the_work_area_at_every_edge() {
        for cx in [0, 200, 1512, 2900, 3024] {
            for cy in [160, 900, 1740] {
                let i = at(cx, cy);
                if let Some(card) = i.card((1000, 300), 0) {
                    assert!(card.x >= WORK.x && right(card) <= right(WORK), "{cx},{cy}");
                    assert!(card.y >= WORK.y && bottom(card) <= bottom(WORK), "{cx},{cy}");
                    assert!(!i.covers(card));
                }
            }
        }
        // A card wider than the screen is narrowed to it.
        let card = at(1512, 300).card((5000, 100), 0).unwrap();
        assert_eq!((card.x, card.width), (0, 3024));
    }

    #[test]
    fn bounds_cover_everything_occupied() {
        let mut i = at(1000, 300);
        i.caption = Some(Rect { x: 1000, y: 260, width: 800, height: 80 });
        let b = i.bounds();
        assert_eq!((b.x, b.y, right(b), bottom(b)), (890, 190, 1800, 410));
        assert!(i.occupied().count() == 2);
    }
}
