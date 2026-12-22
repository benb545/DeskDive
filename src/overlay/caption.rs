//! Live captions: the most recent words of what the user is saying.
//!
//! Plain logic, no drawing. Successive transcripts of one utterance become
//! stable, new, revised and dropped words. New words are revealed one after
//! another, the newest of them form a rolling window that fits the Pill, and
//! the paragraph direction decides on which side new words enter. Every value
//! the renderer needs is a function of the updates and the clock, sampled by
//! [`Captions::frame`] at any instant: a late frame never changes the motion,
//! and tests drive it with a fake clock.

use std::f32::consts::{PI, TAU};
use std::time::Duration;
use tokio::time::Instant;

/// Whether the speech so far is meant for DeskDive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptionAddress {
    /// Not (yet) recognised as addressed. The caption stays neutral.
    #[default]
    Unaddressed,
    /// The wake word was recognised. The caption lights up for the rest of
    /// the utterance.
    Addressed,
    /// Only the wake word was said: the next utterance is the command. The
    /// caption keeps the lit look and stays until that utterance starts.
    Armed,
}

impl CaptionAddress {
    fn lit(self) -> bool {
        self != Self::Unaddressed
    }
}

/// One live transcript of the current utterance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptionUpdate {
    /// Everything recognised so far in this utterance, wake word included.
    pub text: String,
    /// How many leading words the recogniser will not revise any more.
    pub stable_words: usize,
    pub address: CaptionAddress,
    /// The recogniser's last transcript of this utterance.
    pub is_final: bool,
}

/// The most words the caption shows. Width wins when they do not fit.
pub(super) const MAX_WORDS: usize = 5;

// Reveal: words of one batch arrive a beat apart, never as a block.
const BEAT: f32 = 0.085;
const MIN_BEAT: f32 = 0.045;
/// A large batch is compressed to reveal within about this long.
const BATCH: f32 = 0.34;
/// The first word waits for the label to clear and the Pill to start widening.
const FIRST_DELAY: f32 = 0.08;
// Motion.
const SLIDE: f32 = 0.32;
pub(super) const POP_FROM: f32 = 0.6;
pub(super) const POP_RESPONSE: f32 = 0.36;
pub(super) const POP_DAMPING: f32 = 0.62;
const POP_FADE: f32 = 0.16;
const POP_SETTLE: f32 = 0.6;
const REVISE: f32 = 0.18;
const DISSOLVE: f32 = 0.2;
const CONFIRM: f32 = 0.3;
/// A word scrolling out past the start edge is gone by then, mostly early.
const SCROLL_FADE: f32 = 0.22;
const DROP_FADE: f32 = 0.18;
const CLEAR_FADE: f32 = 0.2;
const TINT: f32 = 0.3;
pub(super) const RIPPLE: f32 = 0.75;
const WIDTH: f32 = 0.38;
/// Leaving: the words fade first, the label returns once they are mostly
/// gone, and the Pill narrows after them, so nothing overlaps or travels.
const LABEL_DELAY: f32 = 0.14;
const WIDTH_DELAY: f32 = 0.2;
const PRESENCE_IN: f32 = 0.1;
const PRESENCE_OUT: f32 = 0.22;
// Holds.
/// The final caption stays readable this long after the last word.
pub(super) const HOLD: f32 = 1.5;
const IGNORE_DIM: f32 = 0.45;
const IGNORE_HOLD: f32 = 0.6;
/// The owner's wake window: an armed caption leaves after it at the latest.
pub(super) const ARMED_HOLD: f32 = 8.;
const EMPTY_HOLD: f32 = 0.5;
/// A transcript that is never finished leaves on its own.
const STALE: f32 = 6.;
/// The paragraph direction is final once this many words have a direction.
const LOCK_AFTER: usize = 3;

/// Whole microseconds, so scheduled instants add up exactly.
fn secs(s: f32) -> Duration {
    Duration::from_micros((s.max(0.) * 1e6).round() as u64)
}

/// Seconds from `start` to `now`, zero before `start`.
fn since(start: Instant, now: Instant) -> f32 {
    now.checked_duration_since(start)
        .map_or(0., |d| d.as_secs_f32())
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn progress(start: Instant, now: Instant, duration: f32) -> f32 {
    if duration <= 0. {
        return 1.;
    }
    (since(start, now) / duration).clamp(0., 1.)
}

/// A critically damped spring with an analytic solution: sampled at any
/// instant, retargeted mid-flight without losing its velocity.
#[derive(Clone, Copy, Debug)]
struct Spring {
    from: f32,
    velocity: f32,
    to: f32,
    start: Instant,
    omega: f32,
}

impl Spring {
    fn rest(value: f32, now: Instant, response: f32) -> Self {
        Self {
            from: value,
            velocity: 0.,
            to: value,
            start: now,
            omega: TAU / response,
        }
    }

    fn state(&self, now: Instant) -> (f32, f32) {
        let t = since(self.start, now);
        let d = self.from - self.to;
        let b = self.velocity + self.omega * d;
        let e = (-self.omega * t).exp();
        (
            self.to + (d + b * t) * e,
            (self.velocity - self.omega * b * t) * e,
        )
    }

    fn settled(&self, now: Instant, epsilon: f32) -> bool {
        let (x, v) = self.state(now);
        (x - self.to).abs() < epsilon && v.abs() < epsilon * 20.
    }

    fn value(&self, now: Instant, epsilon: f32) -> f32 {
        if self.settled(now, epsilon) {
            self.to
        } else {
            self.state(now).0
        }
    }

    /// Head for `to` from wherever the spring is at `now`, starting at `start`.
    fn retarget_at(&mut self, to: f32, now: Instant, start: Instant) {
        let (from, velocity) = self.state(now);
        *self = Self {
            from,
            velocity,
            to,
            start,
            omega: self.omega,
        };
    }

    fn retarget(&mut self, to: f32, now: Instant) {
        self.retarget_at(to, now, now);
    }
}

/// An eased transition between two values that can change its mind.
#[derive(Clone, Copy, Debug)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    duration: f32,
}

impl Tween {
    fn new(value: f32, now: Instant) -> Self {
        Self {
            from: value,
            to: value,
            start: now,
            duration: 0.,
        }
    }

    fn sample(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * smooth(progress(self.start, now, self.duration))
    }

    fn moving(&self, now: Instant) -> bool {
        self.from != self.to && since(self.start, now) < self.duration
    }

    fn retarget(&mut self, to: f32, now: Instant, duration: f32) {
        if self.to == to {
            return;
        }
        *self = Self {
            from: self.sample(now),
            to,
            start: now,
            duration,
        };
    }
}

/// The scale of a popping word: from small to one, with a little overshoot.
pub(super) fn pop_scale(t: f32) -> f32 {
    if t >= POP_SETTLE {
        return 1.;
    }
    let omega = TAU / POP_RESPONSE;
    let z = POP_DAMPING;
    let wd = omega * (1. - z * z).sqrt();
    let e = (-z * omega * t).exp();
    1. - (1. - POP_FROM) * e * ((wd * t).cos() + z * omega / wd * (wd * t).sin())
}

// ---------------------------------------------------------------------------
// Direction

/// A writing direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Dir {
    Ltr,
    Rtl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Strong(Dir),
    Digit,
    Neutral,
}

/// The bidirectional class of a character, as far as words need it.
fn class(c: char) -> Class {
    let u = c as u32;
    let rtl = matches!(u,
        0x0590..=0x08FF // Hebrew, Arabic, Syriac, Thaana, NKo, Samaritan, Mandaic
        | 0xFB1D..=0xFDFF // Hebrew and Arabic presentation forms
        | 0xFE70..=0xFEFF
        | 0x10800..=0x10FFF
        | 0x1E800..=0x1EFFF)
        || c == '\u{200F}';
    if rtl && !c.is_numeric() {
        Class::Strong(Dir::Rtl)
    } else if c.is_numeric() {
        Class::Digit
    } else if c.is_alphabetic() || c == '\u{200E}' {
        Class::Strong(Dir::Ltr)
    } else {
        Class::Neutral
    }
}

/// The direction of the first strongly directional character, if any.
pub(super) fn strong_dir(text: &str) -> Option<Dir> {
    text.chars().find_map(|c| match class(c) {
        Class::Strong(d) => Some(d),
        _ => None,
    })
}

fn last_strong(text: &str) -> Option<Dir> {
    text.chars().rev().find_map(|c| match class(c) {
        Class::Strong(d) => Some(d),
        _ => None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    L,
    R,
    Number,
    Neutral,
}

/// UAX #9 resolved per word: a word's type, numbers after Latin text count
/// as Latin (W7), and a word without letters takes the direction its
/// neighbours share, else the paragraph's (N1, N2).
fn word_kinds(tokens: &[&str], rtl: bool) -> Vec<Kind> {
    let base = if rtl { Kind::R } else { Kind::L };
    let mut kinds: Vec<Kind> = tokens
        .iter()
        .map(|t| match strong_dir(t) {
            Some(Dir::Ltr) => Kind::L,
            Some(Dir::Rtl) => Kind::R,
            None if t.chars().any(|c| class(c) == Class::Digit) => Kind::Number,
            None => Kind::Neutral,
        })
        .collect();
    let mut previous = base;
    for (kind, token) in kinds.iter_mut().zip(tokens) {
        match *kind {
            Kind::L | Kind::R => {
                previous = match last_strong(token) {
                    Some(Dir::Rtl) => Kind::R,
                    _ => Kind::L,
                }
            }
            Kind::Number if previous == Kind::L => *kind = Kind::L,
            _ => {}
        }
    }
    // Numbers act as right-to-left text on their neighbours.
    let side = |k: Kind| match k {
        Kind::Number => Some(Kind::R),
        Kind::Neutral => None,
        k => Some(k),
    };
    for i in 0..kinds.len() {
        if kinds[i] != Kind::Neutral {
            continue;
        }
        let before = kinds[..i]
            .iter()
            .rev()
            .find_map(|&k| side(k))
            .unwrap_or(base);
        let after = kinds[i + 1..].iter().find_map(|&k| side(k)).unwrap_or(base);
        kinds[i] = if before == after { before } else { base };
    }
    kinds
}

/// The left-to-right visual order of whitespace-separated words in a line
/// whose paragraph direction is `rtl`, by the levels of UAX #9 (rule L2).
pub(super) fn visual_order(tokens: &[&str], rtl: bool) -> Vec<usize> {
    let levels: Vec<u8> = word_kinds(tokens, rtl)
        .into_iter()
        .map(|k| match (k, rtl) {
            (Kind::R, _) => 1,
            (Kind::Number, _) => 2,
            (_, false) => 0,
            (_, true) => 2,
        })
        .collect();
    let mut order: Vec<usize> = (0..tokens.len()).collect();
    let Some(&max) = levels.iter().max() else {
        return order;
    };
    let Some(lowest_odd) = levels.iter().copied().filter(|l| l % 2 == 1).min() else {
        return order;
    };
    for level in (lowest_odd..=max).rev() {
        let mut i = 0;
        while i < order.len() {
            if levels[order[i]] < level {
                i += 1;
                continue;
            }
            let start = i;
            while i < order.len() && levels[order[i]] >= level {
                i += 1;
            }
            order[start..i].reverse();
        }
    }
    order
}

/// A word as the renderer shapes it on its own: with direction marks where
/// its leading or trailing punctuation must resolve as it does in the line.
pub(super) fn shaping_text(tokens: &[&str], index: usize, rtl: bool) -> String {
    let token = tokens[index];
    let (Some(first), Some(last)) = (strong_dir(token), last_strong(token)) else {
        return token.to_owned();
    };
    let base = if rtl { Dir::Rtl } else { Dir::Ltr };
    let mark = |d: Dir| {
        if d == Dir::Rtl {
            '\u{200F}'
        } else {
            '\u{200E}'
        }
    };
    let before = tokens[..index]
        .iter()
        .rev()
        .find_map(|t| last_strong(t))
        .unwrap_or(base);
    let after = tokens[index + 1..]
        .iter()
        .find_map(|t| strong_dir(t))
        .unwrap_or(base);
    let lead = !matches!(token.chars().next().map(class), Some(Class::Strong(_)));
    let trail = !matches!(token.chars().last().map(class), Some(Class::Strong(_)));
    let mut out = String::with_capacity(token.len() + 6);
    // The first character also sets the paragraph direction of the word.
    out.push(mark(if lead {
        if before == first { first } else { base }
    } else {
        first
    }));
    out.push_str(token);
    if trail {
        out.push(mark(if after == last { last } else { base }));
    }
    out
}

// ---------------------------------------------------------------------------
// Transcript differences

/// How a word of the next transcript relates to the previous one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Edit {
    /// The same word.
    Keep,
    /// The word in this place now reads differently.
    Revise(String),
    /// A word that was not there.
    Insert(String),
    /// A word that is gone.
    Remove,
}

/// The edits that turn `old` into `new`, in order. The common start and end
/// stay; between them words are revised in place, then inserted or removed.
pub(super) fn diff(old: &[&str], new: &[&str]) -> Vec<Edit> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let room = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    let (old_mid, new_mid) = (old.len() - prefix - suffix, new.len() - prefix - suffix);
    let mut edits = vec![Edit::Keep; prefix];
    let both = old_mid.min(new_mid);
    edits.extend(
        new[prefix..prefix + both]
            .iter()
            .map(|w| Edit::Revise((*w).to_owned())),
    );
    edits.extend(
        new[prefix + both..prefix + new_mid]
            .iter()
            .map(|w| Edit::Insert((*w).to_owned())),
    );
    edits.extend(std::iter::repeat_n(Edit::Remove, old_mid - both));
    edits.extend(std::iter::repeat_n(Edit::Keep, suffix));
    edits
}

// ---------------------------------------------------------------------------
// The model

/// Pixel metrics of the caption row, from the layout and the fonts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Metrics {
    /// Width of the text area at the full caption width.
    pub area: f32,
    /// Space between two words.
    pub gap: f32,
    /// Changes whenever word widths must be measured again.
    pub scale: f32,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            area: 324.,
            gap: 3.5,
            scale: 1.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reveal {
    Pending(Instant),
    Shown(Instant),
    /// Arrived in a batch too large to show; never drawn.
    Skipped,
}

#[derive(Clone, Copy, Debug)]
struct Toggle {
    on: bool,
    since: Option<Instant>,
}

impl Toggle {
    fn set(&mut self, on: bool, now: Instant) {
        if self.on != on {
            self.on = on;
            self.since = Some(now);
        }
    }

    fn sample(&self, now: Instant, duration: f32) -> f32 {
        let p = self
            .since
            .map_or(1., |at| smooth(progress(at, now, duration)));
        if self.on { p } else { 1. - p }
    }

    fn moving(&self, now: Instant, duration: f32) -> bool {
        self.since.is_some_and(|at| since(at, now) < duration)
    }
}

#[derive(Clone, Debug)]
struct Word {
    id: u64,
    text: String,
    /// The text as last shaped, with direction marks.
    display: String,
    width: Option<f32>,
    reveal: Reveal,
    stable: Toggle,
    /// The previous display text, cross-fading out.
    revision: Option<(String, Instant)>,
    /// Left edge in the row. Some while the word is drawn.
    x: Option<Spring>,
    /// Entering: since when, and whether with a pop (new) or a fade (back).
    enter: Option<(Instant, bool)>,
    popped: bool,
    /// Scrolling out past the start edge since then.
    exit: Option<Instant>,
    /// Dissolving from an old position instead of sliding.
    jump: Option<(f32, Instant)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Exit {
    /// The recogniser took the word back.
    Dropped,
    /// The caption or utterance is over.
    Cleared,
}

#[derive(Clone, Debug)]
struct Gone {
    word: Word,
    since: Instant,
    kind: Exit,
}

/// What to draw for one word.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct WordFrame {
    pub id: u64,
    /// The text to shape, with direction marks.
    pub text: String,
    /// Left edge in the row, in pixels from the left of the text area at
    /// the full caption width.
    pub x: f32,
    pub width: f32,
    pub scale: f32,
    /// Visibility, 0 to 1.
    pub alpha: f32,
    /// 0 while the recogniser may still change the word, 1 once confirmed.
    pub ink: f32,
    /// The text this word had, fading out, and its visibility.
    pub previous: Option<(String, f32)>,
    /// A copy at an old position dissolving out: its left edge and visibility.
    pub ghost: Option<(f32, f32)>,
}

/// Everything the renderer needs at one instant.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct CaptionFrame {
    /// How far the caption has replaced the status label, 0 to 1.
    pub presence: f32,
    /// How far the Pill has widened for the caption, 0 to 1.
    pub width: f32,
    /// Width of the text area at the full caption width.
    pub area: f32,
    pub rtl: bool,
    /// 0 neutral, 1 addressed (lit icon and text).
    pub tint: f32,
    /// Progress of the one-shot wake ripple, 0 to 1.
    pub ripple: Option<f32>,
    /// Extra dimming of an utterance that ended unaddressed, 1 = none.
    pub dim: f32,
    pub reduce_motion: bool,
    pub words: Vec<WordFrame>,
}

/// Live captions of the current utterance and the motion between them.
pub(super) struct Captions {
    words: Vec<Word>,
    gone: Vec<Gone>,
    /// Leading words kept from an armed utterance.
    prefix: usize,
    address: CaptionAddress,
    tint: Tween,
    ripple: Option<Instant>,
    is_final: bool,
    ignored: Option<Instant>,
    leave_at: Option<Instant>,
    leaving: bool,
    presence: Tween,
    width: Spring,
    rtl: bool,
    direction_locked: bool,
    /// The paragraph direction changed: the next layout dissolves.
    flip: bool,
    /// The metrics changed: the next layout jumps.
    snap: bool,
    /// Something changed that needs a new layout.
    dirty: bool,
    next_id: u64,
    last_reveal: Option<Instant>,
    metrics: Metrics,
    pub(super) reduce_motion: bool,
}

impl Default for Captions {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            words: Vec::new(),
            gone: Vec::new(),
            prefix: 0,
            address: CaptionAddress::Unaddressed,
            tint: Tween::new(0., now),
            ripple: None,
            is_final: false,
            ignored: None,
            leave_at: None,
            leaving: false,
            presence: Tween::new(0., now),
            width: Spring::rest(0., now, WIDTH),
            rtl: false,
            direction_locked: false,
            flip: false,
            snap: false,
            dirty: false,
            next_id: 1,
            last_reveal: None,
            metrics: Metrics::default(),
            reduce_motion: false,
        }
    }
}

/// Measures the advance of a word, in pixels.
pub(super) type Measure<'a> = dyn FnMut(&str) -> f32 + 'a;

impl Captions {
    /// True while there is anything to draw.
    pub(super) fn active(&self) -> bool {
        !self.words.is_empty()
            || !self.gone.is_empty()
            || self.presence.to > 0.
            || self.presence.from > 0.
            || self.width.to > 0.
            || self.width.from > 0.
    }

    pub(super) fn set_metrics(&mut self, metrics: Metrics) {
        if metrics == self.metrics {
            return;
        }
        if metrics.scale != self.metrics.scale {
            for w in self
                .words
                .iter_mut()
                .chain(self.gone.iter_mut().map(|g| &mut g.word))
            {
                w.width = None;
            }
            self.snap = true;
        }
        self.metrics = metrics;
        self.dirty = true;
    }

    /// Forget everything at once, without motion.
    pub(super) fn reset(&mut self) {
        let (next_id, metrics, reduce_motion) = (self.next_id, self.metrics, self.reduce_motion);
        *self = Self {
            next_id,
            metrics,
            reduce_motion,
            ..Self::default()
        };
    }

    /// The caption is no longer relevant: leave gracefully now.
    pub(super) fn clear(&mut self, now: Instant, measure: &mut Measure<'_>) {
        self.advance(now, measure);
        if self.active() && !self.leaving {
            self.start_leaving(now);
        }
    }

    /// The utterance ended without a final transcript, as the speech
    /// retraction of older callers reports it.
    pub(super) fn end(&mut self, now: Instant, measure: &mut Measure<'_>) {
        self.advance(now, measure);
        if self.is_final || self.leaving || self.words.is_empty() {
            return;
        }
        let text = self.words[self.prefix..]
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        self.update(
            now,
            CaptionUpdate {
                stable_words: usize::MAX,
                address: self.address,
                is_final: true,
                text,
            },
            measure,
        );
    }

    pub(super) fn update(
        &mut self,
        now: Instant,
        update: CaptionUpdate,
        measure: &mut Measure<'_>,
    ) {
        self.advance(now, measure);
        let tokens: Vec<&str> = update.text.split_whitespace().collect();
        let continuing = !self.is_final && !self.leaving && !self.words.is_empty();
        if !continuing {
            // Nothing heard yet: a held caption stays until words arrive.
            if tokens.is_empty() {
                return;
            }
            // "Claude" alone, then the command: one row.
            let armed = self.is_final
                && !self.leaving
                && self.address == CaptionAddress::Armed
                && update.address.lit()
                && !self.words.is_empty();
            if armed {
                self.prefix = self.words.len();
                self.is_final = false;
                self.leave_at = None;
            } else {
                self.begin_utterance(now);
            }
        }
        // New words wait for a revision or the last utterance to fade first.
        let mut after = self
            .gone
            .iter()
            .any(|g| g.kind == Exit::Cleared && g.since == now)
            .then(|| now + secs(CLEAR_FADE * 0.8));
        let old: Vec<String> = self.words[self.prefix..]
            .iter()
            .map(|w| w.text.clone())
            .collect();
        let old: Vec<&str> = old.iter().map(String::as_str).collect();
        let mut previous = self.words.split_off(self.prefix).into_iter();
        for edit in diff(&old, &tokens) {
            match edit {
                Edit::Keep => self.words.extend(previous.next()),
                Edit::Revise(text) => {
                    let mut word = previous.next().unwrap();
                    if matches!(word.reveal, Reveal::Shown(_)) && word.x.is_some() {
                        word.revision = Some((word.display.clone(), now));
                        after = after.max(Some(now + secs(REVISE * 0.6)));
                    }
                    word.text = text;
                    word.width = None;
                    self.words.push(word);
                }
                Edit::Insert(text) => {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.words.push(Word {
                        id,
                        display: text.clone(),
                        text,
                        width: None,
                        reveal: Reveal::Pending(now),
                        stable: Toggle {
                            on: false,
                            since: None,
                        },
                        revision: None,
                        x: None,
                        enter: None,
                        popped: false,
                        exit: None,
                        jump: None,
                    });
                }
                Edit::Remove => {
                    let word = previous.next().unwrap();
                    if word.x.is_some() {
                        self.gone.push(Gone {
                            word,
                            since: now,
                            kind: Exit::Dropped,
                        });
                    }
                }
            }
        }
        for (i, word) in self.words.iter_mut().enumerate() {
            let stable =
                i < self.prefix || update.is_final || i - self.prefix < update.stable_words;
            if word.x.is_none() && !word.popped {
                // A word not drawn yet appears as it is, without a transition.
                word.stable = Toggle {
                    on: stable,
                    since: None,
                };
            } else {
                word.stable.set(stable, now);
            }
        }
        let was = self.address;
        self.address = update.address;
        if update.address.lit() && !was.lit() {
            self.ripple = Some(now);
            self.tint.retarget(1., now, TINT);
        } else if !update.address.lit() && was.lit() {
            self.tint.retarget(0., now, TINT);
        }
        self.decide_direction();
        self.schedule(now, after);
        self.relayout(now, measure);
        let revealed = self
            .words
            .iter()
            .filter_map(|w| match w.reveal {
                Reveal::Pending(at) => Some(at),
                _ => None,
            })
            .max()
            .map_or(now, |at| at.max(now));
        if self.words.is_empty() {
            if update.is_final {
                self.is_final = true;
                self.start_leaving(now);
            } else {
                self.leave_at = Some(now + secs(EMPTY_HOLD));
            }
            return;
        }
        self.presence.retarget(1., now, PRESENCE_IN);
        if self.reduce_motion {
            self.width = Spring::rest(1., now, WIDTH);
        } else if self.width.to != 1. {
            self.width.omega = TAU / WIDTH;
            self.width.retarget(1., now);
        }
        self.is_final = update.is_final;
        self.leave_at = Some(if !update.is_final {
            revealed + secs(STALE)
        } else {
            match update.address {
                CaptionAddress::Unaddressed => {
                    self.ignored = Some(now);
                    revealed + secs(IGNORE_HOLD)
                }
                CaptionAddress::Addressed => revealed + secs(HOLD),
                CaptionAddress::Armed => revealed + secs(ARMED_HOLD),
            }
        });
    }

    fn begin_utterance(&mut self, now: Instant) {
        for word in self.words.drain(..) {
            if word.x.is_some() {
                self.gone.push(Gone {
                    word,
                    since: now,
                    kind: Exit::Cleared,
                });
            }
        }
        self.prefix = 0;
        self.is_final = false;
        self.ignored = None;
        self.leave_at = None;
        self.leaving = false;
        self.direction_locked = false;
        self.last_reveal = None;
        if self.address.lit() {
            self.tint.retarget(0., now, TINT);
        }
        self.address = CaptionAddress::Unaddressed;
        self.ripple = None;
    }

    /// Majority of the words with a direction; a tie keeps the current one,
    /// and after a few words the direction no longer changes.
    fn decide_direction(&mut self) {
        if self.direction_locked {
            return;
        }
        let (mut ltr, mut rtl) = (0, 0);
        for w in &self.words {
            match strong_dir(&w.text) {
                Some(Dir::Ltr) => ltr += 1,
                Some(Dir::Rtl) => rtl += 1,
                None => {}
            }
        }
        let next = if rtl != ltr { rtl > ltr } else { self.rtl };
        if next != self.rtl {
            self.rtl = next;
            self.flip = self.words.iter().any(|w| w.x.is_some());
        }
        self.direction_locked = ltr + rtl >= LOCK_AFTER;
    }

    /// Spread pending words a beat apart after the last revealed one.
    fn schedule(&mut self, now: Instant, after: Option<Instant>) {
        let pending: Vec<usize> = (0..self.words.len())
            .filter(|&i| matches!(self.words[i].reveal, Reveal::Pending(_)))
            .collect();
        if pending.is_empty() {
            return;
        }
        let skip = pending.len().saturating_sub(MAX_WORDS);
        for &i in &pending[..skip] {
            self.words[i].reveal = Reveal::Skipped;
        }
        let pending = &pending[skip..];
        let beat = (BATCH / pending.len() as f32).clamp(MIN_BEAT, BEAT);
        let first = match self.last_reveal {
            Some(last) => (last + secs(beat)).max(now),
            None if self.words.iter().any(|w| w.x.is_some()) => now,
            None => now + secs(FIRST_DELAY),
        }
        .max(after.unwrap_or(now));
        for (k, &i) in pending.iter().enumerate() {
            self.words[i].reveal = Reveal::Pending(first + secs(beat * k as f32));
        }
    }

    /// Apply every scheduled event up to `now`, each at its own instant.
    fn advance(&mut self, now: Instant, measure: &mut Measure<'_>) {
        loop {
            let reveal = self
                .words
                .iter()
                .filter_map(|w| match w.reveal {
                    Reveal::Pending(at) if at <= now => Some(at),
                    _ => None,
                })
                .min();
            let leave = self.leave_at.filter(|&at| at <= now);
            match (reveal, leave) {
                (Some(at), leave) if leave.is_none_or(|l| at <= l) => {
                    for w in &mut self.words {
                        if w.reveal == Reveal::Pending(at) {
                            w.reveal = Reveal::Shown(at);
                        }
                    }
                    self.last_reveal = Some(at);
                    self.relayout(at, measure);
                }
                (_, Some(at)) => self.start_leaving(at),
                _ => break,
            }
        }
        if self.dirty || self.snap {
            self.relayout(now, measure);
        }
        self.cleanup(now);
    }

    fn start_leaving(&mut self, at: Instant) {
        self.leave_at = None;
        self.leaving = true;
        for word in self.words.drain(..) {
            if word.x.is_some() {
                self.gone.push(Gone {
                    word,
                    since: at,
                    kind: Exit::Cleared,
                });
            }
        }
        self.prefix = 0;
        self.presence
            .retarget(0., at + secs(LABEL_DELAY), PRESENCE_OUT);
        self.width.retarget_at(0., at, at + secs(WIDTH_DELAY));
        if self.reduce_motion {
            // No narrowing motion: one step once the words are gone.
            self.width.omega = TAU / 0.001;
        }
    }

    fn cleanup(&mut self, now: Instant) {
        for w in &mut self.words {
            if w.exit.is_some_and(|at| since(at, now) >= SCROLL_FADE) {
                w.x = None;
                w.exit = None;
                w.jump = None;
            }
        }
        self.gone.retain(|g| {
            let fade = match g.kind {
                Exit::Dropped => DROP_FADE,
                Exit::Cleared => CLEAR_FADE,
            };
            since(g.since, now) < fade
        });
        let done = self.leaving
            && self.gone.is_empty()
            && !self.presence.moving(now)
            && self.width.settled(now, 0.002);
        if done {
            self.reset();
        }
    }

    /// Place the newest words that fit and start each one moving there.
    fn relayout(&mut self, t: Instant, measure: &mut Measure<'_>) {
        self.dirty = false;
        let Metrics { area, gap, .. } = self.metrics;
        let area = area.max(1.);
        for w in &mut self.words {
            if w.width.is_none() {
                w.width = Some(measure(&w.text));
            }
        }
        let width = |w: &Word| w.width.unwrap_or(0.);
        let shown: Vec<usize> = (0..self.words.len())
            .filter(|&i| matches!(self.words[i].reveal, Reveal::Shown(at) if at <= t))
            .collect();
        let (mut take, mut total) = (0, 0.);
        for &i in shown.iter().rev() {
            let add = width(&self.words[i]) + if take == 0 { 0. } else { gap };
            if take > 0 && (take == MAX_WORDS || total + add > area) {
                break;
            }
            total += add;
            take += 1;
        }
        let window = shown[shown.len() - take..].to_vec();
        let tokens: Vec<&str> = window
            .iter()
            .map(|&i| self.words[i].text.as_str())
            .collect();
        let order = visual_order(&tokens, self.rtl);
        let start = if (total <= area) != self.rtl {
            0.
        } else {
            area - total
        };
        let mut targets = vec![0f32; window.len()];
        let mut position = vec![0usize; window.len()];
        let mut x = start;
        for (p, &k) in order.iter().enumerate() {
            targets[k] = x.round();
            position[k] = p;
            x += width(&self.words[window[k]]) + gap;
        }
        let current: Vec<Option<(f32, f32)>> = window
            .iter()
            .map(|&i| self.words[i].x.map(|s| s.state(t)))
            .collect();
        let snap = std::mem::take(&mut self.snap);
        let dissolve = std::mem::take(&mut self.flip) || self.reduce_motion;
        // Words already drawn head for their places first...
        for (k, &i) in window.iter().enumerate() {
            let target = targets[k];
            let word = &mut self.words[i];
            let (Some((x, _)), Some(spring)) = (current[k], word.x.as_mut()) else {
                continue;
            };
            word.exit = None;
            if snap {
                *spring = Spring::rest(target, t, SLIDE);
                word.jump = None;
            } else if dissolve {
                if (x - target).abs() > 0.5 {
                    word.jump = Some((x, t));
                }
                *spring = Spring::rest(target, t, SLIDE);
            } else {
                spring.retarget(target, t);
            }
        }
        // ...then new words enter, each once its place is free.
        for (k, &i) in window.iter().enumerate() {
            if current[k].is_some() && self.words[i].x.is_some() {
                continue;
            }
            let target = targets[k];
            // A new word rides with its neighbour on the start side.
            let neighbour = if self.rtl {
                order.get(position[k] + 1)
            } else {
                position[k].checked_sub(1).map(|p| &order[p])
            };
            let ride = neighbour
                .and_then(|&n| current[n].map(|(x, v)| (x - targets[n], v)))
                .filter(|_| !snap && !dissolve)
                .unwrap_or((0., 0.));
            let pop = !self.words[i].popped;
            let wait = if snap || dissolve {
                0.
            } else {
                let others: Vec<(Spring, f32)> = window
                    .iter()
                    .filter(|&&o| o != i)
                    .filter_map(|&o| Some((self.words[o].x?, width(&self.words[o]))))
                    .collect();
                entry_wait(target, width(&self.words[i]), pop, &others, t)
            };
            let word = &mut self.words[i];
            word.x = Some(Spring {
                from: target + ride.0,
                velocity: ride.1,
                to: target,
                start: t,
                omega: TAU / SLIDE,
            });
            word.enter = Some((t + secs(wait), pop));
            word.popped = true;
            word.exit = None;
            word.jump = None;
        }
        // Words that left the window keep moving with the row, past the
        // start edge, newest nearest.
        let (mut low, mut high) = (start, start + total);
        if window.is_empty() {
            low = if self.rtl { area } else { 0. };
            high = low;
        }
        for i in (0..self.words.len()).rev() {
            if window.contains(&i) || self.words[i].x.is_none() {
                continue;
            }
            let w = width(&self.words[i]);
            let target = if self.rtl {
                let x = high + gap;
                high = x + w;
                x
            } else {
                low -= gap + w;
                low
            };
            let word = &mut self.words[i];
            word.exit.get_or_insert(t);
            if let Some(spring) = &mut word.x {
                if snap {
                    *spring = Spring::rest(target, t, SLIDE);
                } else if !self.reduce_motion {
                    spring.retarget(target.round(), t);
                }
            }
        }
        // Shape each word with the marks its neighbours call for.
        let all: Vec<&str> = self.words.iter().map(|w| w.text.as_str()).collect();
        let displays: Vec<String> = (0..all.len())
            .map(|i| shaping_text(&all, i, self.rtl))
            .collect();
        for (w, d) in self.words.iter_mut().zip(displays) {
            w.display = d;
        }
    }

    /// The scheduled instant of the next change that is not a frame: a word
    /// to reveal or the caption to leave.
    pub(super) fn next_event(&self) -> Option<Instant> {
        self.words
            .iter()
            .filter_map(|w| match w.reveal {
                Reveal::Pending(at) => Some(at),
                _ => None,
            })
            .chain(self.leave_at)
            .min()
    }

    /// True while anything on screen is still moving or fading.
    pub(super) fn animating(&self, now: Instant) -> bool {
        let word = |w: &Word| {
            w.x.is_some_and(|s| !s.settled(now, 0.05))
                || w.enter.is_some_and(|(at, pop)| {
                    since(at, now)
                        < if pop && !self.reduce_motion {
                            POP_SETTLE
                        } else {
                            DISSOLVE
                        }
                })
                || w.exit.is_some()
                || w.revision
                    .as_ref()
                    .is_some_and(|(_, at)| since(*at, now) < REVISE)
                || w.jump.is_some_and(|(_, at)| since(at, now) < DISSOLVE)
                || w.stable.moving(now, CONFIRM)
        };
        self.words.iter().any(word)
            || !self.gone.is_empty()
            || self.presence.moving(now)
            || !self.width.settled(now, 0.002)
            || self.tint.moving(now)
            || self.ripple.is_some_and(|at| since(at, now) < RIPPLE)
            || self.ignored.is_some_and(|at| since(at, now) < IGNORE_DIM)
    }

    /// The caption at `now`, or None when there is nothing to draw.
    pub(super) fn frame(
        &mut self,
        now: Instant,
        measure: &mut Measure<'_>,
    ) -> Option<CaptionFrame> {
        self.advance(now, measure);
        if !self.active() {
            return None;
        }
        let reduce = self.reduce_motion;
        let mut words = Vec::new();
        for w in &self.words {
            let Some(spring) = w.x else {
                continue;
            };
            let mut alpha = 1.;
            let mut scale = 1.;
            if let Some((at, pop)) = w.enter {
                let t = since(at, now);
                if pop && !reduce {
                    alpha = smooth(t / POP_FADE);
                    scale = pop_scale(t);
                } else {
                    alpha = smooth(t / DISSOLVE);
                }
            }
            if let Some(at) = w.exit {
                alpha *= (1. - progress(at, now, SCROLL_FADE)).powi(2);
            }
            let ghost = w
                .jump
                .filter(|(_, at)| since(*at, now) < DISSOLVE)
                .map(|(x, at)| {
                    let p = smooth(progress(at, now, DISSOLVE));
                    (x, alpha * (1. - p))
                });
            if let Some((_, at)) = w.jump {
                alpha *= smooth(progress(at, now, DISSOLVE));
            }
            let previous = w
                .revision
                .as_ref()
                .filter(|(_, at)| since(*at, now) < REVISE)
                .map(|(text, at)| {
                    // The old text leaves a little later than the new one
                    // arrives, so what they share never dims.
                    let p = smooth(progress(*at, now, REVISE));
                    (text.clone(), alpha * (1. - p * p))
                });
            if let Some((_, at)) = &w.revision {
                alpha *= smooth(progress(*at, now, REVISE));
            }
            words.push(WordFrame {
                id: w.id,
                text: w.display.clone(),
                x: spring.value(now, 0.05),
                width: w.width.unwrap_or(0.),
                scale,
                alpha,
                ink: w.stable.sample(now, CONFIRM),
                previous,
                ghost,
            });
        }
        for g in &self.gone {
            let (fade, shrink) = match g.kind {
                Exit::Dropped => (DROP_FADE, 0.1),
                Exit::Cleared => (CLEAR_FADE, 0.03),
            };
            let p = smooth(progress(g.since, now, fade));
            let x = g.word.x.map_or(0., |s| s.value(now, 0.05));
            words.push(WordFrame {
                id: g.word.id,
                text: g.word.display.clone(),
                x,
                width: g.word.width.unwrap_or(0.),
                scale: if reduce { 1. } else { 1. - shrink * p },
                alpha: 1. - p,
                ink: g.word.stable.sample(now, CONFIRM),
                previous: None,
                ghost: None,
            });
        }
        let dim = self
            .ignored
            .map_or(1., |at| 1. - 0.45 * smooth(progress(at, now, IGNORE_DIM)));
        Some(CaptionFrame {
            presence: self.presence.sample(now),
            width: self.width.value(now, 0.002).clamp(0., 1.),
            area: self.metrics.area,
            rtl: self.rtl,
            tint: self.tint.sample(now),
            ripple: self
                .ripple
                .map(|at| since(at, now) / RIPPLE)
                .filter(|p| *p < 1.),
            dim,
            reduce_motion: reduce,
            words,
        })
    }

    /// The visible text in logical order, for tests and diagnostics.
    #[cfg(test)]
    pub(super) fn visible_text(&self) -> Vec<&str> {
        self.words
            .iter()
            .filter(|w| w.x.is_some() && w.exit.is_none())
            .map(|w| w.text.as_str())
            .collect()
    }
}

/// How long a word entering at `x` must wait until the words around it,
/// still sliding, leave room for it as it pops to full size.
fn entry_wait(x: f32, width: f32, pop: bool, others: &[(Spring, f32)], now: Instant) -> f32 {
    let centre = x + width / 2.;
    let fits = |wait: f32| {
        (0..20).all(|step| {
            let age = step as f32 * 0.02;
            let half = width / 2. * if pop { pop_scale(age) } else { 1. };
            let at = now + secs(wait + age);
            others.iter().all(|(spring, w)| {
                let left = spring.state(at).0;
                left + w <= centre - half + 0.5 || centre + half <= left + 0.5
            })
        })
    };
    (0..30)
        .map(|n| n as f32 * 0.01)
        .find(|&wait| fits(wait))
        .unwrap_or(0.3)
}

/// The icon pulse of the wake ripple: up and back over its first third.
pub(super) fn ripple_pulse(progress: f32) -> f32 {
    let t = (progress * RIPPLE / 0.32).clamp(0., 1.);
    (t * PI).sin() * (1. - t).powf(0.6)
}

#[cfg(test)]
mod tests;
