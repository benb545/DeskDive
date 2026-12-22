//! The set of cards on screen: lifecycle, the layout pass, motion and
//! interaction. Single-threaded and clock-driven: every call takes `now`, so
//! tests step time exactly and the host thread only decides when to call.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use cosmic_text::{FontSystem, SwashCache};
use tiny_skia::Pixmap;

use super::{
    CardEvent, CardId, CardSpec, ChosenBy, CloseReason, Content, Indicator, OpenPrompt, Placement,
    layout::{self, Bx, Item, Screen, Want},
    motion::{Animated, Curve, Spring, Tween, timing},
    render::{Laid, Look},
};

/// At most this many cards at once, leaving ones not counted. The oldest
/// message makes way for a new card; an open question never does.
pub const MAX_CARDS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Accepted but not on screen yet: waiting for screens or for room that
    /// a leaving card is about to free.
    Waiting,
    Live,
    /// An option was chosen; the prompt shows it briefly, then leaves.
    Choosing {
        index: usize,
        until: Instant,
    },
    Leaving {
        done: Instant,
    },
}

struct Card {
    key: u64,
    id: CardId,
    content: Content,
    placement: Placement,
    expires: Option<Instant>,
    state: State,
    laid: Option<Laid>,
    look: Look,
    painted: Option<(Look, Arc<Pixmap>)>,
    hits: Vec<(Bx, usize)>,
    revision: u64,
    screen: usize,
    rest: Option<Bx>,
    x: Animated,
    y: Animated,
    scale: Animated,
    shrink: Option<Tween>,
    opacity: Tween,
    /// Reduce motion: the card dissolves out, jumps to here, dissolves in.
    jump: Option<(Bx, Instant)>,
    shown_at: Option<Instant>,
    /// New content of a different size, shown once its new box is clear of
    /// every other card's current box.
    incoming: Option<(Content, Option<Laid>)>,
}

impl Card {
    fn live(&self) -> bool {
        !matches!(self.state, State::Leaving { .. })
    }

    /// What the card says now, including content waiting to be shown.
    fn logical(&self) -> &Content {
        self.incoming.as_ref().map_or(&self.content, |(c, _)| c)
    }

    fn prompt(&self) -> bool {
        matches!(self.logical(), Content::Prompt { .. })
    }

    /// The size on screen now.
    fn size(&self) -> (u32, u32) {
        self.laid.as_ref().map_or((1, 1), |l| (l.w, l.h))
    }

    /// The size the layout plans for. While new content waits, room for
    /// both sizes, so neither ever reaches past its spot; once the new
    /// content shows, the deck lays out again at its own size.
    fn planned_size(&self) -> (u32, u32) {
        let (w, h) = self.size();
        match &self.incoming {
            Some((_, Some(l))) => (w.max(l.w), h.max(l.h)),
            _ => (w, h),
        }
    }

    fn moving(&mut self, now: Instant) -> bool {
        // Evaluate every value: each one settles itself.
        let x = self.x.moving(now);
        let y = self.y.moving(now);
        let s = self.scale.moving(now);
        let shrink = self.shrink.is_some_and(|t| t.moving(now));
        x || y || s || shrink || self.opacity.moving(now) || self.jump.is_some()
    }
}

/// One card as the platform should show it now.
#[derive(Clone, Debug)]
pub struct CardFrame {
    /// Stable for the card's life: one native window per key.
    pub key: u64,
    pub id: CardId,
    pub screen: String,
    /// Global physical pixels, after the pop or leave scale.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub opacity: f32,
    /// Full-size pixels; the platform scales them with the frame.
    pub pixels: Arc<Pixmap>,
    /// Changes whenever `pixels` do.
    pub revision: u64,
    pub radius_px: u32,
    /// Accept clicks now: the pointer is over an option of an armed prompt.
    pub interactive: bool,
}

pub struct Deck {
    cards: Vec<Card>,
    next_key: u64,
    screens: Vec<Screen>,
    dock: Option<String>,
    focus: Option<String>,
    obstacles: Vec<Bx>,
    indicator: Option<Indicator>,
    reduce_motion: bool,
    material: bool,
    fonts: FontSystem,
    cache: SwashCache,
    events: Vec<CardEvent>,
    pointer: Option<(i32, i32)>,
    pressed: Option<(u64, usize)>,
    dirty: bool,
}

impl Deck {
    pub fn new(material: bool) -> Self {
        Self {
            cards: Vec::new(),
            next_key: 1,
            screens: Vec::new(),
            dock: None,
            focus: None,
            obstacles: Vec::new(),
            indicator: None,
            reduce_motion: false,
            material,
            fonts: crate::overlay::render::font_system(),
            cache: SwashCache::new(),
            events: Vec::new(),
            pointer: None,
            pressed: None,
            dirty: false,
        }
    }

    pub fn take_events(&mut self) -> Vec<CardEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn set_reduce_motion(&mut self, on: bool) {
        self.reduce_motion = on;
    }

    pub fn reduce_motion(&self) -> bool {
        self.reduce_motion
    }

    /// Displays, the Pill's display, and the HUD surfaces to keep clear of.
    pub fn set_hud(
        &mut self,
        screens: Vec<Screen>,
        dock: Option<String>,
        obstacles: Vec<Bx>,
        indicator: Option<Indicator>,
        now: Instant,
    ) {
        if screens == self.screens
            && dock == self.dock
            && obstacles == self.obstacles
            && indicator == self.indicator
        {
            return;
        }
        self.screens = screens;
        self.dock = dock;
        self.obstacles = obstacles;
        self.indicator = indicator;
        self.relayout(now);
    }

    /// The display anchored cards use. None follows the Pill.
    pub fn set_focus(&mut self, display: Option<String>, now: Instant) {
        if self.focus != display {
            self.focus = display;
            self.relayout(now);
        }
    }

    pub fn open_prompt(&self) -> Option<OpenPrompt> {
        self.cards
            .iter()
            .find_map(|c| match (c.logical(), c.state) {
                (Content::Prompt { question, options }, State::Live | State::Waiting) => {
                    Some(OpenPrompt {
                        id: c.id.clone(),
                        question: question.clone(),
                        options: options.clone(),
                    })
                }
                _ => None,
            })
    }

    pub fn ids(&self) -> Vec<CardId> {
        self.cards
            .iter()
            .filter(|c| c.live())
            .map(|c| c.id.clone())
            .collect()
    }

    /// Show a card, or replace the one with the same id in place.
    pub fn show(&mut self, spec: CardSpec, now: Instant) -> CardId {
        let id = spec
            .id
            .clone()
            .unwrap_or_else(|| format!("c{}", self.next_key));
        let expires = spec.ttl.map(|ttl| now + ttl);
        if let Some(card) = self.cards.iter_mut().find(|c| c.id == id && c.live()) {
            if card.logical() != &spec.content {
                card.look.hover = None;
                card.look.pressed = None;
                if card.state == State::Waiting {
                    card.content = spec.content;
                    card.laid = None;
                    card.painted = None;
                    card.incoming = None;
                } else {
                    card.incoming = Some((spec.content, None));
                }
            }
            card.placement = spec.placement;
            card.expires = expires;
            if matches!(card.state, State::Choosing { .. }) {
                card.state = State::Live;
                card.look.selected = None;
            }
            self.relayout(now);
            return id;
        }
        if matches!(spec.content, Content::Prompt { .. }) {
            // One question at a time: an answer must never be ambiguous.
            let open: Vec<u64> = self
                .cards
                .iter()
                .filter(|c| c.live() && c.prompt())
                .map(|c| c.key)
                .collect();
            for key in open {
                self.leave(key, CloseReason::Replaced, now, Duration::ZERO);
            }
        }
        let key = self.next_key;
        self.next_key += 1;
        self.cards.push(Card {
            key,
            id: id.clone(),
            content: spec.content,
            placement: spec.placement,
            expires,
            state: State::Waiting,
            laid: None,
            look: Look {
                material: self.material,
                ..Look::default()
            },
            painted: None,
            hits: Vec::new(),
            revision: 0,
            screen: 0,
            rest: None,
            x: Animated::at(0., 0.3, now),
            y: Animated::at(0., 0.3, now),
            scale: Animated::at(1., 0.0005, now),
            shrink: None,
            opacity: Tween::rest(0., now),
            jump: None,
            shown_at: None,
            incoming: None,
        });
        // Over the cap, the oldest message leaves first.
        while self.cards.iter().filter(|c| c.live()).count() > MAX_CARDS {
            let Some(oldest) = self
                .cards
                .iter()
                .filter(|c| c.live() && !c.prompt() && c.key != key)
                .map(|c| c.key)
                .next()
            else {
                break;
            };
            self.leave(oldest, CloseReason::Evicted, now, Duration::ZERO);
        }
        self.relayout(now);
        id
    }

    pub fn remove(&mut self, id: &str, now: Instant) -> bool {
        let Some(key) = self
            .cards
            .iter()
            .find(|c| c.id == id && c.live())
            .map(|c| c.key)
        else {
            return false;
        };
        self.leave(key, CloseReason::Removed, now, Duration::ZERO);
        self.relayout(now);
        true
    }

    /// Every card leaves, newest first, a beat apart.
    pub fn clear(&mut self, reason: CloseReason, now: Instant) {
        let mut keys: Vec<u64> = self
            .cards
            .iter()
            .filter(|c| c.live())
            .map(|c| c.key)
            .collect();
        keys.reverse();
        let stagger = if self.reduce_motion {
            Duration::ZERO
        } else {
            timing::STAGGER
        };
        for (i, key) in keys.into_iter().enumerate() {
            let delay = (stagger * i as u32).min(timing::STAGGER_MAX);
            self.leave(key, reason, now, delay);
        }
        self.pressed = None;
        self.relayout(now);
    }

    /// Show the chosen option on an open prompt, then let it leave.
    pub fn choose(&mut self, id: &str, index: usize, by: ChosenBy, now: Instant) -> bool {
        let Some(card) = self
            .cards
            .iter_mut()
            .find(|c| c.id == id && matches!(c.state, State::Live | State::Waiting))
        else {
            return false;
        };
        let Content::Prompt { options, .. } = card.logical() else {
            return false;
        };
        let Some(option) = options.get(index).cloned() else {
            return false;
        };
        if card.state == State::Waiting {
            // Answered before it found room: nothing to show, it just goes.
            let key = card.key;
            self.events.push(CardEvent::Chosen {
                id: id.to_owned(),
                index,
                option,
                by,
            });
            self.leave(key, CloseReason::Answered, now, Duration::ZERO);
            self.relayout(now);
            return true;
        }
        card.state = State::Choosing {
            index,
            until: now + timing::SELECT_HOLD,
        };
        card.look.selected = Some(index);
        card.look.hover = None;
        card.look.pressed = None;
        self.pressed = None;
        self.events.push(CardEvent::Chosen {
            id: id.to_owned(),
            index,
            option,
            by,
        });
        true
    }

    fn leave(&mut self, key: u64, reason: CloseReason, now: Instant, delay: Duration) {
        let reduce = self.reduce_motion;
        let Some(card) = self.cards.iter_mut().find(|c| c.key == key) else {
            return;
        };
        if !card.live() {
            return;
        }
        self.events.push(CardEvent::Closed {
            id: card.id.clone(),
            reason,
        });
        let hidden = card.jump.is_some_and(|(_, at)| now >= at);
        if card.state == State::Waiting || card.rest.is_none() || hidden {
            // Not on screen: nothing to fade.
            card.state = State::Leaving { done: now };
            card.rest = None;
            return;
        }
        // It fades where it is: a leaving card never moves, so it is a fixed
        // obstacle for everything else until it is gone.
        let (x, y) = (card.x.value(now), card.y.value(now));
        card.x.jump(x);
        card.y.jump(y);
        let (w, h) = card.size();
        card.rest = Some(Bx::new(x.round() as i32, y.round() as i32, w, h));
        let duration = if reduce {
            timing::DISSOLVE
        } else {
            timing::FADE_OUT
        };
        let start = now + delay;
        card.opacity.go(0., duration, Curve::EaseIn, now, start);
        if !reduce {
            let mut shrink = Tween::rest(card.scale.value(now), now);
            shrink.go(timing::LEAVE_TO, duration, Curve::EaseIn, now, start);
            card.shrink = Some(shrink);
        }
        card.jump = None;
        card.look.hover = None;
        card.look.pressed = None;
        card.state = State::Leaving {
            done: start + duration,
        };
    }

    fn focus_index(&self) -> usize {
        let find = |id: &Option<String>| {
            id.as_ref()
                .and_then(|id| self.screens.iter().position(|s| &s.id == id))
        };
        find(&self.focus).or_else(|| find(&self.dock)).unwrap_or(0)
    }

    /// The indicator on its display, for the layout.
    fn spot(&self) -> Option<layout::Spot> {
        let indicator = self.indicator.as_ref()?;
        let body = Bx::from_rect(indicator.body);
        let screen =
            layout::screen_at(&self.screens, (body.l + body.r) / 2, (body.t + body.b) / 2)?;
        Some(layout::Spot {
            screen,
            body,
            occupied: indicator
                .occupied
                .iter()
                .map(|r| Bx::from_rect(*r))
                .collect(),
            attach: indicator.attach,
        })
    }

    /// Everything of the HUD a card must not pass through.
    fn hud_boxes(&self) -> Vec<Bx> {
        let mut boxes = self.obstacles.clone();
        if let Some(indicator) = &self.indicator {
            boxes.push(Bx::from_rect(indicator.body));
            boxes.extend(indicator.occupied.iter().map(|r| Bx::from_rect(*r)));
        }
        boxes
    }

    fn want(placement: Placement) -> Want {
        match placement {
            Placement::Stack => Want::Indicator,
            Placement::Anchor(a) => Want::Anchor(a),
            Placement::Near { x, y } => Want::Near { x, y },
        }
    }

    /// The layout pass: run whenever cards, sizes, screens or the HUD change.
    fn relayout(&mut self, now: Instant) {
        self.dirty = false;
        if self.screens.is_empty() {
            return;
        }
        let focus = self.focus_index();
        let spot = self.spot();
        // Lay out each card at the scale of the display it will sit on.
        for card in self.cards.iter_mut().filter(|c| c.live()) {
            let screen = match (card.placement, &spot) {
                (Placement::Near { x, y }, _) => {
                    layout::screen_at(&self.screens, x, y).unwrap_or(focus)
                }
                (Placement::Stack, Some(spot)) => spot.screen,
                _ => focus,
            };
            let scale = self.screens[screen].scale;
            if card.laid.as_ref().is_none_or(|l| l.scale() != scale) {
                card.laid = Some(Laid::new(&card.content, &mut self.fonts, scale));
                card.painted = None;
            }
            if let Some((content, laid)) = &mut card.incoming
                && laid.as_ref().is_none_or(|l| l.scale() != scale)
            {
                *laid = Some(Laid::new(content, &mut self.fonts, scale));
            }
            card.screen = screen;
        }
        loop {
            let fixed: Vec<Bx> = self
                .cards
                .iter()
                .filter(|c| !c.live())
                .filter_map(|c| c.rest)
                .collect();
            let items: Vec<Item> = self
                .cards
                .iter()
                .filter(|c| c.live())
                .map(|c| {
                    let (w, h) = c.planned_size();
                    Item {
                        key: c.key,
                        w,
                        h,
                        want: Self::want(c.placement),
                    }
                })
                .collect();
            let input = layout::Input {
                screens: &self.screens,
                focus,
                obstacles: &self.obstacles,
                fixed: &fixed,
                indicator: spot.as_ref(),
            };
            let arrangement = layout::arrange(&input, &items);
            if arrangement.unplaced.is_empty() {
                self.apply(&arrangement, now);
                return;
            }
            // Room is short. Cards on their way out will free some soon; the
            // newcomers wait for that. Otherwise the oldest message leaves.
            let unplaced = arrangement.unplaced.clone();
            if !fixed.is_empty() {
                self.apply(&arrangement, now);
                return;
            }
            let newest_unplaced = *unplaced.iter().max().unwrap();
            let victim = self
                .cards
                .iter()
                .filter(|c| {
                    c.live()
                        && !c.prompt()
                        && c.key < newest_unplaced
                        && !unplaced.contains(&c.key)
                        && c.state == State::Live
                })
                .map(|c| c.key)
                .next();
            match victim {
                Some(key) => self.leave(key, CloseReason::Evicted, now, Duration::ZERO),
                None => {
                    // Nothing can make room: these cards cannot be shown.
                    for key in unplaced {
                        self.leave(key, CloseReason::NoRoom, now, Duration::ZERO);
                    }
                    self.cards.retain(|c| c.live() || c.rest.is_some());
                }
            }
        }
    }

    fn apply(&mut self, arrangement: &layout::Arrangement, now: Instant) {
        let mut displaced = Vec::new();
        let mut moved = Vec::new();
        for card in self.cards.iter_mut().filter(|c| c.live()) {
            let Some(placed) = arrangement.get(card.key) else {
                if card.state == State::Waiting {
                    // Not on screen yet: keep waiting for room.
                    card.rest = None;
                } else {
                    // Its place went to an earlier claim (a card near a point,
                    // a moved Pill, a smaller display): it fades out.
                    displaced.push(card.key);
                }
                continue;
            };
            let bx = placed.bx;
            card.screen = placed.screen;
            if let Some((_, at)) = card.jump {
                card.jump = Some((bx, at));
            } else if card.state != State::Waiting && card.rest != Some(bx) {
                moved.push(card.key);
            }
            card.rest = Some(bx);
        }
        for key in displaced {
            self.leave(key, CloseReason::Evicted, now, Duration::ZERO);
        }
        // New targets start every move afresh on one curve. Without new
        // targets, moves in flight keep going, but are still checked against
        // cards that just stopped to fade out.
        self.plan_moves(now, !moved.is_empty());
        self.admit(now);
    }

    /// Start every move together on one curve. A move whose path would
    /// cross another card (or the Pill) on the way dissolves instead: the
    /// card fades out where it is and pops in at its new spot once clear.
    fn plan_moves(&mut self, now: Instant, restart: bool) {
        let reduce = self.reduce_motion;
        // Where each card on screen starts from, at its full size.
        let start = |c: &Card| {
            let (w, h) = c.size();
            Bx::new(
                c.x.value(now).round() as i32,
                c.y.value(now).round() as i32,
                w,
                h,
            )
        };
        struct Shown {
            key: u64,
            from: Bx,
            to: Option<Bx>,
            moving: bool,
            /// Room for the pop's overshoot around the box.
            pad: i32,
        }
        let shown: Vec<Shown> = self
            .cards
            .iter()
            // Everything visible: a card fading out for a dissolve or on
            // its way out stands still where it is.
            .filter(|c| Self::current(c, now).is_some())
            .map(|c| {
                let from = start(c);
                let to = c
                    .rest
                    .filter(|_| c.live() && c.jump.is_none())
                    .map(|r| Bx::new(r.l, r.t, from.w(), from.h()));
                let (w, h) = c.size();
                Shown {
                    key: c.key,
                    from,
                    to,
                    moving: to.is_some_and(|to| to != from),
                    pad: pop_pad(w, h),
                }
            })
            .collect();
        let hud = self.hud_boxes();
        let mut dissolve: Vec<u64> = Vec::new();
        if reduce {
            dissolve = shown.iter().filter(|s| s.moving).map(|s| s.key).collect();
        } else {
            // Newest first, so an older card keeps its smooth move.
            let mut movers: Vec<&Shown> = shown.iter().filter(|s| s.moving).collect();
            movers.sort_by_key(|s| std::cmp::Reverse(s.key));
            loop {
                let mut changed = false;
                for m in &movers {
                    if dissolve.contains(&m.key) {
                        continue;
                    }
                    let from = m.from.inflate(m.pad);
                    let to = m.to.expect("moving").inflate(m.pad);
                    let hits_card = shown.iter().filter(|o| o.key != m.key).any(|o| {
                        let still = !o.moving || dissolve.contains(&o.key);
                        if !still && !restart {
                            // Already on the shared curve together: checked
                            // when they started.
                            return false;
                        }
                        let (o0, o1) = if !still {
                            (o.from, o.to.expect("moving"))
                        } else {
                            // Standing still for the whole move; a card that
                            // is popping in counts at its full size.
                            let here = o.to.map_or(o.from, |r| union(o.from, r));
                            (here, here)
                        };
                        paths_cross(from, to, o0.inflate(o.pad), o1.inflate(o.pad))
                    });
                    let hits_hud = hud.iter().any(|&b| paths_cross(from, to, b, b));
                    if hits_card || hits_hud {
                        dissolve.push(m.key);
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        for card in self.cards.iter_mut() {
            let Some((to, moving)) = shown
                .iter()
                .find(|s| s.key == card.key)
                .and_then(|s| Some((s.to?, s.moving)))
            else {
                continue;
            };
            if dissolve.contains(&card.key) {
                // It stops where it is and fades; it reappears at its spot.
                let (x, y) = (card.x.value(now), card.y.value(now));
                card.x.jump(x);
                card.y.jump(y);
                card.opacity
                    .go(0., timing::DISSOLVE_HALF, Curve::EaseIn, now, now);
                card.jump = Some((card.rest.expect("placed"), now + timing::DISSOLVE_HALF));
            } else if !restart {
                // Keeps its move.
            } else if moving || card.x.target() != to.l as f32 || card.y.target() != to.t as f32 {
                card.x.restart(to.l as f32, Spring::REFLOW, now);
                card.y.restart(to.t as f32, Spring::REFLOW, now);
            } else if (card.x.value(now) - to.l as f32).abs() > 0.5
                || (card.y.value(now) - to.t as f32).abs() > 0.5
            {
                // Still in flight from an earlier move: rejoin the shared curve.
                card.x.restart(to.l as f32, Spring::REFLOW, now);
                card.y.restart(to.t as f32, Spring::REFLOW, now);
            }
        }
    }

    /// Where a card on screen is drawn now, with its pop or leave scale.
    fn current(card: &Card, now: Instant) -> Option<Bx> {
        if card.state == State::Waiting || card.jump.is_some_and(|(_, at)| now >= at) {
            return None;
        }
        let (w, h) = card.size();
        let scale = match card.shrink {
            Some(shrink) if !card.live() => shrink.value(now),
            _ => card.scale.value(now),
        }
        .max(0.);
        let (vw, vh) = (w as f32 * scale, h as f32 * scale);
        let x = card.x.value(now) + (w as f32 - vw) / 2.;
        let y = card.y.value(now) + (h as f32 - vh) / 2.;
        Some(Bx {
            l: x.floor() as i32,
            t: y.floor() as i32,
            r: (x + vw).ceil() as i32,
            b: (y + vh).ceil() as i32,
        })
    }

    /// The space a card on screen sweeps from now until it rests: its box
    /// where it is and where it is going, padded for the pop's overshoot.
    fn presence(card: &Card, now: Instant) -> Option<(u64, Bx, Bx)> {
        Self::current(card, now)?;
        let (w, h) = card.size();
        let pad = pop_pad(w, h);
        let here = Bx::new(
            card.x.value(now).floor() as i32,
            card.y.value(now).floor() as i32,
            w + 1,
            h + 1,
        )
        .inflate(pad);
        let there = if card.live() && card.jump.is_none() {
            Bx::new(card.x.target() as i32, card.y.target() as i32, w + 1, h + 1).inflate(pad)
        } else {
            here
        };
        Some((card.key, here, there))
    }

    /// True when nothing on screen is in `target`'s way, now or on its path.
    fn unobstructed(sweeps: &[(u64, Bx, Bx)], key: u64, target: Bx) -> bool {
        sweeps
            .iter()
            .all(|&(k, from, to)| k == key || !paths_cross(from, to, target, target))
    }

    /// Bring in placed cards whose spot is clear of every card's current
    /// box. A card still moving out of the way delays the newcomer, so a
    /// pop-in never lands on a card in flight.
    fn admit(&mut self, now: Instant) -> bool {
        let sweeps: Vec<(u64, Bx, Bx)> = self
            .cards
            .iter()
            .filter_map(|c| Self::presence(c, now))
            .collect();
        let reduce = self.reduce_motion;
        let mut admitted = false;
        for card in self.cards.iter_mut() {
            let Some(bx) = card.rest.filter(|_| card.state == State::Waiting) else {
                continue;
            };
            if !Self::unobstructed(&sweeps, card.key, bx) {
                continue;
            }
            card.state = State::Live;
            card.x.jump(bx.l as f32);
            card.y.jump(bx.t as f32);
            card.scale.jump(1.);
            let duration = if reduce {
                timing::DISSOLVE
            } else {
                timing::FADE_IN
            };
            card.opacity = Tween::rest(0., now);
            card.opacity.go(1., duration, Curve::EaseOut, now, now);
            if !reduce {
                card.scale.launch(timing::POP_FROM, Spring::POP, now);
            }
            card.shown_at = Some(now);
            admitted = true;
        }
        // New content of another size takes over once its box is clear.
        let mut swapped = false;
        for card in self.cards.iter_mut() {
            let (Some(rest), Some((_, Some(laid)))) = (card.rest, &card.incoming) else {
                continue;
            };
            if !matches!(card.state, State::Live | State::Choosing { .. }) {
                continue;
            }
            // Only at rest: a card in flight keeps its old face until it lands.
            let landed = card.jump.is_none()
                && (card.x.value(now) - rest.l as f32).abs() < 0.5
                && (card.y.value(now) - rest.t as f32).abs() < 0.5;
            if !landed {
                continue;
            }
            let target = Bx::new(rest.l, rest.t, laid.w, laid.h);
            if !Self::unobstructed(&sweeps, card.key, target) {
                continue;
            }
            let (content, laid) = card.incoming.take().expect("checked");
            card.content = content;
            card.laid = laid;
            card.painted = None;
            card.hits.clear();
            admitted = true;
            swapped = true;
        }
        if swapped {
            // Now at its own size: the next tick fits everything to it.
            self.dirty = true;
        }
        admitted
    }

    /// Advance timers. True when anything visible changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        let expired: Vec<u64> = self
            .cards
            .iter()
            .filter(|c| c.state == State::Live && c.expires.is_some_and(|at| now >= at))
            .map(|c| c.key)
            .collect();
        for key in expired {
            self.leave(key, CloseReason::Expired, now, Duration::ZERO);
            changed = true;
            self.dirty = true;
        }
        let answered: Vec<u64> = self
            .cards
            .iter()
            .filter(|c| matches!(c.state, State::Choosing { until, .. } if now >= until))
            .map(|c| c.key)
            .collect();
        for key in answered {
            self.leave(key, CloseReason::Answered, now, Duration::ZERO);
            changed = true;
            self.dirty = true;
        }
        // Dissolved cards come back once their new spot is clear.
        let sweeps: Vec<(u64, Bx, Bx)> = self
            .cards
            .iter()
            .filter_map(|c| Self::presence(c, now))
            .collect();
        let reduce = self.reduce_motion;
        for card in &mut self.cards {
            let Some((bx, at)) = card.jump else {
                continue;
            };
            let (w, h) = card.size();
            let target = Bx::new(bx.l, bx.t, w, h);
            if now < at || !Self::unobstructed(&sweeps, card.key, target) {
                continue;
            }
            card.x.jump(bx.l as f32);
            card.y.jump(bx.t as f32);
            if reduce {
                card.opacity
                    .go(1., timing::DISSOLVE_HALF, Curve::EaseOut, now, now);
            } else {
                card.opacity = Tween::rest(0., now);
                card.opacity
                    .go(1., timing::FADE_IN, Curve::EaseOut, now, now);
                card.scale.launch(timing::POP_FROM, Spring::POP, now);
            }
            card.jump = None;
            changed = true;
        }
        let before = self.cards.len();
        self.cards
            .retain(|c| !matches!(c.state, State::Leaving { done } if now >= done));
        if self.cards.len() != before {
            changed = true;
            self.dirty = true;
        }
        if self.dirty || self.cards.iter().any(|c| c.state == State::Waiting) && changed {
            self.relayout(now);
        }
        changed |= self.admit(now);
        changed
    }

    /// True while any value still moves: the host draws frames only then.
    pub fn animating(&mut self, now: Instant) -> bool {
        let mut any = false;
        for card in &mut self.cards {
            if card.state != State::Waiting {
                any |= card.moving(now);
            } else if card.rest.is_some() {
                // Placed, waiting for a card in flight to clear its spot.
                any = true;
            }
        }
        any
    }

    /// The next instant something changes without input, frames aside.
    pub fn deadline(&self) -> Option<Instant> {
        self.cards
            .iter()
            .filter_map(|c| match c.state {
                State::Live => c.expires,
                State::Choosing { until, .. } => Some(until),
                State::Leaving { done } => Some(done),
                State::Waiting => None,
            })
            .chain(self.cards.iter().filter_map(|c| c.jump.map(|(_, at)| at)))
            .min()
    }

    /// A prompt is on screen, so hover is worth sampling.
    pub fn wants_pointer(&self) -> bool {
        self.cards
            .iter()
            .any(|c| c.prompt() && c.state == State::Live)
    }

    fn armed(card: &Card, now: Instant, reduce: bool) -> bool {
        let fade = if reduce {
            timing::DISSOLVE
        } else {
            timing::FADE_IN
        };
        card.state == State::Live
            && card.jump.is_none()
            && card
                .shown_at
                .is_some_and(|at| now >= at + fade + timing::ARM)
            && (card.x.value(now) - card.x.target()).abs() < 0.5
            && (card.y.value(now) - card.y.target()).abs() < 0.5
    }

    /// The prompt option under a global pixel, if the prompt takes clicks.
    pub fn hit(&self, (x, y): (i32, i32), now: Instant) -> Option<(u64, usize)> {
        self.cards.iter().rev().find_map(|c| {
            if !c.prompt() || !Self::armed(c, now, self.reduce_motion) {
                return None;
            }
            let rest = c.rest?;
            c.hits
                .iter()
                .find(|(b, _)| b.contains(x - rest.l, y - rest.t))
                .map(|(_, i)| (c.key, *i))
        })
    }

    /// The pointer moved (or left with None). True when a hover changed.
    pub fn pointer(&mut self, at: Option<(i32, i32)>, now: Instant) -> bool {
        self.pointer = at;
        let hit = at.and_then(|p| self.hit(p, now));
        let mut changed = false;
        for card in self.cards.iter_mut().filter(|c| c.prompt()) {
            let hover = hit.filter(|(k, _)| *k == card.key).map(|(_, i)| i);
            let hover = if card.state == State::Live {
                hover
            } else {
                None
            };
            if card.look.hover != hover {
                card.look.hover = hover;
                changed = true;
            }
            if hover.is_none() && card.look.pressed.is_some() && self.pressed.is_none() {
                card.look.pressed = None;
                changed = true;
            }
        }
        changed
    }

    /// A physical press. Only an armed option takes it.
    pub fn press(&mut self, at: (i32, i32), now: Instant) -> bool {
        self.pressed = self.hit(at, now);
        let pressed = self.pressed;
        let mut changed = false;
        for card in self.cards.iter_mut().filter(|c| c.prompt()) {
            let p = pressed.filter(|(k, _)| *k == card.key).map(|(_, i)| i);
            if card.look.pressed != p {
                card.look.pressed = p;
                changed = true;
            }
        }
        changed
    }

    /// A physical release: a click when it lands on the pressed option.
    pub fn release(&mut self, at: (i32, i32), now: Instant) -> bool {
        let pressed = self.pressed.take();
        let hit = self.hit(at, now);
        for card in self.cards.iter_mut() {
            card.look.pressed = None;
        }
        match (pressed, hit) {
            (Some(p), Some(h)) if p == h => {
                let id = self
                    .cards
                    .iter()
                    .find(|c| c.key == p.0)
                    .map(|c| c.id.clone());
                if let Some(id) = id {
                    self.choose(&id, p.1, ChosenBy::Click, now);
                }
                true
            }
            _ => pressed.is_some(),
        }
    }

    /// What the platform should show now. Repaints only changed cards.
    pub fn frames(&mut self, now: Instant) -> Vec<CardFrame> {
        let pointer = self.pointer;
        let hit = pointer.and_then(|p| self.hit(p, now));
        let mut frames = Vec::new();
        for card in &mut self.cards {
            if card.state == State::Waiting || card.rest.is_none() {
                continue;
            }
            let Some(laid) = card.laid.as_mut() else {
                continue;
            };
            let look = card.look;
            let pixels = match &card.painted {
                Some((painted, pixels)) if *painted == look => pixels.clone(),
                _ => {
                    let view = laid.paint(&mut self.fonts, &mut self.cache, look);
                    card.hits = view
                        .hits
                        .iter()
                        .map(|(r, i)| (Bx::from_rect(*r), *i))
                        .collect();
                    let pixels = Arc::new(view.pixels);
                    card.painted = Some((look, pixels.clone()));
                    card.revision += 1;
                    pixels
                }
            };
            let (w, h) = (laid.w as f32, laid.h as f32);
            let scale = match card.shrink {
                Some(shrink) if matches!(card.state, State::Leaving { .. }) => shrink.value(now),
                _ => card.scale.value(now),
            }
            .max(0.01);
            let (vw, vh) = (w * scale, h * scale);
            let x = card.x.value(now) + (w - vw) / 2.;
            let y = card.y.value(now) + (h - vh) / 2.;
            frames.push(CardFrame {
                key: card.key,
                id: card.id.clone(),
                screen: self
                    .screens
                    .get(card.screen)
                    .map(|s| s.id.clone())
                    .unwrap_or_default(),
                x,
                y,
                w: vw,
                h: vh,
                opacity: card.opacity.value(now).clamp(0., 1.),
                pixels,
                revision: card.revision,
                radius_px: laid.radius,
                interactive: hit.is_some_and(|(k, _)| k == card.key),
            });
        }
        frames
    }
}

/// Pixels a popping card can reach past its box: the pop overshoots full
/// size by under 1 %, split over both sides, plus one for rounding.
fn pop_pad(w: u32, h: u32) -> i32 {
    1 + (w.max(h) as f32 * 0.005).ceil() as i32
}

fn union(a: Bx, b: Bx) -> Bx {
    Bx {
        l: a.l.min(b.l),
        t: a.t.min(b.t),
        r: a.r.max(b.r),
        b: a.b.max(b.b),
    }
}

/// Whether two boxes moving in straight lines on one shared curve, from
/// `a0` to `a1` and from `b0` to `b1` (each keeping its size), ever overlap.
/// Their offset moves along a segment; they overlap where it enters the box
/// of offsets at which they touch.
fn paths_cross(a0: Bx, a1: Bx, b0: Bx, b1: Bx) -> bool {
    // Values of s in [0, 1] where p + q s lies strictly inside (lo, hi).
    fn window(p: f64, q: f64, lo: f64, hi: f64) -> Option<(f64, f64)> {
        let (from, to) = if q.abs() < 1e-9 {
            if lo < p && p < hi {
                (0., 1.)
            } else {
                return None;
            }
        } else {
            let (a, b) = ((lo - p) / q, (hi - p) / q);
            (a.min(b).max(0.), a.max(b).min(1.))
        };
        (from < to).then_some((from, to))
    }
    let axis = |a0: i32, a1: i32, b0: i32, b1: i32, wa: u32, wb: u32| {
        let d0 = f64::from(b0 - a0);
        let d1 = f64::from(b1 - a1);
        window(d0, d1 - d0, -f64::from(wb), f64::from(wa))
    };
    let (Some(x), Some(y)) = (
        axis(a0.l, a1.l, b0.l, b1.l, a0.w(), b0.w()),
        axis(a0.t, a1.t, b0.t, b1.t, a0.h(), b0.h()),
    ) else {
        return false;
    };
    x.0.max(y.0) < x.1.min(y.1)
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn crossing_paths_are_found_and_parallel_ones_are_not() {
        let b = |x, y| Bx::new(x, y, 100, 40);
        // A stack closing up: both move up the same column, one behind the other.
        assert!(!paths_cross(b(0, 100), b(0, 50), b(0, 150), b(0, 100)));
        // Two cards trading places cross.
        assert!(paths_cross(b(0, 0), b(200, 0), b(200, 0), b(0, 0)));
        // The swap seen in the first renders: across and down past a card moving up.
        assert!(paths_cross(b(200, 0), b(0, 52), b(0, 52), b(0, 0)));
        // A card passing a still one.
        assert!(paths_cross(b(0, 0), b(0, 200), b(0, 100), b(0, 100)));
        assert!(!paths_cross(b(0, 0), b(0, 200), b(150, 100), b(150, 100)));
        // Touching edges do not count.
        assert!(!paths_cross(b(0, 0), b(0, 0), b(100, 0), b(100, 0)));
    }
}

#[cfg(test)]
impl Deck {
    pub fn debug_state(&self) -> String {
        self.cards
            .iter()
            .map(|c| {
                format!(
                    "{}:{:?} tgt({},{}) jump{:?}",
                    c.id,
                    c.state,
                    c.x.target(),
                    c.y.target(),
                    c.jump.map(|(b, _)| (b.l, b.t))
                )
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }

    /// Option rows of a card in global pixels, once it has been painted.
    pub fn option_rows(&self, id: &str) -> Vec<Bx> {
        self.cards
            .iter()
            .filter(|c| c.id == id)
            .filter_map(|c| c.rest.map(|r| (c, r)))
            .flat_map(|(c, r)| {
                c.hits.iter().map(move |(b, _)| Bx {
                    l: b.l + r.l,
                    t: b.t + r.t,
                    r: b.r + r.l,
                    b: b.b + r.t,
                })
            })
            .collect()
    }

    pub fn rest_boxes(&self) -> Vec<(CardId, Bx)> {
        self.cards
            .iter()
            .filter(|c| c.live())
            .filter_map(|c| c.rest.map(|b| (c.id.clone(), b)))
            .collect()
    }

    pub fn leaving(&self) -> usize {
        self.cards.iter().filter(|c| !c.live()).count()
    }

    pub fn waiting(&self) -> usize {
        self.cards
            .iter()
            .filter(|c| c.state == State::Waiting)
            .count()
    }

    pub fn screens(&self) -> &[Screen] {
        &self.screens
    }

    pub fn obstacles(&self) -> &[Bx] {
        &self.obstacles
    }
}
