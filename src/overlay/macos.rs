//! AppKit objects stay on the process main thread. Only owned pixels, input
//! events and acknowledgements cross the native overlay worker boundary.
use super::native::{Surfaces, UiInput};
use super::*;
use crate::desktop::macos::Screen;
use crate::desktop::{CoordinateMapper, macos::screens};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
mod viewport;
mod wake;
use wake::Signal;
type Wake = Arc<dyn Fn() + Send + Sync>;
use tiny_skia::Pixmap;

mod appkit;
pub(crate) mod cards;
use super::cards as cards_api;
use super::jupie;
use crate::desktop::macos::objc::Pool;
use appkit::{Application, Windows};

type Task = Box<dyn FnOnce(&mut Option<Windows>) + Send>;
static MAIN: Mutex<Option<mpsc::Sender<Task>>> = Mutex::new(None);

/// macOS CLI entry point for commands that need the HUD. Invoke on the process
/// main thread, constructing the async runtime inside the supplied closure.
pub fn run_with_appkit<T: Send + 'static>(
    run: impl FnOnce() -> T + Send + 'static,
) -> Result<T, OverlayError> {
    let _pool = Pool::new();
    let app = Application::launch()?;
    let (tx, rx) = mpsc::channel();
    *MAIN.lock().unwrap() = Some(tx);
    // Set the flag before posting, including during panic unwinding. Thread
    // is_finished() can still be false when the final event is consumed.
    struct Finished(Arc<AtomicBool>);
    impl Drop for Finished {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
            appkit::post_wake();
        }
    }
    let done = Arc::new(AtomicBool::new(false));
    let finished = Finished(done.clone());
    let worker = std::thread::spawn(move || {
        let _finished = finished;
        run()
    });
    let mut windows = None;
    loop {
        let _pool = Pool::new();
        while let Ok(task) = rx.try_recv() {
            task(&mut windows);
        }
        if let Some(windows) = windows.as_mut() {
            windows.after_tasks();
        }
        if done.load(Ordering::Acquire) {
            break;
        }
        app.pump(windows.as_mut());
    }
    MAIN.lock().unwrap().take();
    while let Ok(task) = rx.try_recv() {
        task(&mut windows);
    }
    drop(windows);
    NativeOverlay::clear_status_items();
    worker
        .join()
        .map_err(|_| OverlayError::Backend("run_with_appkit worker".into()))
}

impl NativeOverlay {
    pub(crate) fn wake_hover() {
        appkit::post_wake();
    }

    pub(crate) fn dispatch_appkit(task: impl FnOnce() + Send + 'static) -> bool {
        let Some(tx) = MAIN.lock().unwrap().clone() else {
            return false;
        };
        if tx.send(Box::new(move |_| task())).is_err() {
            return false;
        }
        appkit::post_wake();
        true
    }
}

pub(super) struct Panels {
    sender: mpsc::Sender<Task>,
    signal: Arc<Signal>,
    layout: Option<(Rect, Vec<crate::desktop::MonitorInfo>)>,
    displays: std::cell::RefCell<Vec<appkit::Display>>,
    canvas_reset: bool,
    character: Character,
}

/// Jupie's share of the panels: frames on their way to the main thread and
/// the indicator the message cards attach to.
#[derive(Default)]
struct Character {
    available: std::cell::Cell<Option<bool>>,
    /// A frame that moves something, for the next draw.
    pending: Option<jupie::CharacterFrame>,
    /// The last frame drawn.
    placed: Option<jupie::CharacterFrame>,
    indicator: Option<cards_api::Indicator>,
    /// The displays the cards were last told about while Jupie showed.
    observed: Option<(Vec<Observed>, u32)>,
}

/// A display as the cards see it: id, bounds, usable area, scale bits.
type Observed = (u32, Rect, Rect, u64);

impl Character {
    fn hosting(&self) -> bool {
        self.indicator.is_some()
    }
}

struct Frame {
    screens: Vec<Screen>,
    dock: appkit::Display,
    pill_input: Option<InputShape>,
    panel_input: Option<InputShape>,
    face: FaceKind,
    workspace: Rect,
    rebuild: bool,
    patches: Vec<(Rect, Pixmap)>,
    pill: Pixmap,
    pill_bounds: Rect,
    pill_dirty: bool,
    panel: Option<(Pixmap, Rect)>,
    panel_dirty: bool,
    character: Option<jupie::CharacterFrame>,
}

fn disconnected() -> OverlayError {
    OverlayError::Unavailable("run_with_appkit".into())
}

impl Panels {
    pub(super) fn new() -> Result<Self, OverlayError> {
        let sender = MAIN.lock().unwrap().clone().ok_or_else(disconnected)?;
        let signal = Arc::new(Signal::default());
        let events = signal.clone();
        Self::dispatch(&sender, move |windows| {
            if windows.is_some() {
                return Err(OverlayError::Unavailable("NSPanel (duplicate)".into()));
            }
            *windows = Some(Windows::new(events)?);
            Ok(())
        })?;
        Ok(Self {
            sender,
            signal,
            layout: None,
            displays: Default::default(),
            canvas_reset: false,
            character: Character::default(),
        })
    }

    fn dispatch<T: Send + 'static>(
        sender: &mpsc::Sender<Task>,
        task: impl FnOnce(&mut Option<Windows>) -> Result<T, OverlayError> + Send + 'static,
    ) -> Result<T, OverlayError> {
        let (tx, rx) = mpsc::channel();
        sender
            .send(Box::new(move |windows| {
                let _ = tx.send(task(windows));
            }))
            .map_err(|_| disconnected())?;
        appkit::post_wake();
        rx.recv().map_err(|_| disconnected())?
    }

    fn call<T: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Windows) -> Result<T, OverlayError> + Send + 'static,
    ) -> Result<T, OverlayError> {
        Self::dispatch(&self.sender, move |state| {
            task(state.as_mut().ok_or_else(disconnected)?)
        })
    }
}

impl Drop for Panels {
    fn drop(&mut self) {
        let _ = self.sender.send(Box::new(|windows| {
            windows.take();
        }));
        appkit::post_wake();
    }
}

impl Surfaces for Panels {
    fn poll_interval(&self) -> Option<Duration> {
        None
    }
    fn waker(&self) -> Option<Wake> {
        let signal = self.signal.clone();
        Some(Arc::new(move || signal.notify()))
    }
    fn wait(&mut self, timeout: Option<Duration>) -> Result<(), OverlayError> {
        self.signal.wait(timeout);
        Ok(())
    }
    fn set_wake(&mut self, wake: Wake) {
        let _ = self.call(move |w| {
            w.wake = Some(wake);
            Ok(())
        });
    }
    fn take_canvas_reset(&mut self) -> bool {
        std::mem::take(&mut self.canvas_reset)
    }
    fn supports_partial_canvas_updates(&self) -> bool {
        true
    }
    fn displays(&self) -> ResultOf<Vec<crate::desktop::MonitorInfo>> {
        if self.displays.borrow().is_empty() {
            self.workspace()?;
        }
        Ok(self
            .displays
            .borrow()
            .iter()
            .map(|display| {
                let mut info = display.screen.info();
                info.work_area = Some(display.usable);
                info.scale_factor = display.scale;
                info
            })
            .collect())
    }

    fn draw_update(&mut self, u: DrawUpdate<'_>) -> ResultOf<()> {
        if self.displays.borrow().is_empty() {
            self.workspace()?;
        }
        let displays = self.displays.borrow();
        let dock = displays
            .iter()
            .find(|d| d.screen.id.to_string() == u.dock_id || u.dock_id.is_empty())
            .copied()
            .ok_or_else(|| OverlayError::Unavailable("NSScreenNumber".into()))?;
        let screens: Vec<_> = displays.iter().map(|d| d.screen).collect();
        let layout = (u.workspace, screens.iter().map(Screen::info).collect());
        let rebuild = self.layout.as_ref() != Some(&layout);
        if rebuild && u.canvas.is_none() {
            self.canvas_reset = true;
        }
        let mut patches = Vec::new();
        if let Some(canvas) = u.canvas {
            let full = Rect {
                x: 0,
                y: 0,
                width: canvas.width(),
                height: canvas.height(),
            };
            if let Some(damage) = u.damage
                && !rebuild
            {
                for &area in damage {
                    if let Some((r, _)) = viewport::clamp_viewport(area, full) {
                        let patch = tiny_skia::IntRect::from_xywh(r.x, r.y, r.width, r.height)
                            .and_then(|b| canvas.clone_rect(b))
                            .ok_or_else(|| OverlayError::Backend("Canvas damage bounds".into()))?;
                        patches.push((r, patch));
                    }
                }
            } else {
                patches.push((full, canvas.clone()));
            }
        }
        let uploaded = !patches.is_empty();
        // Cards keep clear of the visible Pill and Quick Panel.
        let visible = |bounds: Rect, shape: Option<InputShape>| {
            shape.map_or(bounds, |s| Rect {
                x: bounds.x + s.rect.x,
                y: bounds.y + s.rect.y,
                ..s.rect
            })
        };
        let panel_rect = u.panel.map(|(_, b)| visible(b, u.panel_input));
        let pill_rect = visible(u.pill_bounds, u.pill_input);
        if self.character.hosting() {
            // Jupie is the indicator: tell the cards about the displays only
            // when they change, then put Jupie back in the Pill's place.
            let key = (
                displays
                    .iter()
                    .map(|d| (d.screen.id, d.screen.pixels, d.usable, d.scale.to_bits()))
                    .collect(),
                dock.screen.id,
            );
            if self.character.observed.as_ref() != Some(&key) {
                cards::observe(&displays, &dock, pill_rect, panel_rect);
                cards_api::publish_indicator(self.character.indicator.clone());
                self.character.observed = Some(key);
            }
        } else {
            self.character.observed = None;
            cards::observe(&displays, &dock, pill_rect, panel_rect);
        }
        let character = self.character.pending.take();
        if let Some(frame) = &character {
            self.character.placed = Some(jupie::CharacterFrame {
                scripts: vec![],
                ..frame.clone()
            });
        }
        let frame = Frame {
            screens,
            dock,
            pill_input: u.pill_input,
            panel_input: u.panel_input,
            face: u.face,
            workspace: u.workspace,
            rebuild,
            patches,
            pill: u.pill.clone(),
            pill_bounds: u.pill_bounds,
            pill_dirty: u.pill_dirty,
            panel: u.panel.map(|(p, b)| (p.clone(), b)),
            panel_dirty: u.panel_dirty,
            character,
        };
        self.call(move |w| w.draw(frame))?;
        if uploaded {
            self.layout = Some(layout);
            self.canvas_reset = false;
        }
        Ok(())
    }

    fn capture_excluded(&self) -> Result<bool, OverlayError> {
        self.call(|windows| Ok(windows.excluded))
    }

    fn workspace(&self) -> Result<Rect, OverlayError> {
        let displays = self.call(|_| {
            screens()
                .map_err(|e| OverlayError::Backend(e.to_string()))?
                .into_iter()
                .map(appkit::Display::new)
                .collect::<ResultOf<Vec<_>>>()
        })?;
        let bounds = CoordinateMapper::new(displays.iter().map(|d| d.screen.info()).collect())
            .and_then(|m| m.bounds(None))
            .map_err(|e| OverlayError::Backend(e.to_string()))?;
        *self.displays.borrow_mut() = displays;
        Ok(bounds)
    }

    fn supports_transient_canvas(&self) -> bool {
        true
    }
    fn supports_pill_drag(&self) -> bool {
        true
    }
    fn supports_material(&self) -> bool {
        true
    }
    fn reduce_motion(&self) -> bool {
        self.call(|_| Ok(appkit::reduce_motion())).unwrap_or(false)
    }
    fn set_pill_cursor(&mut self, cursor: PillCursor) {
        let _ = self.call(move |windows| {
            windows.set_cursor(cursor);
            Ok(())
        });
    }
    fn supports_character(&self) -> bool {
        if let Some(available) = self.character.available.get() {
            return available;
        }
        let available = self
            .call(|windows| Ok(windows.character_available()))
            .unwrap_or(false);
        self.character.available.set(Some(available));
        available
    }
    fn set_character(&mut self, frame: jupie::CharacterFrame) {
        let indicator = frame.indicator.clone().filter(|_| frame.shown);
        if indicator.is_some() && indicator != self.character.indicator {
            cards_api::publish_indicator(indicator.clone());
        }
        self.character.indicator = indicator;
        let same = self.character.pending.is_none()
            && self
                .character
                .placed
                .as_ref()
                .is_some_and(|placed| placed.same_place(&frame));
        if !same {
            // Moves wait for the draw that moves the Pill surface with them.
            match &mut self.character.pending {
                Some(pending) => pending.merge(frame),
                None => self.character.pending = Some(frame),
            }
            return;
        }
        let _ = self.sender.send(Box::new(move |windows| {
            if let Some(windows) = windows {
                windows.character_scripts(frame);
            }
        }));
        appkit::post_wake();
    }
    fn pointer_position(&self) -> Result<Option<(i32, i32)>, OverlayError> {
        crate::desktop::macos::hud_pointer().map_err(|e| OverlayError::Backend(e.to_string()))
    }

    fn draw(
        &mut self,
        canvas: Option<&Pixmap>,
        pill: &Pixmap,
        workspace: Rect,
        pill_bounds: Rect,
    ) -> Result<(), OverlayError> {
        self.draw_update(DrawUpdate {
            canvas,
            pill,
            workspace,
            pill_bounds,
            panel: None,
            panel_dirty: false,
            pill_dirty: true,
            pill_damage: None,
            damage: None,
            dock_id: "",
            face: super::FaceKind::Pill,
            pill_input: None,
            panel_input: None,
        })
    }

    fn set_visible(&mut self, visible: bool) -> Result<(), OverlayError> {
        if self.character.hosting() {
            cards_api::publish_indicator(visible.then(|| self.character.indicator.clone()).flatten());
        }
        self.call(move |windows| windows.set_visible(visible))
    }

    fn set_editing(&mut self, editing: bool) -> Result<(), OverlayError> {
        self.call(move |windows| windows.set_editing(editing))
    }

    fn poll(&mut self) -> Result<Vec<UiInput>, OverlayError> {
        self.call(|windows| Ok(std::mem::take(&mut windows.events)))
    }
}
