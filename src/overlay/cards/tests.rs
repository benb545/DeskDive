//! The card thread's behaviour, stepped with an explicit clock like the
//! HUD's own tests: frames only while something moves, click-through except
//! on armed options, selection events, reduce motion, lifecycle, and no
//! overlap at any drawn frame.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures::StreamExt;
use tokio::sync::broadcast;

use super::{
    Anchor, Attach, CardEvent, CardSpec, Cards, ChosenBy, CloseReason, Indicator, Placement,
    deck::{CardFrame, MAX_CARDS},
    layout::{Bx, Screen},
    motion::timing,
    runtime::{CardHost, CardInput, CardOverlay, CardSurfaces, HudGeometry, Mirror, Msg},
};
use crate::desktop::Rect;

#[derive(Default)]
struct Probe {
    presents: Vec<Vec<CardFrame>>,
    hidden: bool,
    pointer: Option<(i32, i32)>,
    reduce: bool,
    material: bool,
}

#[derive(Clone, Default)]
struct TestSurfaces(Arc<Mutex<Probe>>);

impl CardSurfaces for TestSurfaces {
    fn present(&mut self, frames: &[CardFrame]) -> Result<(), super::CardError> {
        self.0.lock().unwrap().presents.push(frames.to_vec());
        Ok(())
    }
    fn set_hidden(&mut self, hidden: bool) -> Result<(), super::CardError> {
        self.0.lock().unwrap().hidden = hidden;
        Ok(())
    }
    fn pointer(&mut self) -> Option<(i32, i32)> {
        self.0.lock().unwrap().pointer
    }
    fn reduce_motion(&mut self) -> bool {
        self.0.lock().unwrap().reduce
    }
    fn material(&self) -> bool {
        self.0.lock().unwrap().material
    }
}

const MS: u64 = 1;

pub(super) fn screen(w_pt: u32, h_pt: u32, scale: f32) -> Screen {
    let s = |v: u32| (v as f32 * scale) as u32;
    Screen {
        id: "1".into(),
        bounds: Rect {
            x: 0,
            y: 0,
            width: s(w_pt),
            height: s(h_pt),
        },
        usable: Rect {
            x: 0,
            y: s(24) as i32,
            width: s(w_pt),
            height: s(h_pt) - s(24) - s(70),
        },
        scale,
    }
}

pub(super) fn geometry(screen: Screen, indicator: Option<Indicator>) -> HudGeometry {
    HudGeometry {
        dock: Some(screen.id.clone()),
        screens: vec![screen],
        indicator,
        obstacles: Vec::new(),
    }
}

fn orb(x: i32, y: i32, size: u32, panel: Option<Rect>) -> Indicator {
    Indicator {
        body: Rect {
            x,
            y,
            width: size,
            height: size,
        },
        occupied: panel.into_iter().collect(),
        attach: Attach::Below,
    }
}

fn indicator_boxes(i: &Indicator) -> Vec<Bx> {
    std::iter::once(i.body)
        .chain(i.occupied.iter().copied())
        .map(Bx::from_rect)
        .collect()
}

pub(super) struct Rig {
    host: CardHost<TestSurfaces>,
    probe: Arc<Mutex<Probe>>,
    events: broadcast::Receiver<CardEvent>,
    t0: Instant,
    pub(super) now: u64,
}

impl Rig {
    fn new() -> Self {
        Self::with(geometry(screen(1440, 900, 2.), None), false)
    }

    pub(super) fn with(geometry: HudGeometry, reduce: bool) -> Self {
        Self::build(geometry, reduce, false)
    }

    /// Cards painted for a native material behind them, as on macOS.
    pub(super) fn glass(geometry: HudGeometry) -> Self {
        Self::build(geometry, false, true)
    }

    fn build(geometry: HudGeometry, reduce: bool, material: bool) -> Self {
        let surfaces = TestSurfaces::default();
        surfaces.0.lock().unwrap().reduce = reduce;
        surfaces.0.lock().unwrap().material = material;
        let probe = surfaces.0.clone();
        let (tx, events) = broadcast::channel(256);
        let t0 = Instant::now();
        let host = CardHost::new(
            surfaces,
            tx,
            Arc::new(Mutex::new(Mirror::default())),
            Some(geometry),
            t0,
        );
        Self {
            host,
            probe,
            events,
            t0,
            now: 0,
        }
    }

    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    pub(super) fn send(&mut self, msg: Msg) {
        let now = self.at(self.now);
        self.host.handle(msg, now);
        self.host.step(now).unwrap();
    }

    pub(super) fn show(&mut self, spec: CardSpec) {
        self.send(Msg::Show(spec));
    }

    /// Step frame by frame up to `ms`, as the thread would.
    pub(super) fn run_to(&mut self, ms: u64) {
        while self.now < ms {
            self.now = (self.now + 16 * MS).min(ms);
            let now = self.at(self.now);
            self.host.step(now).unwrap();
        }
    }

    fn presents(&self) -> usize {
        self.probe.lock().unwrap().presents.len()
    }

    pub(super) fn last(&self) -> Vec<CardFrame> {
        self.probe
            .lock()
            .unwrap()
            .presents
            .last()
            .cloned()
            .unwrap_or_default()
    }

    fn frame(&self, id: &str) -> Option<CardFrame> {
        self.last().into_iter().find(|f| f.id == id)
    }

    fn events(&mut self) -> Vec<CardEvent> {
        let mut out = Vec::new();
        while let Ok(e) = self.events.try_recv() {
            out.push(e);
        }
        out
    }

    pub(super) fn option_rows(&self, id: &str) -> Vec<Bx> {
        self.host.deck.option_rows(id)
    }

    pub(super) fn pointer(&mut self, at: Option<(i32, i32)>) {
        self.probe.lock().unwrap().pointer = at;
    }

    fn wait(&mut self) -> Option<Duration> {
        let now = self.at(self.now);
        self.host.wait_duration(now)
    }
}

fn drawn(f: &CardFrame) -> Bx {
    Bx {
        l: f.x.floor() as i32,
        t: f.y.floor() as i32,
        r: (f.x + f.w).ceil() as i32,
        b: (f.y + f.h).ceil() as i32,
    }
}

pub(super) fn center(b: Bx) -> (i32, i32) {
    ((b.l + b.r) / 2, (b.t + b.b) / 2)
}

fn no_overlap(frames: &[CardFrame]) -> Result<(), String> {
    for (i, a) in frames.iter().enumerate() {
        for b in &frames[i + 1..] {
            // A fading card has no presence worth guarding below 2 %.
            if a.opacity > 0.02 && b.opacity > 0.02 && drawn(a).overlaps(drawn(b)) {
                return Err(format!(
                    "{} {:?} overlaps {} {:?}",
                    a.id,
                    drawn(a),
                    b.id,
                    drawn(b)
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn frames_are_drawn_only_while_a_card_moves() {
    let mut rig = Rig::new();
    assert_eq!(rig.wait(), None, "nothing on screen: sleep until told");
    rig.show(CardSpec::message("Saved to Downloads."));
    assert_eq!(rig.presents(), 1);
    assert!(rig.wait().is_some_and(|d| d <= timing::FRAME));
    rig.run_to(1500);
    let animated = rig.presents();
    assert!(animated > 10, "{animated} frames for a pop-in");
    // Settled well before the end: the last frames changed nothing.
    let settled = rig.presents();
    rig.run_to(2500);
    assert_eq!(rig.presents(), settled, "no frames once settled");
    assert_eq!(rig.wait(), None, "an idle message needs no wakeups");
}

#[test]
fn a_card_pops_in_from_smaller_and_transparent_then_settles_inside_the_usable_area() {
    let mut rig = Rig::new();
    rig.show(CardSpec::message("Opened the report in Preview."));
    let first = rig.frame("c1").unwrap();
    rig.run_to(1000);
    let rest = rig.frame("c1").unwrap();
    assert!(first.opacity < 0.2, "{}", first.opacity);
    assert!(first.w < rest.w * 0.95, "{} vs {}", first.w, rest.w);
    assert_eq!(rest.opacity, 1.);
    assert_eq!(rest.w, rest.pixels.width() as f32);
    let usable = Bx::from_rect(rig.host.deck.screens()[0].usable);
    assert!(drawn(&rest).inside(usable));
    // The default spot: the top left, a margin in from the edges.
    assert_eq!((rest.x as i32, rest.y as i32), (24, usable.t + 24));
}

#[test]
fn the_stack_closes_up_only_after_the_leaving_card_is_gone() {
    let mut rig = Rig::new();
    for text in ["First", "Second", "Third"] {
        rig.show(CardSpec::message(text));
    }
    rig.run_to(1000);
    let (a, b, c) = (
        rig.frame("c1").unwrap(),
        rig.frame("c2").unwrap(),
        rig.frame("c3").unwrap(),
    );
    rig.send(Msg::Remove("c2".into()));
    let mut ys = Vec::new();
    for _ in 0..60 {
        let step = rig.now + 16;
        rig.run_to(step);
        no_overlap(&rig.last()).unwrap();
        ys.push((rig.now, rig.frame("c3").unwrap().y));
        assert_eq!(rig.frame("c1").unwrap().y, a.y, "cards above never move");
    }
    let gone = 1000 + timing::FADE_OUT.as_millis() as u64;
    for (t, y) in &ys {
        if *t < gone {
            assert_eq!(*y, c.y, "waits while the leaving card fades");
        }
    }
    let after: Vec<f32> = ys
        .iter()
        .filter(|(t, _)| *t > gone)
        .map(|(_, y)| *y)
        .collect();
    assert!(
        after.windows(2).all(|w| w[1] <= w[0] + 0.5),
        "moves up steadily"
    );
    assert!(
        (after.last().unwrap() - b.y).abs() < 1.,
        "takes the freed place"
    );
    assert!(
        after.iter().filter(|y| **y != c.y && **y != b.y).count() > 3,
        "animated, not a jump"
    );
}

#[test]
fn a_card_that_grows_waits_for_its_neighbours_to_move() {
    let mut rig = Rig::new();
    rig.show(CardSpec::message("Working…").id("status"));
    rig.show(CardSpec::message("Below"));
    rig.run_to(1000);
    let before = rig.frame("status").unwrap().h;
    rig.show(
        CardSpec::message(
            "Done. I renamed the 14 files, moved them into the Archive folder and emptied the trash.",
        )
        .id("status"),
    );
    for _ in 0..80 {
        let step = rig.now + 16;
        rig.run_to(step);
        no_overlap(&rig.last()).unwrap();
    }
    let after = rig.frame("status").unwrap();
    assert!(after.h > before, "the new text shows once there is room");
    assert_eq!(after.opacity, 1., "an update does not pop again");
}

#[test]
fn clicks_pass_through_everywhere_but_an_armed_option() {
    let mut rig = Rig::new();
    rig.show(CardSpec::message("Found 2 accounts."));
    rig.show(CardSpec::prompt("Which one?", ["Work", "Personal"]));
    // Not armed yet: the prompt has just appeared.
    rig.run_to(100);
    let rows = rig.host.deck.option_rows("c2");
    assert_eq!(rows.len(), 2);
    rig.pointer(Some(center(rows[0])));
    rig.run_to(140);
    assert!(
        rig.last().iter().all(|f| !f.interactive),
        "not armed in the first moments"
    );
    rig.run_to(1200);
    let rows = rig.host.deck.option_rows("c2");
    rig.pointer(Some(center(rows[1])));
    rig.run_to(1250);
    assert!(rig.frame("c2").unwrap().interactive);
    assert!(
        !rig.frame("c1").unwrap().interactive,
        "a message never takes clicks"
    );
    // Over the question, or the message: click-through again.
    let prompt = drawn(&rig.frame("c2").unwrap());
    rig.pointer(Some((prompt.l + 20, prompt.t + 6)));
    rig.run_to(1300);
    assert!(rig.last().iter().all(|f| !f.interactive));
    let message = drawn(&rig.frame("c1").unwrap());
    rig.pointer(Some(center(message)));
    rig.run_to(1350);
    assert!(rig.last().iter().all(|f| !f.interactive));
    // The pointer is sampled only while a prompt is up.
    assert!(rig.wait().is_some_and(|d| d <= timing::POINTER_POLL));
}

#[test]
fn choosing_an_option_emits_one_event_shows_it_then_leaves() {
    let mut rig = Rig::new();
    rig.show(CardSpec::prompt(
        "Which model?",
        ["Haiku", "Sonnet", "Opus"],
    ));
    rig.run_to(1000);
    rig.events();
    let rows = rig.host.deck.option_rows("c1");
    let (a, c) = (center(rows[0]), center(rows[2]));
    // Pressed on one option, released on another: no choice.
    rig.send(Msg::Input(CardInput::Press(a.0, a.1)));
    rig.send(Msg::Input(CardInput::Release(c.0, c.1)));
    assert!(rig.events().is_empty());
    let painted = rig.frame("c1").unwrap().revision;
    rig.send(Msg::Input(CardInput::Press(c.0, c.1)));
    rig.send(Msg::Input(CardInput::Release(c.0, c.1)));
    assert_eq!(
        rig.events(),
        vec![CardEvent::Chosen {
            id: "c1".into(),
            index: 2,
            option: "Opus".into(),
            by: ChosenBy::Click
        }]
    );
    assert!(
        rig.frame("c1").unwrap().revision > painted,
        "the choice is drawn"
    );
    assert_eq!(rig.host.deck.open_prompt(), None);
    // A second click while the choice shows does nothing.
    rig.send(Msg::Input(CardInput::Press(a.0, a.1)));
    rig.send(Msg::Input(CardInput::Release(a.0, a.1)));
    assert!(rig.events().is_empty());
    let chosen_at = rig.now;
    rig.run_to(chosen_at + timing::SELECT_HOLD.as_millis() as u64 - 20);
    assert_eq!(
        rig.frame("c1").unwrap().opacity,
        1.,
        "held long enough to read"
    );
    rig.run_to(chosen_at + 1200);
    assert_eq!(
        rig.events(),
        vec![CardEvent::Closed {
            id: "c1".into(),
            reason: CloseReason::Answered
        }]
    );
    assert!(rig.last().is_empty());
}

#[test]
fn the_command_an_answer_starts_lets_the_choice_show_then_clears_the_rest() {
    let mut rig = Rig::new();
    rig.show(CardSpec::message("Found two invoices."));
    rig.show(CardSpec::prompt("Which one?", ["March", "April"]));
    rig.run_to(1000);
    rig.events();
    rig.send(Msg::Choose("c2".into(), 1));
    // The answer becomes the next command, which clears every card.
    rig.send(Msg::Clear(CloseReason::CommandStarted));
    let events = rig.events();
    assert!(events.contains(&CardEvent::Closed {
        id: "c1".into(),
        reason: CloseReason::CommandStarted
    }));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, CardEvent::Closed { id, .. } if id == "c2")),
        "{events:?}"
    );
    let chosen_at = rig.now;
    rig.run_to(chosen_at + timing::SELECT_HOLD.as_millis() as u64 - 20);
    assert_eq!(rig.frame("c2").unwrap().opacity, 1., "the choice still shows");
    rig.run_to(chosen_at + 1500);
    assert!(rig.events().contains(&CardEvent::Closed {
        id: "c2".into(),
        reason: CloseReason::Answered
    }));
    assert!(rig.last().is_empty());
}

#[test]
fn a_spoken_answer_marks_the_option_like_a_click() {
    let mut rig = Rig::new();
    rig.show(CardSpec::prompt("באיזה חשבון?", ["עבודה", "אישי"]));
    rig.run_to(600);
    rig.events();
    rig.send(Msg::Choose("c1".into(), 1));
    assert_eq!(
        rig.events(),
        vec![CardEvent::Chosen {
            id: "c1".into(),
            index: 1,
            option: "אישי".into(),
            by: ChosenBy::Voice
        }]
    );
    rig.send(Msg::Choose("c1".into(), 0));
    assert!(rig.events().is_empty(), "one answer per prompt");
}

#[test]
fn reduce_motion_fades_without_scaling_or_travel() {
    let mut rig = Rig::with(geometry(screen(1440, 900, 2.), None), true);
    rig.show(CardSpec::message("First"));
    rig.show(CardSpec::message("Second"));
    let first = rig.frame("c2").unwrap();
    assert_eq!(first.w, first.pixels.width() as f32, "no pop scale");
    rig.run_to(800);
    let old = rig.frame("c2").unwrap().y;
    let target = rig.frame("c1").unwrap().y;
    rig.send(Msg::Remove("c1".into()));
    let mut seen = Vec::new();
    for _ in 0..40 {
        let step = rig.now + 16;
        rig.run_to(step);
        if let Some(f) = rig.frame("c2") {
            assert_eq!(f.w, f.pixels.width() as f32);
            seen.push((f.y, f.opacity));
        }
    }
    assert!(
        seen.iter().all(|(y, _)| *y == old || *y == target),
        "jumps, never travels: {seen:?}"
    );
    assert!(
        seen.iter().any(|(_, o)| *o < 0.2),
        "dissolves out before the jump"
    );
    assert_eq!(seen.last().unwrap(), &(target, 1.));
}

#[test]
fn a_new_command_clears_every_card_newest_first() {
    let mut rig = Rig::new();
    for text in ["One", "Two", "Three"] {
        rig.show(CardSpec::message(text));
    }
    rig.run_to(1000);
    rig.events();
    rig.send(Msg::Clear(CloseReason::CommandStarted));
    let closed: Vec<String> = rig
        .events()
        .into_iter()
        .map(|e| match e {
            CardEvent::Closed {
                id,
                reason: CloseReason::CommandStarted,
            } => id,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(closed, ["c3", "c2", "c1"]);
    rig.run_to(1040);
    let mid = rig.last();
    let opacity = |id: &str| mid.iter().find(|f| f.id == id).unwrap().opacity;
    assert!(opacity("c3") < opacity("c1"), "the newest leaves first");
    rig.run_to(1000 + (timing::FADE_OUT + timing::STAGGER_MAX).as_millis() as u64 + 20);
    assert!(rig.last().is_empty());
    assert_eq!(rig.wait(), None);
}

#[test]
fn a_card_with_a_lifetime_leaves_by_itself() {
    let mut rig = Rig::new();
    rig.show(CardSpec::message("Copied.").ttl(Duration::from_secs(2)));
    rig.run_to(1000);
    assert!(
        rig.wait().is_some_and(|d| d <= Duration::from_secs(1)),
        "wakes for the expiry"
    );
    rig.run_to(2100);
    assert!(rig.events().contains(&CardEvent::Closed {
        id: "c1".into(),
        reason: CloseReason::Expired
    }));
}

#[test]
fn over_the_cap_the_oldest_message_leaves_never_the_question() {
    let mut rig = Rig::new();
    rig.show(CardSpec::prompt("Continue?", ["Yes", "No"]));
    for i in 0..MAX_CARDS {
        rig.show(CardSpec::message(format!("Note {i}")));
    }
    let evicted: Vec<CardEvent> = rig.events();
    assert_eq!(
        evicted,
        vec![CardEvent::Closed {
            id: "c2".into(),
            reason: CloseReason::Evicted
        }]
    );
    assert!(rig.host.deck.open_prompt().is_some());
}

#[test]
fn a_new_question_replaces_the_open_one() {
    let mut rig = Rig::new();
    rig.show(CardSpec::prompt("Which file?", ["a.txt", "b.txt"]));
    rig.show(CardSpec::prompt("Which folder?", ["Desktop", "Documents"]));
    assert!(rig.events().contains(&CardEvent::Closed {
        id: "c1".into(),
        reason: CloseReason::Replaced
    }));
    assert_eq!(rig.host.deck.open_prompt().unwrap().id, "c2");
}

#[test]
fn an_update_in_place_keeps_the_spot_and_does_not_pop_again() {
    let mut rig = Rig::new();
    rig.show(CardSpec::message("Step 1 of 3").id("progress"));
    rig.run_to(1000);
    let before = rig.frame("progress").unwrap();
    rig.show(CardSpec::message("Step 2 of 3").id("progress"));
    let after = rig.frame("progress").unwrap();
    assert_eq!((after.x, after.y, after.opacity), (before.x, before.y, 1.));
    assert!(after.revision > before.revision);
    assert!(rig.events().is_empty(), "the same card, not a new one");
}

#[test]
fn the_default_stack_hangs_under_the_indicator_and_follows_it() {
    let s = screen(1440, 900, 2.);
    let top = orb(1360, 80, 160, None);
    let mut rig = Rig::with(geometry(s.clone(), Some(top.clone())), false);
    for text in ["Opening Safari.", "Found the page.", "Logged in."] {
        rig.show(CardSpec::message(text));
    }
    rig.run_to(1000);
    let frames = rig.last();
    let body = Bx::from_rect(top.body);
    let first = drawn(&frames[0]);
    assert_eq!(first.t, body.b + 20, "one gap under the orb");
    let centre = |b: Bx| (b.l + b.r) / 2;
    assert!(
        (centre(first) - centre(body)).abs() <= 1,
        "centred under it"
    );
    for pair in frames.windows(2) {
        assert!(drawn(&pair[1]).t > drawn(&pair[0]).b, "growing downward");
    }
    // Dragged to the bottom right corner: no room below, so the stack
    // follows it and grows upward.
    let corner = orb(2880 - 24 - 160, 1800 - 140 - 24 - 160, 160, None);
    rig.send(Msg::Hud(geometry(s.clone(), Some(corner.clone()))));
    for _ in 0..120 {
        let step = rig.now + 16;
        rig.run_to(step);
        no_overlap(&rig.last()).unwrap();
    }
    let frames = rig.last();
    assert_eq!(frames.len(), 3);
    let body = Bx::from_rect(corner.body);
    for f in &frames {
        let b = drawn(f);
        assert!(b.b <= body.t, "above the orb: {b:?} vs {body:?}");
        assert!(b.r <= Bx::from_rect(s.usable).r - 24, "inside the margin");
    }
    assert_eq!(
        drawn(&frames[0]).b,
        body.t - 20,
        "the first card sits closest"
    );
    assert!(rig.events().is_empty(), "moved, not closed");
}

#[test]
fn the_stack_makes_room_for_the_quick_panel_opening_under_the_indicator() {
    let s = screen(1440, 900, 2.);
    let closed = orb(1300, 80, 160, None);
    let mut rig = Rig::with(geometry(s.clone(), Some(closed.clone())), false);
    rig.show(CardSpec::message("Downloaded 3 files."));
    rig.show(CardSpec::message("Moved them to Archive."));
    rig.run_to(1000);
    let panel = Rect {
        x: 1040,
        y: 260,
        width: 680,
        height: 700,
    };
    let open = orb(1300, 80, 160, Some(panel));
    rig.send(Msg::Hud(geometry(s.clone(), Some(open.clone()))));
    for _ in 0..120 {
        let step = rig.now + 16;
        rig.run_to(step);
        no_overlap(&rig.last()).unwrap();
    }
    let blocks = indicator_boxes(&open);
    for f in rig.last() {
        assert_eq!(f.opacity, 1.);
        for b in &blocks {
            assert!(!drawn(&f).overlaps(*b), "{f:?} on {b:?}");
        }
        assert!(
            drawn(&f).t >= panel.y + panel.height as i32,
            "below the open panel"
        );
    }
}

#[test]
fn hidden_for_a_capture_nothing_is_drawn_until_restored() {
    let mut rig = Rig::new();
    rig.show(CardSpec::message("Hello"));
    let (tx, _rx) = tokio::sync::oneshot::channel();
    rig.send(Msg::Hide(true, tx));
    assert!(rig.probe.lock().unwrap().hidden);
    let before = rig.presents();
    rig.run_to(500);
    assert_eq!(rig.presents(), before);
    let (tx, _rx) = tokio::sync::oneshot::channel();
    rig.send(Msg::Hide(false, tx));
    assert_eq!(rig.presents(), before + 1, "the current state at once");
}

#[derive(Default)]
struct CountingProbe {
    hides: Vec<bool>,
}

#[derive(Clone, Default)]
struct Counting(Arc<Mutex<CountingProbe>>);

impl CardSurfaces for Counting {
    fn present(&mut self, _: &[CardFrame]) -> Result<(), super::CardError> {
        Ok(())
    }
    fn set_hidden(&mut self, hidden: bool) -> Result<(), super::CardError> {
        self.0.lock().unwrap().hides.push(hidden);
        Ok(())
    }
}

#[test]
fn a_capture_with_no_card_up_never_reaches_the_platform_and_overlaps_nest() {
    let probe = Counting::default();
    let calls = probe.0.clone();
    let (tx, _events) = broadcast::channel(16);
    let t0 = Instant::now();
    let mut host = CardHost::new(
        probe,
        tx,
        Arc::new(Mutex::new(Mirror::default())),
        Some(geometry(screen(1440, 900, 2.), None)),
        t0,
    );
    let hide = |host: &mut CardHost<Counting>, hide: bool| {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        host.handle(Msg::Hide(hide, tx), t0);
        rx.try_recv().unwrap().unwrap();
    };
    hide(&mut host, true);
    hide(&mut host, false);
    assert!(calls.lock().unwrap().hides.is_empty(), "nothing to hide");
    host.handle(Msg::Show(CardSpec::message("Working on it")), t0);
    host.step(t0).unwrap();
    // Two captures overlap: hidden at the first start, back at the last end.
    hide(&mut host, true);
    hide(&mut host, true);
    hide(&mut host, false);
    assert_eq!(calls.lock().unwrap().hides, vec![true]);
    hide(&mut host, false);
    assert_eq!(calls.lock().unwrap().hides, vec![true, false]);
}

#[test]
fn a_newcomer_waits_for_the_room_a_leaving_card_holds() {
    // Room for one column of two cards only.
    let small = screen(240, 260, 1.);
    let mut rig = Rig::with(geometry(small, None), false);
    rig.show(CardSpec::message("First card with a few words"));
    rig.show(CardSpec::message("Second card with a few words"));
    rig.run_to(1000);
    rig.send(Msg::Remove("c1".into()));
    rig.show(CardSpec::message("Third card with a few words"));
    let mut appeared = None;
    for _ in 0..80 {
        let step = rig.now + 16;
        rig.run_to(step);
        if std::env::var("CARDS_DEBUG").is_ok() {
            let fs: Vec<String> = rig
                .last()
                .iter()
                .map(|f| format!("{} {:?} o{:.2}", f.id, drawn(f), f.opacity))
                .collect();
            eprintln!("{} {:?} rest {:?}", rig.now, fs, rig.host.deck.rest_boxes());
        }
        no_overlap(&rig.last()).unwrap();
        if appeared.is_none() && rig.frame("c3").is_some() {
            appeared = Some(rig.now);
        }
    }
    let gone = 1000 + timing::FADE_OUT.as_millis() as u64;
    assert!(appeared.is_some_and(|t| t >= gone), "{appeared:?}");
    assert_eq!(rig.host.deck.waiting(), 0);
}

#[test]
fn property_no_drawn_frame_ever_overlaps_another_or_leaves_the_screen() {
    // CARDS_CASES and CARDS_SEED widen the search when hunting a bug.
    let env = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let mut rng = super::layout::tests::Rng::new(env("CARDS_SEED", 7));
    for case in 0..env("CARDS_CASES", 60) {
        let scale = if rng.below(2) == 0 { 1. } else { 2. };
        let s = screen(
            900 + rng.below(800) as u32,
            600 + rng.below(400) as u32,
            scale,
        );
        let bounds = Bx::from_rect(s.bounds);
        let mut rig = Rig::with(geometry(s.clone(), None), rng.below(4) == 0);
        let mut indicator: Option<Indicator> = None;
        let mut next_id = 0;
        for _ in 0..30 {
            match rng.below(10) {
                0..=3 => {
                    let words = 1 + rng.below(30) as usize;
                    let text = "word ".repeat(words);
                    let placement = match rng.below(4) {
                        0 => Placement::Anchor(match rng.below(4) {
                            0 => Anchor::TopRight,
                            1 => Anchor::BottomLeft,
                            2 => Anchor::BottomRight,
                            _ => Anchor::Center,
                        }),
                        _ => Placement::Stack,
                    };
                    next_id += 1;
                    rig.show(
                        CardSpec::message(text)
                            .at(placement)
                            .id(format!("m{next_id}")),
                    );
                }
                4 => {
                    let id = format!("m{}", 1 + rng.below(next_id.max(1) as u64));
                    rig.show(CardSpec::message("word ".repeat(1 + rng.below(40) as usize)).id(id));
                }
                5 => {
                    let id = format!("m{}", 1 + rng.below(next_id.max(1) as u64));
                    rig.send(Msg::Remove(id));
                }
                6 => rig.show(CardSpec::prompt("Which?", ["One", "Two", "Three"])),
                7 if rng.below(3) == 0 => rig.send(Msg::Clear(CloseReason::Cleared)),
                8 => {
                    let size = 120;
                    let x = rng.below(s.bounds.width as u64 - size as u64) as i32;
                    let y = s.usable.y + rng.below(s.usable.height as u64 - size as u64) as i32;
                    let panel = match rng.below(3) {
                        0 => None,
                        // Open under the orb, or over it near the bottom.
                        1 => Some(Rect {
                            x: (x - 200).max(0),
                            y: y + size as i32 + 16,
                            width: 520,
                            height: 300,
                        }),
                        _ => Some(Rect {
                            x: (x - 200).max(0),
                            y: (y - 316).max(0),
                            width: 520,
                            height: 300,
                        }),
                    };
                    indicator = Some(orb(x, y, size, panel));
                    rig.send(Msg::Hud(geometry(s.clone(), indicator.clone())));
                }
                _ => {}
            }
            let until = rig.now + 16 * (1 + rng.below(20));
            while rig.now < until {
                let step = rig.now + 16;
                rig.run_to(step);
                let frames = rig.last();
                if let Err(e) = no_overlap(&frames) {
                    panic!("case {case} at {} ms: {e}", rig.now);
                }
                if std::env::var("CARDS_DEBUG").is_ok_and(|v| v == case.to_string()) {
                    let fs: Vec<String> = frames
                        .iter()
                        .map(|f| {
                            format!(
                                "{} {:?} o{:.2} s{:.3}",
                                f.id,
                                drawn(f),
                                f.opacity,
                                f.w / f.pixels.width() as f32
                            )
                        })
                        .collect();
                    eprintln!(
                        "{} {:?} {:?} rest {:?}\n    {}",
                        rig.now,
                        bounds,
                        fs,
                        rig.host.deck.rest_boxes(),
                        rig.host.deck.debug_state()
                    );
                }
                for f in &frames {
                    assert!(
                        drawn(f).inside(bounds.inflate(1)),
                        "case {case}: {f:?} off screen"
                    );
                }
            }
        }
        // Once settled, nothing rests on the indicator, its caption or panel.
        let settle = rig.now + 1500;
        rig.run_to(settle);
        if let Some(indicator) = &indicator {
            for f in rig.last() {
                for b in indicator_boxes(indicator) {
                    assert!(!drawn(&f).overlaps(b), "case {case}: {f:?} rests on {b:?}");
                }
            }
        }
    }
}

#[tokio::test]
async fn the_card_thread_mirrors_the_open_prompt_and_streams_events() {
    let surfaces = TestSurfaces::default();
    let overlay = CardOverlay::start(surfaces).unwrap();
    let mut events = overlay.events();
    let id = overlay
        .show(CardSpec::prompt("Which?", ["Left", "Right"]))
        .unwrap();
    assert_eq!(
        overlay.open_prompt().map(|p| p.options),
        Some(vec!["Left".into(), "Right".into()]),
        "visible to the matcher at once"
    );
    overlay.choose(&id, 1);
    assert_eq!(overlay.open_prompt(), None);
    // No display is known in this test, so the card is still waiting for a
    // place; a spoken answer still counts and closes it.
    let chosen = tokio::time::timeout(Duration::from_secs(2), events.next()).await;
    assert!(
        matches!(
            chosen,
            Ok(Some(CardEvent::Chosen {
                index: 1,
                by: ChosenBy::Voice,
                ..
            }))
        ),
        "{chosen:?}"
    );
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(
        overlay.open_prompt(),
        None,
        "the thread does not resurrect it"
    );
    assert!(overlay.show(CardSpec::prompt("Bad", ["only"])).is_err());
    drop(overlay);
}
