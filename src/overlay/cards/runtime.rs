//! The card thread. It owns the deck, wakes for commands, input and HUD
//! changes, draws frames only while something moves, samples the pointer
//! only while a prompt is on screen, and otherwise sleeps.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use futures::{future::BoxFuture, stream::BoxStream};
use tokio::sync::{broadcast, oneshot};

use super::{
    CardError, CardEvent, CardId, CardSpec, Cards, ChosenBy, CloseReason, Indicator, OpenPrompt,
    deck::{CardFrame, Deck},
    layout::{Bx, Screen},
    motion::timing,
};
use crate::desktop::Rect;

/// The platform side: native windows for cards. Called on the card thread;
/// an implementation forwards to its UI thread as it needs.
pub trait CardSurfaces: Send + 'static {
    /// Show exactly these cards, one window per key, and drop the rest.
    fn present(&mut self, frames: &[CardFrame]) -> Result<(), CardError>;
    /// Hide every card window for a capture, or bring them back.
    fn set_hidden(&mut self, hidden: bool) -> Result<(), CardError>;
    /// The global pointer in physical pixels.
    fn pointer(&mut self) -> Option<(i32, i32)> {
        None
    }
    /// The system asks for reduced motion.
    fn reduce_motion(&mut self) -> bool {
        false
    }
    /// The platform blurs the desktop behind each card, as behind the Pill.
    fn material(&self) -> bool {
        false
    }
}

/// Where the HUD is: displays with their usable areas, the display the
/// indicator docks on, the indicator, and any other HUD surface cards keep
/// clear of. Global physical pixels.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HudGeometry {
    pub screens: Vec<Screen>,
    pub dock: Option<String>,
    pub indicator: Option<Indicator>,
    pub obstacles: Vec<Rect>,
}

impl HudGeometry {
    fn obstacles(&self) -> Vec<Bx> {
        self.obstacles
            .iter()
            .filter(|r| r.width > 1 || r.height > 1)
            .map(|r| Bx::from_rect(*r))
            .collect()
    }
}

/// Physical clicks on a card window, in global pixels. The platform drops
/// synthetic events before they get here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardInput {
    Press(i32, i32),
    Release(i32, i32),
}

/// The open prompt as the owner should see it. The handle writes its
/// expectation at once; the thread overwrites it only after it has applied
/// every message the handle sent, so an answer can never race a new prompt.
#[derive(Default)]
pub(super) struct Mirror {
    prompt: Option<OpenPrompt>,
    sent: u64,
    applied: u64,
}

pub(super) enum Msg {
    Show(CardSpec),
    Remove(CardId),
    Clear(CloseReason),
    Choose(CardId, usize),
    Focus(Option<String>),
    Hud(HudGeometry),
    Input(CardInput),
    Hide(bool, oneshot::Sender<Result<(), CardError>>),
}

impl Msg {
    /// Sent through a [`CardOverlay`] handle, as opposed to the HUD or input.
    fn is_from_handle(&self) -> bool {
        !matches!(self, Msg::Hud(_) | Msg::Input(_))
    }
}

static GEOMETRY: Mutex<Option<HudGeometry>> = Mutex::new(None);
static LISTENER: Mutex<Option<mpsc::Sender<Msg>>> = Mutex::new(None);

fn update_hud(change: impl FnOnce(&mut HudGeometry)) {
    let geometry = {
        let mut last = GEOMETRY.lock().unwrap();
        let mut next = last.clone().unwrap_or_default();
        change(&mut next);
        if last.as_ref() == Some(&next) {
            return;
        }
        *last = Some(next.clone());
        next
    };
    if let Some(tx) = LISTENER.lock().unwrap().as_ref() {
        let _ = tx.send(Msg::Hud(geometry));
    }
}

/// Replace everything the cards know about the HUD at once.
pub fn publish_hud(geometry: HudGeometry) {
    update_hud(|g| *g = geometry);
}

/// The displays, after every HUD frame. Cheap when nothing changed; wakes
/// the card thread when something did.
pub fn publish_screens(screens: Vec<Screen>, dock: Option<String>) {
    update_hud(|g| {
        g.screens = screens;
        g.dock = dock;
    });
}

/// The indicator the default stack attaches to, whenever it moves, grows
/// (a longer caption, the quick panel opening) or hides (`None`). Cheap
/// when nothing changed.
pub fn publish_indicator(indicator: Option<Indicator>) {
    update_hud(|g| g.indicator = indicator);
}

/// A physical click from the platform's UI thread.
pub fn send_input(input: CardInput) {
    if let Some(tx) = LISTENER.lock().unwrap().as_ref() {
        let _ = tx.send(Msg::Input(input));
    }
}

/// One frame's worth of what the platform was last told, to skip repeats.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    key: u64,
    revision: u64,
    geometry: [i32; 5],
    interactive: bool,
}

fn shown(frames: &[CardFrame]) -> Vec<Shown> {
    frames
        .iter()
        .map(|f| Shown {
            key: f.key,
            revision: f.revision,
            // Hundredths of a pixel and thousandths of opacity.
            geometry: [
                (f.x * 100.).round() as i32,
                (f.y * 100.).round() as i32,
                (f.w * 100.).round() as i32,
                (f.h * 100.).round() as i32,
                (f.opacity * 1000.).round() as i32,
            ],
            interactive: f.interactive,
        })
        .collect()
}

/// The deck and its platform, driven by explicit instants.
pub struct CardHost<S> {
    pub(super) deck: Deck,
    pub(super) surfaces: S,
    /// Captures under way that want the cards hidden; they can overlap.
    hides: u32,
    /// The platform was told to hide: something was on screen at the first.
    surfaces_hidden: bool,
    shown: Vec<Shown>,
    next_frame: Instant,
    events: broadcast::Sender<CardEvent>,
    prompt: Arc<Mutex<Mirror>>,
    pub(super) presents: usize,
    hovering: bool,
}

impl<S: CardSurfaces> CardHost<S> {
    pub(super) fn new(
        mut surfaces: S,
        events: broadcast::Sender<CardEvent>,
        prompt: Arc<Mutex<Mirror>>,
        geometry: Option<HudGeometry>,
        now: Instant,
    ) -> Self {
        let mut deck = Deck::new(surfaces.material());
        deck.set_reduce_motion(surfaces.reduce_motion());
        if let Some(geometry) = geometry {
            let obstacles = geometry.obstacles();
            deck.set_hud(
                geometry.screens,
                geometry.dock,
                obstacles,
                geometry.indicator,
                now,
            );
        }
        Self {
            deck,
            surfaces,
            hides: 0,
            surfaces_hidden: false,
            shown: Vec::new(),
            next_frame: now,
            events,
            prompt,
            presents: 0,
            hovering: false,
        }
    }

    pub(super) fn handle(&mut self, msg: Msg, now: Instant) {
        if msg.is_from_handle() {
            self.prompt.lock().unwrap().applied += 1;
        }
        match msg {
            Msg::Show(spec) => {
                // Reduce motion can change at any time; read it per card.
                let reduce = self.surfaces.reduce_motion();
                self.deck.set_reduce_motion(reduce);
                self.deck.show(spec, now);
            }
            Msg::Remove(id) => {
                self.deck.remove(&id, now);
            }
            Msg::Clear(reason) => self.deck.clear(reason, now),
            Msg::Choose(id, index) => {
                self.deck.choose(&id, index, ChosenBy::Voice, now);
            }
            Msg::Focus(display) => self.deck.set_focus(display, now),
            Msg::Hud(geometry) => {
                let obstacles = geometry.obstacles();
                self.deck.set_hud(
                    geometry.screens,
                    geometry.dock,
                    obstacles,
                    geometry.indicator,
                    now,
                );
            }
            Msg::Input(CardInput::Press(x, y)) => {
                self.deck.press((x, y), now);
            }
            Msg::Input(CardInput::Release(x, y)) => {
                self.deck.release((x, y), now);
            }
            Msg::Hide(hide, done) => {
                let _ = done.send(self.hide(hide));
            }
        }
    }

    /// One capture starts (`true`) or ends. With no card on screen at the
    /// start there is nothing to hide and the platform is not called, so a
    /// capture with no cards up costs nothing.
    fn hide(&mut self, hide: bool) -> Result<(), CardError> {
        if hide {
            if self.hides == 0 && !self.shown.is_empty() {
                self.surfaces.set_hidden(true)?;
                self.surfaces_hidden = true;
            }
            self.hides += 1;
        } else {
            self.hides = self.hides.saturating_sub(1);
            if self.hides == 0 && self.surfaces_hidden {
                self.surfaces.set_hidden(false)?;
                self.surfaces_hidden = false;
                // Show the current state at once, not the stale one.
                self.shown.clear();
            }
        }
        Ok(())
    }

    fn hidden(&self) -> bool {
        self.hides > 0
    }

    /// Advance the deck and show its new state when it changed.
    pub(super) fn step(&mut self, now: Instant) -> Result<(), CardError> {
        self.deck.tick(now);
        if self.deck.wants_pointer() && !self.hidden() {
            let at = self.surfaces.pointer();
            self.deck.pointer(at, now);
            self.hovering = true;
        } else if self.hovering {
            self.deck.pointer(None, now);
            self.hovering = false;
        }
        let animating = self.deck.animating(now);
        if animating && now >= self.next_frame {
            self.next_frame = now + timing::FRAME;
        }
        self.publish();
        if self.hidden() {
            return Ok(());
        }
        let frames = self.deck.frames(now);
        let next = shown(&frames);
        if next != self.shown {
            self.surfaces.present(&frames)?;
            self.presents += 1;
            self.shown = next;
        }
        Ok(())
    }

    fn publish(&mut self) {
        let mut mirror = self.prompt.lock().unwrap();
        if mirror.applied == mirror.sent {
            mirror.prompt = self.deck.open_prompt();
        }
        drop(mirror);
        for event in self.deck.take_events() {
            let _ = self.events.send(event);
        }
    }

    /// How long the thread may sleep: a frame while anything moves, the
    /// pointer sample while a prompt is up, the next timer otherwise.
    pub(super) fn wait_duration(&mut self, now: Instant) -> Option<Duration> {
        let mut wait: Option<Duration> = None;
        let mut until = |at: Instant| {
            let d = at.saturating_duration_since(now);
            wait = Some(wait.map_or(d, |w| w.min(d)));
        };
        if self.deck.animating(now) && !self.hidden() {
            until(self.next_frame.max(now));
        }
        if self.deck.wants_pointer() && !self.hidden() {
            until(now + timing::POINTER_POLL);
        }
        if let Some(at) = self.deck.deadline() {
            until(at);
        }
        wait
    }
}

/// The running card overlay: a thread with a deck and a platform surface.
pub struct CardOverlay {
    tx: mpsc::Sender<Msg>,
    events: broadcast::Sender<CardEvent>,
    prompt: Arc<Mutex<Mirror>>,
    next: AtomicU64,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl CardOverlay {
    pub fn start<S: CardSurfaces>(surfaces: S) -> Result<Self, CardError> {
        let (tx, rx) = mpsc::channel::<Msg>();
        let events = broadcast::channel(64).0;
        let prompt = Arc::new(Mutex::new(Mirror::default()));
        let (sink, mirror) = (events.clone(), prompt.clone());
        let worker = thread::Builder::new()
            .name("deskdive-cards".into())
            .spawn(move || {
                let geometry = GEOMETRY.lock().unwrap().clone();
                let mut host = CardHost::new(surfaces, sink, mirror, geometry, Instant::now());
                loop {
                    let timeout = host.wait_duration(Instant::now());
                    let first = match timeout {
                        Some(t) => rx.recv_timeout(t),
                        None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                    };
                    match first {
                        Ok(msg) => host.handle(msg, Instant::now()),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    while let Ok(msg) = rx.try_recv() {
                        host.handle(msg, Instant::now());
                    }
                    if let Err(error) = host.step(Instant::now()) {
                        tracing::debug!(%error, "cards: present failed");
                    }
                }
                let _ = host.surfaces.present(&[]);
            })
            .map_err(|e| CardError::Unavailable(e.to_string()))?;
        *LISTENER.lock().unwrap() = Some(tx.clone());
        Ok(Self {
            tx,
            events,
            prompt,
            next: AtomicU64::new(0),
            worker: Mutex::new(Some(worker)),
        })
    }

    /// Send a message and update the owner's view of the open prompt in the
    /// same step, under the mirror's lock so the order matches the channel.
    fn send_with(&self, msg: Msg, prompt: impl FnOnce(&mut Option<OpenPrompt>)) {
        let mut mirror = self.prompt.lock().unwrap();
        prompt(&mut mirror.prompt);
        if self.tx.send(msg).is_ok() {
            mirror.sent += 1;
        }
    }

    fn send(&self, msg: Msg) {
        self.send_with(msg, |_| {});
    }

    fn hide(&self, hidden: bool) -> BoxFuture<'_, Result<(), CardError>> {
        let (done, ack) = oneshot::channel();
        self.send(Msg::Hide(hidden, done));
        Box::pin(async move {
            ack.await
                .map_err(|_| CardError::Unavailable("card thread".into()))?
        })
    }
}

impl Drop for CardOverlay {
    fn drop(&mut self) {
        // The static listener holds a sender too; the thread ends only once
        // every sender is gone.
        LISTENER.lock().unwrap().take();
        let (tx, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.tx, tx));
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
    }
}

impl Cards for CardOverlay {
    fn show(&self, mut spec: CardSpec) -> Result<CardId, CardError> {
        spec.validate()?;
        let id = spec
            .id
            .clone()
            .unwrap_or_else(|| format!("c{}", self.next.fetch_add(1, Ordering::Relaxed) + 1));
        spec.id = Some(id.clone());
        let opened = match &spec.content {
            super::Content::Prompt { question, options } => Some(OpenPrompt {
                id: id.clone(),
                question: question.clone(),
                options: options.clone(),
            }),
            super::Content::Message { .. } => None,
        };
        let replaced = id.clone();
        // A prompt is visible to the answer matcher before the thread wakes;
        // a message that replaces the open prompt's id closes it.
        self.send_with(Msg::Show(spec), move |prompt| match opened {
            Some(open) => *prompt = Some(open),
            None if prompt.as_ref().is_some_and(|p| p.id == replaced) => *prompt = None,
            None => {}
        });
        Ok(id)
    }

    fn remove(&self, id: &str) {
        self.send_with(Msg::Remove(id.to_owned()), |prompt| {
            if prompt.as_ref().is_some_and(|p| p.id == id) {
                *prompt = None;
            }
        });
    }

    fn clear(&self) {
        self.send_with(Msg::Clear(CloseReason::Cleared), |prompt| *prompt = None);
    }

    fn command_started(&self) {
        self.send_with(Msg::Clear(CloseReason::CommandStarted), |prompt| {
            *prompt = None
        });
    }

    fn choose(&self, id: &str, index: usize) {
        self.send_with(Msg::Choose(id.to_owned(), index), |prompt| {
            if prompt.as_ref().is_some_and(|p| p.id == id) {
                *prompt = None;
            }
        });
    }

    fn set_focus(&self, display: Option<String>) {
        self.send(Msg::Focus(display));
    }

    fn open_prompt(&self) -> Option<OpenPrompt> {
        self.prompt.lock().unwrap().prompt.clone()
    }

    fn events(&self) -> BoxStream<'static, CardEvent> {
        Box::pin(futures::stream::unfold(
            self.events.subscribe(),
            |mut rx| async move {
                loop {
                    match rx.recv().await {
                        Ok(event) => return Some((event, rx)),
                        Err(broadcast::error::RecvError::Closed) => return None,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    }
                }
            },
        ))
    }

    fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
        self.hide(true)
    }

    fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
        self.hide(false)
    }
}
