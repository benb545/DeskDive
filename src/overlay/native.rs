//! Single owner for native windows. Present/hide/restore acknowledgements are
//! sent only after the platform call completes, including server round trips.

use crate::{
    desktop::InputSource,
    i18n::{I18nCatalog, MsgKey},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tiny_skia::Pixmap;
use tokio::sync::{broadcast, oneshot};

use super::{
    layout::PillPart,
    render::{PillLook, Renderer, state_label},
    *,
};

#[cfg(test)]
mod clock_tests;
#[cfg(test)]
mod tests;

mod animation;
use super::caption::{CaptionAddress, CaptionUpdate, Captions, Measure};
use crate::telemetry::history::HistorySteps;
pub(super) use animation::Animation;
pub(super) use animation::Cues;
use animation::{Canvas, FRAME, FeedbackInbox, MotionTrail, VisualReplay};

const LAYOUT_SETTLE: Duration = Duration::from_millis(250);
const SPEECH_EXPANSION: Duration = Duration::from_millis(160);
/// A stopped Pill ignores Start this long, so a double click on Stop
/// cannot stop and restart the session.
const START_ARM: Duration = Duration::from_millis(600);
/// A press on the Pill body becomes a drag past this many layout units.
const DRAG_SLOP: f32 = 4.;
/// Cross-fade between Pill states of the same size.
const PILL_FADE: Duration = Duration::from_millis(160);
/// Frame interval while the live caption moves: 60 frames a second.
const CAPTION_FRAME: Duration = Duration::from_nanos(16_666_667);

/// States whose Pill widens for heard speech or a notice. Editing has its own
/// width; a stopped Pill shows Start instead.
fn shows_notice(state: &PillState) -> bool {
    matches!(
        state,
        PillState::Ready | PillState::Listening | PillState::Running | PillState::Paused
    )
}

pub(super) use super::{DrawUpdate, Surfaces};

mod platform;
pub(super) use platform::*;
mod character;
mod chrome;
use super::panel::QuickPanel;
use crate::{
    config::{HudAnchor, HudPosition, HudStyle, SkinId},
    control::CommandOutcome,
    i18n::Locale,
    tray::TrayAvailability,
};
pub(super) use chrome::Chrome;

#[allow(dead_code)] // Each backend produces a subset of the portable input events.
pub(super) enum UiInput {
    Click(i32, i32, InputSource, Instant),
    RootClick {
        source: InputSource,
        local: (i32, i32),
        root: (i32, i32),
        time: u32,
        predates: bool,
    },
    // Global physical pointer coordinates, local panel coordinates.
    Press(i32, i32),
    Motion(i32, i32),
    Release(i32, i32),
    CancelDrag,
    Leave,
    PillClick(i32, i32),
    PanelClick(i32, i32),
    PanelHover(Option<(i32, i32)>),
    PanelDrag(i32, i32, bool),
    PanelScroll(i32),
    CardScroll(i32),
    TogglePanel,
    Text(String),
    Backspace,
    Enter,
    Escape,
    FocusLost,
    Redraw,
}

#[derive(Clone)]
pub(super) struct Events(broadcast::Sender<Result<OverlayEvent, String>>);

impl Default for Events {
    fn default() -> Self {
        Self(broadcast::channel(64).0)
    }
}

impl Events {
    pub(super) fn send(&self, event: OverlayEvent) {
        let _ = self.0.send(Ok(event));
    }

    pub(super) fn stream(&self) -> BoxStream<'static, ResultOf<OverlayEvent>> {
        Box::pin(futures::stream::unfold(
            self.0.subscribe(),
            |mut rx| async move {
                let item = match rx.recv().await {
                    Ok(value) => value.map_err(OverlayError::Backend),
                    Err(broadcast::error::RecvError::Closed) => return None,
                    Err(error) => Err(OverlayError::Backend(error.to_string())),
                };
                Some((item, rx))
            },
        ))
    }
}

enum Command {
    Replay(HistorySteps),
    CancelReplay,
    ClearTrusted(u64),
    Present(Scene, Option<HudContext>),
    Reserved(PresentationTicket, Scene, HudContext),
    Finish(Scene, HudContext),
    Wake,
    SkinReady,
    TogglePanel,
    Locale(Locale),
    Skin(SkinId),
    Anchor(HudAnchor),
    Style(HudStyle),
    Tray(TrayAvailability),
    Panel(Box<QuickPanel>),
    Outcome(CommandOutcome),
    #[allow(dead_code)]
    ForceHide,
    #[allow(dead_code)]
    ForceRestore,
    Hide,
    Restore,
}

type Reply = Box<dyn FnOnce(ResultOf<()>) + Send>;
type Request = (Command, Reply);

#[derive(Clone, Default)]
struct Shared {
    actions: PanelEvents,
    wake_pending: Arc<std::sync::atomic::AtomicBool>,
    slot: PresentationSlot,
    trusted: Arc<Mutex<Option<TrustedPresentation>>>,
    minimum_generation: Arc<AtomicU64>,
    feedback: Arc<Mutex<FeedbackInbox>>,
    trail: Arc<Mutex<MotionTrail>>,
    diagnostics: Arc<Mutex<Option<(f32, CaptureStrategy)>>>,
    character: Arc<Mutex<super::jupie::Inputs>>,
    indicator: Arc<Mutex<Option<super::jupie::Indicator>>>,
}

pub struct NativeOverlay {
    requests: Option<Arc<mpsc::Sender<Request>>>,
    shared: Shared,
    events: Events,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    supports_confirmation: bool,
    worker: Option<thread::JoinHandle<()>>,
}

fn closed() -> OverlayError {
    OverlayError::Unavailable("overlay thread".into())
}

impl NativeOverlay {
    pub fn new() -> ResultOf<Self> {
        Self::with_top_offset(DEFAULT_TOP_OFFSET)
    }

    pub fn with_top_offset(top_offset: u32) -> ResultOf<Self> {
        Self::with_options(HudOptions {
            top_offset,
            scale: None,
            ..Default::default()
        })
    }

    pub fn with_options(options: HudOptions) -> ResultOf<Self> {
        Self::start(Windows::new, options)
    }

    #[cfg(all(target_os = "linux", feature = "wayland"))]
    pub(super) fn with_wayland_options(options: HudOptions) -> ResultOf<Self> {
        Self::start(wayland::Windows::new, options)
    }

    fn trigger_waker(&self) {
        if let Some(waker) = &self.waker {
            waker();
        }
    }

    fn wake(&self) {
        if !self.shared.wake_pending.swap(true, Ordering::AcqRel) {
            self.notify(Command::Wake);
        }
    }

    fn notify(&self, command: Command) {
        if let Some(tx) = &self.requests {
            let _ = tx.send((command, Box::new(|_| {})));
            self.trigger_waker();
        }
    }

    fn start<S: Surfaces + 'static>(
        create: impl FnOnce() -> ResultOf<S> + Send + 'static,
        options: HudOptions,
    ) -> ResultOf<Self> {
        type Startup = (Option<Arc<dyn Fn() + Send + Sync>>, bool);
        let (ready, started) = mpsc::sync_channel::<ResultOf<Startup>>(1);
        let (tx, rx) = mpsc::channel::<Request>();
        let tx = Arc::new(tx);
        let weak = Arc::downgrade(&tx);
        let shared = Shared::default();
        let worker_state = shared.clone();
        let events = Events::default();
        let sink = events.clone();
        let worker = thread::Builder::new()
            .name("deskdive-overlay".into())
            .spawn(move || {
                let windows = match create() {
                    Ok(w) => w,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let waker = windows.waker();
                let supports_confirmation = windows.supports_confirmation();
                let wake_pending = worker_state.wake_pending.clone();
                let mut hud = Hud::with_options(windows, sink.clone(), options, worker_state);
                if let Err(e) = platform::install(&mut hud.windows, weak.clone(), waker.clone()) {
                    let _ = ready.send(Err(e));
                    return;
                }
                let wake_tx = weak.clone();
                let wake_os = waker.clone();
                hud.windows.set_wake(Arc::new(move || {
                    if !wake_pending.swap(true, Ordering::AcqRel)
                        && let Some(tx) = wake_tx.upgrade()
                    {
                        let _ = tx.send((Command::Wake, Box::new(|_| {})));
                        if let Some(w) = &wake_os {
                            w();
                        }
                    }
                }));
                hud.chrome
                    .start_loader(weak, hud.options.skin.clone(), waker.clone());
                if ready
                    .send(Ok((waker.clone(), supports_confirmation)))
                    .is_err()
                {
                    return;
                }
                let has_waker = waker.is_some();
                let mut waiting = Vec::<Reply>::new();
                loop {
                    let request = match rx.try_recv() {
                        Ok(req) => Ok(req),
                        Err(mpsc::TryRecvError::Disconnected) => {
                            Err(mpsc::RecvTimeoutError::Disconnected)
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            if has_waker {
                                if let Err(e) = hud.windows.wait(hud.wait_duration(Instant::now()))
                                {
                                    let _ = sink.0.send(Err(e.to_string()));
                                    break;
                                }
                                match rx.try_recv() {
                                    Ok(req) => Ok(req),
                                    Err(mpsc::TryRecvError::Empty) => {
                                        Err(mpsc::RecvTimeoutError::Timeout)
                                    }
                                    Err(mpsc::TryRecvError::Disconnected) => {
                                        Err(mpsc::RecvTimeoutError::Disconnected)
                                    }
                                }
                            } else {
                                match hud.wait_duration(Instant::now()) {
                                    Some(timeout) => rx.recv_timeout(timeout),
                                    None => {
                                        rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                                    }
                                }
                            }
                        }
                    };
                    if matches!(&request, Ok((Command::Wake, _))) {
                        hud.shared.wake_pending.store(false, Ordering::Release);
                    }
                    if matches!(request, Err(mpsc::RecvTimeoutError::Disconnected)) {
                        break;
                    }
                    // Resolve pending clicks against the scene the person saw,
                    // before swapping review IDs or hiding the surfaces.
                    if let Err(e) = hud.poll() {
                        let _ = sink.0.send(Err(e.to_string()));
                        break;
                    }
                    if let Ok((command, done)) = request {
                        // Standalone callers use present() as a readiness barrier.
                        // Keep polling Stop while replacement controls settle.
                        let standalone = matches!(&command, Command::Present(_, None));
                        let result = hud.request(command);
                        if standalone
                            && result.is_ok()
                            && hud.mapped
                            && !hud.layout_settled(Instant::now())
                        {
                            waiting.push(done);
                        } else {
                            done(result);
                        }
                    }
                    if !waiting.is_empty() && hud.layout_settled(Instant::now()) {
                        for done in waiting.drain(..) {
                            done(Ok(()));
                        }
                    }
                }
                let _ = hud.windows.set_editing(false);
            })
            .map_err(|e| OverlayError::Unavailable(e.to_string()))?;
        let (waker, supports_confirmation) = started.recv().map_err(|_| closed())??;
        Ok(Self {
            requests: Some(tx),
            shared,
            events,
            waker,
            supports_confirmation,
            worker: Some(worker),
        })
    }

    fn request(&self, command: Command) -> BoxFuture<'_, ResultOf<()>> {
        Box::pin(async move {
            let (done, ack) = oneshot::channel();
            self.requests
                .as_ref()
                .ok_or_else(closed)?
                .send((
                    command,
                    Box::new(move |result| {
                        let _ = done.send(result);
                    }),
                ))
                .map_err(|_| closed())?;
            self.trigger_waker();
            ack.await.map_err(|_| closed())?
        })
    }
}

impl Drop for NativeOverlay {
    fn drop(&mut self) {
        self.requests.take();
        self.trigger_waker();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Overlay for NativeOverlay {
    fn set_locale(&self, v: Locale) {
        self.notify(Command::Locale(v))
    }
    fn set_skin(&self, v: SkinId) {
        self.notify(Command::Skin(v))
    }
    fn set_hud_anchor(&self, v: HudAnchor) {
        self.notify(Command::Anchor(v))
    }
    fn set_hud_style(&self, v: HudStyle) {
        self.notify(Command::Style(v))
    }
    fn set_tray_availability(&self, v: TrayAvailability) {
        self.notify(Command::Tray(v))
    }
    fn set_quick_panel(&self, v: QuickPanel) {
        self.notify(Command::Panel(Box::new(v)))
    }
    fn set_companion_outcome(&self, v: CommandOutcome) {
        self.notify(Command::Outcome(v))
    }
    fn panel_actions(&self) -> BoxStream<'static, PanelAction> {
        self.shared.actions.stream()
    }
    fn presentation_slot(&self) -> &PresentationSlot {
        &self.shared.slot
    }

    fn active_trusted(&self) -> Option<TrustedPresentation> {
        self.shared.trusted.lock().unwrap().clone()
    }

    fn clear_trusted(&self, presentation_id: u64) -> BoxFuture<'_, ResultOf<()>> {
        self.request(Command::ClearTrusted(presentation_id))
    }

    fn supports_confirmation(&self) -> bool {
        self.supports_confirmation
    }

    fn is_visible_surface(&self) -> bool {
        true
    }

    fn toggle_quick_panel(&self) {
        self.notify(Command::TogglePanel);
    }

    fn present(&self, scene: Scene) -> BoxFuture<'_, ResultOf<()>> {
        self.request(Command::Present(scene, None))
    }

    fn present_reserved(
        &self,
        scene: Scene,
        context: HudContext,
        ticket: PresentationTicket,
    ) -> BoxFuture<'_, ResultOf<()>> {
        self.request(Command::Reserved(ticket, scene, context))
    }

    fn present_hud(&self, scene: Scene, context: HudContext) -> BoxFuture<'_, ResultOf<()>> {
        self.request(Command::Present(scene, Some(context)))
    }
    fn finish_hud(&self, scene: Scene, context: HudContext) -> BoxFuture<'_, ResultOf<()>> {
        self.request(Command::Finish(scene, context))
    }
    fn invalidate_feedback(&self, generation_id: u64) {
        // Do not wait for a busy inbox or the native presentation thread.
        self.shared
            .minimum_generation
            .fetch_max(generation_id.saturating_add(1), Ordering::Release);
        self.wake();
    }
    fn feedback(&self, cue: HudCue) {
        if cue.generation_id < self.shared.minimum_generation.load(Ordering::Acquire) {
            return;
        }
        if let HudCueKind::Pointer { at } = cue.kind {
            let Ok(mut trail) = self.shared.trail.try_lock() else {
                return;
            };
            trail.push(&cue, at);
            if !trail.has_samples() {
                return;
            }
        } else if matches!(&cue.kind, HudCueKind::Partial(text) if text.trim().is_empty())
            || matches!(&cue.kind, HudCueKind::Caption(update) if update.is_final)
            || matches!(cue.kind, HudCueKind::CaptionCleared)
        {
            // A retraction, a final transcript or a cleared caption has no
            // later sample to repair a missed update. Keep it ordered by the
            // same generation and sequence as the transcript.
            self.shared.feedback.lock().unwrap().push(cue);
        } else if let Ok(mut inbox) = self.shared.feedback.try_lock() {
            inbox.push(cue);
        } else {
            return;
        }
        self.wake();
    }
    fn set_motion_trail(&self, enabled: bool) {
        self.shared.trail.lock().unwrap().enable(enabled);
        self.wake();
    }
    fn set_voice_level(&self, level: f32) {
        let level = if level.is_finite() { level.clamp(0., 1.) } else { 0. };
        let mut inputs = self.shared.character.lock().unwrap();
        let quiet = level == 0. && inputs.level != 0.;
        if !inputs.active || (!quiet && (inputs.level - level).abs() < 0.01) {
            inputs.level = level;
            return;
        }
        inputs.level = level;
        inputs.changed = true;
        drop(inputs);
        self.wake();
    }
    fn reply_shown(&self, chars: usize) {
        let mut inputs = self.shared.character.lock().unwrap();
        if !inputs.active || chars == 0 {
            return;
        }
        inputs.reply += chars;
        inputs.reply_at = Some(Instant::now());
        inputs.changed = true;
        drop(inputs);
        self.wake();
    }
    fn indicator(&self) -> Option<super::jupie::Indicator> {
        self.shared.indicator.lock().unwrap().clone()
    }
    fn start_visual_replay(&self, steps: HistorySteps) -> BoxFuture<'_, ResultOf<()>> {
        self.request(Command::Replay(steps))
    }
    fn cancel_visual_replay(&self) {
        if let Some(tx) = &self.requests {
            let _ = tx.send((Command::CancelReplay, Box::new(|_| {})));
            self.trigger_waker();
        }
    }
    fn hud_diagnostics(&self) -> Option<(f32, CaptureStrategy)> {
        *self.shared.diagnostics.lock().unwrap()
    }
    fn events(&self) -> BoxStream<'static, ResultOf<OverlayEvent>> {
        self.events.stream()
    }
    fn hide_for_capture(&self) -> BoxFuture<'_, ResultOf<()>> {
        self.request(Command::Hide)
    }
    fn restore_after_capture(&self) -> BoxFuture<'_, ResultOf<()>> {
        self.request(Command::Restore)
    }
}

struct PriorStop {
    local: Rect,
    screen: Rect,
    expires: Instant,
    presented_at: Option<u32>,
    replaced_at: Option<u32>,
    drained: bool,
}

/// A press on the Pill body that may still become a drag.
struct PillDrag {
    /// Global pointer position at the press.
    start: (i32, i32),
    /// Pill origin at the press.
    origin: (i32, i32),
    moved: bool,
    /// The press passed every click check, so a release in place is a tap.
    tap: bool,
}

#[derive(Default)]
struct PillPointer {
    /// Last global pointer position over the Pill.
    at: Option<(i32, i32)>,
    hover: Option<PillPart>,
    pressed: Option<PillPart>,
    drag: Option<PillDrag>,
}

type PillKey = (
    std::mem::Discriminant<PillState>,
    Option<HudPhase>,
    PillLookKey,
);
type PillLookKey = (bool, bool, bool);

struct Hud<S> {
    chrome: Chrome,
    windows: S,
    events: Events,
    renderer: Renderer,
    scene: Option<Scene>,
    workspace: Rect,
    dock_id: String,
    layout: Option<PillLayout>,
    hidden: usize,
    mapped: bool,
    pending_remap: bool,
    displayed: Option<layout::InteractiveLayout>,
    prior_stops: Vec<PriorStop>,
    confirm_armed_at: Option<Instant>,
    pill_presented_time: Option<u32>,
    pill_presented_instant: Option<Instant>,
    confirm_presented_time: Option<u32>,
    desired_editing: bool,
    focused_editing: bool,
    // Local draft only. The accepted command lives in context.
    command: String,
    shared: Shared,
    context: HudContext,
    animation: Animation,
    expanding_since: Option<Instant>,
    replay: Option<VisualReplay>,
    fading: bool,
    canvas: Option<Canvas>,
    canvas_presentation: HudPresentation,
    replay_visible: bool,
    pill: Option<Pixmap>,
    next_frame: Instant,
    transient: bool,
    live: bool,
    retired: bool,
    deferred: bool,
    captures: Vec<bool>,
    countdown: Option<String>,
    expired_presentation: Option<u64>,
    last_panel_gen: Option<u64>,
    options: HudOptions,
    pointer: PillPointer,
    cursor: PillCursor,
    /// The last command failed. A paused Pill shows the error.
    failed: bool,
    start_armed_at: Option<Instant>,
    pill_key: Option<PillKey>,
    fade: Option<(Pixmap, Instant)>,
    /// The live caption of the utterance being heard.
    captions: Captions,
    /// The caption moved in the last frame: draw the next one at this time.
    caption_frame: Option<Instant>,
    /// The Jupie face (`HudStyle::Jupie`).
    character: character::CharacterState,
}

impl<S: Surfaces> Hud<S> {
    #[cfg(test)]
    fn new(windows: S, events: Events) -> Self {
        Self::with_top_offset(windows, events, DEFAULT_TOP_OFFSET)
    }

    #[cfg(test)]
    fn with_top_offset(windows: S, events: Events, top_offset: u32) -> Self {
        Self::with_options(
            windows,
            events,
            HudOptions {
                top_offset,
                style: HudStyle::Pill,
                scale: None,
                ..Default::default()
            },
            Shared::default(),
        )
    }

    fn with_options(windows: S, events: Events, options: HudOptions, shared: Shared) -> Self {
        Self {
            chrome: Chrome::default(),
            windows,
            events,
            renderer: Renderer::new(),
            scene: None,
            workspace: Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            dock_id: String::new(),
            layout: None,
            hidden: 0,
            mapped: false,
            pending_remap: false,
            displayed: None,
            prior_stops: Vec::new(),
            confirm_armed_at: None,
            pill_presented_time: None,
            pill_presented_instant: None,
            confirm_presented_time: None,
            desired_editing: false,
            focused_editing: false,
            command: String::new(),
            countdown: None,
            expired_presentation: None,
            last_panel_gen: Some(0),
            options,
            shared,
            context: HudContext::default(),
            animation: Animation::default(),
            expanding_since: None,
            replay: None,
            fading: false,
            canvas: None,
            canvas_presentation: HudPresentation::None,
            replay_visible: false,
            pill: None,
            next_frame: Instant::now(),
            transient: false,
            live: false,
            retired: false,
            deferred: false,
            captures: vec![],
            pointer: PillPointer::default(),
            cursor: PillCursor::Arrow,
            failed: false,
            start_armed_at: None,
            pill_key: None,
            fade: None,
            captions: Captions::default(),
            caption_frame: None,
            character: Default::default(),
        }
    }

    fn present_context(&mut self, scene: Scene, context: Option<HudContext>) -> ResultOf<()> {
        let live = context.is_some();
        let context = context.unwrap_or_default();
        if matches!(context.presentation, HudPresentation::Trusted(_))
            && !self.windows.supports_confirmation()
        {
            return Err(OverlayError::Unavailable(
                I18nCatalog::new(self.options.locale)
                    .text(MsgKey::CheckUnavailable)
                    .into(),
            ));
        }
        let reset = !live || !self.live || self.context.generation_id != context.generation_id;
        self.live = live;
        self.retired = false;
        self.accept_pending(context.generation_id);
        if reset {
            // A caption held from the last turn makes way for the next one.
            self.with_captions(|c, now, measure| c.clear(now, measure));
        }
        if reset || self.scene.as_ref().is_none_or(|old| old.pill != scene.pill) {
            self.animation = Animation::default();
            if matches!(scene.pill, PillState::Running | PillState::Listening) {
                self.chrome.motion.done = None;
                self.failed = false;
            }
            let running = live && scene.pill == PillState::Running;
            self.shared
                .trail
                .lock()
                .unwrap()
                .reset(running.then_some(context.generation_id));
        }
        let exclusive = !matches!(context.presentation, HudPresentation::None);
        if exclusive {
            self.animation.partial.clear();
        }
        if exclusive
            || !matches!(
                scene.pill,
                PillState::Ready | PillState::Listening | PillState::Paused
            )
        {
            self.replay = None;
        }
        self.context = context;
        if let Err(error) = self.present(scene, true) {
            if exclusive {
                // Discard the retained frame before releasing the ticket. A
                // partial map or a failed layout acknowledgement may already
                // have exposed pixels, even though the request failed.
                self.scene = None;
                self.context = HudContext::default();
                self.layout = None;
                self.displayed = None;
                self.deferred = false;
                self.desired_editing = false;
                self.set_mapped(false)?;
            }
            return Err(error);
        }
        *self.shared.trusted.lock().unwrap() = match &self.context.presentation {
            HudPresentation::Trusted(card) => Some(card.clone()),
            _ => None,
        };
        Ok(())
    }

    fn request(&mut self, command: Command) -> ResultOf<()> {
        match command {
            Command::Wake => Ok(()),
            Command::SkinReady => {
                if self.chrome.loaded() {
                    self.redraw_chrome()?;
                }
                Ok(())
            }
            Command::TogglePanel => {
                if self.scene.is_none() {
                    self.present_ready()?;
                }
                let can_open = self
                    .scene
                    .as_ref()
                    .is_some_and(|s| Chrome::allows_panel(&s.pill, &self.context.presentation));
                if can_open {
                    self.chrome.toggle(&self.options.skin);
                    self.redraw_chrome()?;
                }
                Ok(())
            }
            Command::Locale(v) => {
                if self.options.locale == v {
                    return Ok(());
                }
                self.options.locale = v;
                self.relayout()
            }
            Command::Skin(v) => {
                self.options.skin = v.clone();
                self.chrome.select(v);
                self.redraw_chrome()
            }
            Command::Style(v) => {
                self.chrome.remember_style(self.options.style);
                self.options.style = v;
                self.relayout()
            }
            Command::Anchor(v) => {
                self.options.anchor = v;
                self.relayout()
            }
            Command::Tray(v) => {
                if self.chrome.tray == v {
                    return Ok(());
                }
                self.chrome.tray = v;
                self.relayout()
            }
            Command::Panel(v) => {
                let mute_changed = self.chrome.model.settings.muted != v.settings.muted;
                if self.chrome.model == *v {
                    return Ok(());
                }
                let rec_changed = self.chrome.model.recording != v.recording;
                let rec_active_changed =
                    self.chrome.model.recording.is_active() != v.recording.is_active();
                if mute_changed {
                    self.accept_pending(self.context.generation_id);
                    self.animation.partial.clear();
                    self.captions.reset();
                }
                self.chrome.model = *v;
                self.chrome.invalidate();
                if rec_active_changed {
                    // present() already paints and acknowledges this layout in one frame.
                    return self.relayout();
                }
                if rec_changed && let Some(layout) = &mut self.layout {
                    layout.update_recording(&self.chrome.model.recording);
                }
                if self.chrome.open || mute_changed || rec_changed {
                    self.redraw_chrome()?;
                }
                Ok(())
            }
            Command::Outcome(v) => {
                self.chrome.motion.done = v.is_success().then(Instant::now);
                let failed = v == CommandOutcome::Failed;
                let changed = failed != self.failed;
                self.failed = failed;
                if self.chrome.compact || changed {
                    self.redraw_chrome()?;
                }
                Ok(())
            }
            Command::Replay(steps) => {
                if !self.windows.supports_transient_canvas()
                    || self.context.presentation != HudPresentation::None
                    || self.scene.as_ref().is_some_and(|s| {
                        !matches!(
                            s.pill,
                            PillState::Ready | PillState::Listening | PillState::Paused
                        )
                    })
                {
                    return Err(OverlayError::Unavailable(
                        I18nCatalog::new(self.options.locale)
                            .text(if self.windows.supports_transient_canvas() {
                                MsgKey::PanelReplayBusy
                            } else {
                                MsgKey::ActivityReplayUnavailable
                            })
                            .into(),
                    ));
                }
                if self.scene.is_none() {
                    self.live = true;
                    self.present(
                        Scene {
                            revision: 0,
                            bounds: self.windows.workspace()?,
                            shapes: vec![],
                            pill: PillState::Ready,
                        },
                        true,
                    )?;
                }
                let replay = VisualReplay::new(
                    steps,
                    &self.renderer.displays,
                    self.workspace,
                    Instant::now(),
                )
                .ok_or_else(|| {
                    OverlayError::Unavailable(
                        I18nCatalog::new(self.options.locale)
                            .text(MsgKey::ActivityReplayUnavailable)
                            .into(),
                    )
                })?;
                self.replay = Some(replay);
                self.redraw_replay()
            }
            Command::CancelReplay => {
                if self.replay.take().is_some() {
                    self.redraw_replay()?;
                }
                Ok(())
            }
            Command::ClearTrusted(id) => {
                if let HudPresentation::Trusted(card) = &self.context.presentation
                    && card.presentation_id() == id
                {
                    let was_agent = matches!(card, TrustedPresentation::AgentPermission { .. });
                    self.context.presentation = HudPresentation::None;
                    *self.shared.trusted.lock().unwrap() = None;
                    self.shared.slot.dismiss(None);
                    if let Some(mut scene) = self.scene.clone() {
                        if matches!(scene.pill, PillState::Reviewing(_)) || was_agent {
                            scene.pill = PillState::Ready;
                        }
                        self.present(scene, true)?;
                    }
                }
                Ok(())
            }
            Command::Reserved(ticket, scene, context) => {
                let slot = self.shared.slot.clone();
                slot.commit(ticket, || self.present_context(scene, Some(context)))
            }
            Command::Present(scene, context) => {
                self.present_context(scene, context)?;
                self.shared.slot.dismiss(None);
                Ok(())
            }
            Command::Finish(scene, context) => {
                self.retired = false;
                self.replay = None;
                self.accept_pending(self.context.generation_id);
                self.animation.finish_turn();
                self.shared
                    .feedback
                    .lock()
                    .unwrap()
                    .drain(context.generation_id);
                self.context = context;
                self.present(scene, true)?;
                *self.shared.trusted.lock().unwrap() = None;
                self.shared.slot.dismiss(None);
                Ok(())
            }
            Command::Hide => {
                let strategy = self.windows.capture_strategy()?;
                self.record_strategy(strategy);
                let hide = strategy == CaptureStrategy::Hide;
                self.captures.push(hide);
                if hide {
                    self.hide()?;
                }
                Ok(())
            }
            Command::Restore => {
                if self
                    .captures
                    .pop()
                    .unwrap_or(self.deferred || self.pending_remap || self.hidden > 0)
                {
                    self.restore()?;
                }
                Ok(())
            }
            Command::ForceHide => {
                self.record_strategy(CaptureStrategy::Hide);
                self.hide()
            }
            Command::ForceRestore => self.restore(),
        }
    }

    fn redraw_replay(&mut self) -> ResultOf<()> {
        if self.hidden > 0 {
            self.deferred = true;
            return Ok(());
        }
        self.paint(Instant::now(), false, false)
    }

    fn record_strategy(&self, strategy: CaptureStrategy) {
        if let Some(layout) = &self.layout {
            *self.shared.diagnostics.lock().unwrap() = Some((layout.scale, strategy));
        }
    }

    fn set_mapped(&mut self, visible: bool) -> ResultOf<()> {
        if self.mapped != visible || self.pending_remap {
            // Either transition can leave just one surface visible.
            self.mapped = false;
            self.pending_remap = true;
            self.windows.set_visible(visible)?;
            self.mapped = visible;
            self.pending_remap = false;
        }
        Ok(())
    }

    fn set_focus(&mut self, editing: bool) -> ResultOf<()> {
        if self.focused_editing != editing {
            self.windows.set_editing(editing)?;
            self.focused_editing = editing;
        }
        Ok(())
    }

    fn hide(&mut self) -> ResultOf<()> {
        // Pointer input is dropped while hidden, so a release could be lost:
        // end the drag here, keeping where the Pill was dropped.
        self.end_drag();
        if self.hidden == 0 && (self.mapped || self.pending_remap) {
            self.set_focus(false)?;
            self.set_mapped(false)?;
        }
        self.hidden += 1;
        Ok(())
    }

    fn layout_settled(&self, now: Instant) -> bool {
        self.confirm_ready(now) && self.prior_stops.iter().all(|p| now >= p.expires)
    }

    fn confirm_ready(&self, now: Instant) -> bool {
        self.confirm_armed_at.is_none_or(|until| now >= until)
    }

    /// Commit only what the user can see. Hidden or failed frames cannot
    /// move the input barrier or grant keyboard focus.
    fn acknowledge_layout(&mut self) -> ResultOf<()> {
        if self.hidden != 0 || !self.mapped || self.pending_remap || self.deferred {
            return Ok(());
        }
        let next = self
            .layout
            .as_ref()
            .unwrap()
            .interactive(&self.scene.as_ref().unwrap().pill);
        if self.displayed != Some(next) {
            let old_presented_at = self.pill_presented_time;
            self.pill_presented_time = self.windows.presentation_time()?;
            let now = Instant::now();
            self.pill_presented_instant = Some(now);
            let until = now + LAYOUT_SETTLE;
            if self
                .scene
                .as_ref()
                .is_some_and(|s| s.pill == PillState::Terminated)
                && self
                    .displayed
                    .is_none_or(|old| old.resume() != next.resume())
            {
                self.start_armed_at = Some(now + START_ARM);
            }
            if let Some((local, screen)) = self.displayed.and_then(|old| old.stop) {
                if self.prior_stops.len() == 8 {
                    self.prior_stops.remove(0);
                }
                self.prior_stops.push(PriorStop {
                    local,
                    screen,
                    // A growing Pill changes local coordinates only. Fresh
                    // presses on its body must not hit an old local Stop.
                    expires: if next.stop.is_some_and(|(_, target)| target == screen) {
                        now
                    } else {
                        until
                    },
                    presented_at: old_presented_at,
                    replaced_at: self.pill_presented_time,
                    drained: false,
                });
            }
            if next.confirm.is_none() && next.permission_id.is_none() {
                self.confirm_armed_at = None;
                self.confirm_presented_time = None;
            } else if self.displayed.is_none_or(|old| {
                old.confirm != next.confirm
                    || old.review != next.review
                    || next.permission_id.is_some()
            }) {
                self.confirm_armed_at = Some(until);
                self.confirm_presented_time = self.pill_presented_time;
            }
            self.displayed = Some(next);
        }
        self.set_focus(self.desired_editing)
    }

    fn restore(&mut self) -> ResultOf<()> {
        self.hidden = self.hidden.saturating_sub(1);
        if self.hidden != 0 || self.scene.is_none() {
            return Ok(());
        }
        // Expire transient marks against the current clock while still
        // unmapped. Canvas::update repairs only the affected regions.
        let now = Instant::now();
        let full = self.deferred;
        let retired = self.retire_cues();
        let changed = self.live && !self.retired && self.accept_pending(self.context.generation_id);
        self.pending_remap |= !self.mapped;
        let due = self.chrome.motion.next.is_some_and(|at| now >= at)
            || self.caption_frame.is_some()
            || self.captions.next_event().is_some_and(|at| now >= at);
        if full
            || changed
            || self.animation.active()
            || self.replay.is_some()
            || self.fading
            || retired
            || due
        {
            self.deferred = true;
            self.paint(now, full || changed || retired || due, full)?;
        }
        self.deferred = false;
        self.set_mapped(true)?;
        self.acknowledge_layout()
    }

    fn accept_pending(&mut self, generation: u64) -> bool {
        let pending = self.shared.feedback.lock().unwrap().drain(generation);
        let Some(scene) = &self.scene else {
            return false;
        };
        let pill = scene.pill.clone();
        let mut repaint = false;
        for mut cue in pending {
            // A notice widens a narrow Pill, animated.
            let narrow = self.animation.notice().is_none() && !self.chrome.compact;
            let open = !self.chrome.model.settings.muted
                && self.context.presentation == HudPresentation::None;
            let listening = open && pill == PillState::Listening;
            // The final transcript may arrive after work started; it still
            // belongs to this utterance, even when none of its interims got
            // in (a busy inbox drops them and keeps only a frame's newest).
            let showing = open && shows_notice(&pill);
            let (paint, widen) = match &mut cue.kind {
                HudCueKind::Partial(text) => {
                    if !listening {
                        continue;
                    }
                    if text.contains(char::is_control) || text.trim() != text {
                        *text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    }
                    if *text == self.animation.partial {
                        continue;
                    }
                    // Older callers hand over the command heard after the
                    // wake word, then retract it when the utterance ends.
                    if text.is_empty() {
                        self.with_captions(|c, now, measure| c.end(now, measure));
                    } else {
                        let update = CaptionUpdate {
                            stable_words: text.split(' ').count().saturating_sub(1),
                            text: text.clone(),
                            address: CaptionAddress::Addressed,
                            is_final: false,
                        };
                        self.caption(update);
                    }
                    (true, false)
                }
                HudCueKind::Caption(update) => {
                    if !(listening || showing && update.is_final) {
                        continue;
                    }
                    // The companion only shows that a command is being heard.
                    self.animation.partial = match update.address {
                        CaptionAddress::Unaddressed => String::new(),
                        _ if update.is_final => String::new(),
                        _ => update.text.split_whitespace().collect::<Vec<_>>().join(" "),
                    };
                    self.caption(std::mem::take(update));
                    repaint = true;
                    continue;
                }
                HudCueKind::CaptionCleared => {
                    self.animation.partial.clear();
                    self.with_captions(|c, now, measure| c.clear(now, measure));
                    repaint = true;
                    continue;
                }
                HudCueKind::Notice(_) => (true, shows_notice(&pill)),
                HudCueKind::Phase(_) | HudCueKind::ActionFinished => (true, false),
                _ => (false, false),
            };
            if widen && narrow {
                let now = Instant::now();
                self.expanding_since = Some(now);
                self.next_frame = now + FRAME;
            }
            repaint |= paint;
            self.animation
                .accept(&pill, cue, self.windows.supports_partial_canvas_updates());
        }
        repaint
    }

    /// Run `f` on the caption with the current row metrics and a way to
    /// measure words. Nothing happens before the first layout.
    fn with_captions<R>(
        &mut self,
        f: impl FnOnce(&mut Captions, Instant, &mut Measure<'_>) -> R,
    ) -> Option<R> {
        let layout = self.layout.as_ref()?;
        let metrics = self.renderer.caption_metrics(layout);
        self.captions.set_metrics(metrics);
        let renderer = &mut self.renderer;
        let mut measure = |text: &str| renderer.caption_width(text, metrics.scale);
        Some(f(&mut self.captions, Instant::now(), &mut measure))
    }

    fn caption(&mut self, update: CaptionUpdate) {
        if self.chrome.compact {
            return;
        }
        if !self.captions.active() {
            // Read once per utterance: it needs the main thread on macOS.
            self.captions.reduce_motion = self.windows.reduce_motion();
        }
        self.with_captions(|c, now, measure| c.update(now, update, measure));
        // Draw the first frame of the change at once.
        self.caption_frame = Some(Instant::now());
    }

    fn layout(&mut self, scene: &Scene) -> ResultOf<PillLayout> {
        let mut displays = self.windows.displays()?;
        for m in &mut displays {
            m.scale_factor = match self.options.scale {
                Some(s) if s.is_finite() => s as f64,
                _ => self.windows.ui_scale(m)? as f64,
            };
        }
        displays
            .sort_by(|a, b| (a.bounds.x, a.bounds.y, &a.id).cmp(&(b.bounds.x, b.bounds.y, &b.id)));
        if displays != self.renderer.displays {
            self.replay = None;
            self.canvas = None;
        }
        // A dragged Pill stays on its display while that display exists.
        let chosen = self
            .options
            .position
            .as_ref()
            .and_then(|p| displays.iter().find(|d| d.id == p.monitor))
            .or_else(|| {
                self.options
                    .monitor_id
                    .as_deref()
                    .and_then(|id| displays.iter().find(|d| d.id == id))
            })
            .or_else(|| displays.iter().find(|d| d.primary))
            .or_else(|| displays.first())
            .cloned()
            .unwrap_or(crate::desktop::MonitorInfo {
                id: String::new(),
                bounds: self.workspace,
                scale_factor: 1.0,
                primary: true,
                work_area: None,
            });
        self.dock_id = chosen.id.clone();
        let dock = chosen
            .work_area
            .and_then(|work| layout::intersection(chosen.bounds, work))
            .unwrap_or(chosen.bounds);
        let mut options = self.options.clone();
        options.scale = Some(chosen.scale_factor as f32);
        self.renderer.displays = displays;
        Ok(PillLayout::layout(
            scene,
            dock,
            options,
            &self.context.presentation,
            &mut self.renderer.fonts,
            self.windows.supports_confirmation(),
        ))
    }

    fn present(&mut self, scene: Scene, authoritative: bool) -> ResultOf<()> {
        let workspace = self.windows.workspace()?;
        let mut layout = self.layout(&scene)?;
        self.chrome.configure(
            &scene.pill,
            &self.context.presentation,
            self.live,
            &self.options,
            &mut layout,
        );
        self.configure_jupie(&scene.pill, &mut layout);
        if self.canvas_presentation == self.context.presentation
            && let Some(previous) = self.layout.as_ref().and_then(|l| l.card.as_ref())
            && let Some(card) = &mut layout.card
        {
            card.scroll = previous.scroll.min(card.overflow);
        }
        let transient = self.windows.supports_transient_canvas();

        let full = self.canvas.is_none()
            || workspace != self.workspace
            || self.canvas_presentation != self.context.presentation
            || self
                .layout
                .as_ref()
                .is_none_or(|old| old.scale != layout.scale || old.locale != layout.locale)
            || transient != self.transient
            || self.scene.as_ref().is_none_or(|old| {
                (!scene.shapes.is_empty() && old.bounds != scene.bounds)
                    || matches!(old.pill, PillState::Reviewing(_))
                        != matches!(scene.pill, PillState::Reviewing(_))
                    || old.shapes != scene.shapes
            });
        if full {
            self.replay_visible = false;
            self.canvas = Some(Canvas::new(self.renderer.annotations(
                &scene,
                workspace,
                &self.context.presentation,
                layout.scale,
            )?));
            self.canvas_presentation = self.context.presentation.clone();
        }
        if authoritative {
            self.desired_editing = scene.pill == PillState::Editing;
            if !self.desired_editing {
                self.command.clear();
            }
        }
        let now = Instant::now();
        self.countdown = scene.pill.countdown(now);
        self.transient = transient;
        self.workspace = workspace;
        self.layout = Some(layout);
        self.scene = Some(scene);
        self.next_frame = now + FRAME;
        let upload_canvas = full || self.deferred || self.windows.take_canvas_reset();
        // The retained pixels may already differ from the server's copy.
        // Clear this flag only once the entire presentation has succeeded.
        self.deferred = true;
        if self.hidden == 0 {
            self.pending_remap |= !self.mapped;
            self.paint(now, true, upload_canvas)?;
            self.deferred = false;
            self.set_mapped(true)?;
            self.acknowledge_layout()?;
        }
        Ok(())
    }

    fn retire_cues(&mut self) -> bool {
        let minimum = self.shared.minimum_generation.load(Ordering::Acquire);
        if !self.live || self.retired || self.context.generation_id >= minimum {
            return false;
        }
        self.retired = true;
        self.shared.feedback.lock().unwrap().drain(minimum);
        self.shared.trail.lock().unwrap().reset(None);
        self.animation = Animation::default();
        self.with_captions(|c, now, measure| c.clear(now, measure));
        self.context.command = None;
        self.context.presentation = HudPresentation::None;
        true
    }

    fn paint(&mut self, now: Instant, repaint: bool, full: bool) -> ResultOf<()> {
        let retired = self.retire_cues();
        let expired = self.animation.expire_phase(now);
        if expired && self.chrome.compact {
            self.chrome.motion.request_frame(now);
        }
        let repaint = retired || (expired && !self.chrome.compact) || repaint;
        let scene = self.scene.as_ref().unwrap();
        let state = &scene.pill;
        let layout = self.layout.as_ref().unwrap();
        // A generation can retire between presentations, including while hidden.
        // Remove the pinned pixels from the retained base before uploading again.
        let clear_preview = self.retired && self.canvas_presentation != HudPresentation::None;
        if clear_preview {
            self.canvas = Some(Canvas::new(self.renderer.annotations(
                scene,
                self.workspace,
                &HudPresentation::None,
                layout.scale,
            )?));
            self.canvas_presentation = HudPresentation::None;
        }
        let full = full || clear_preview;
        let compact = self.chrome.compact;
        if compact && repaint {
            self.pill = Some(self.chrome.draw(
                self.layout.as_mut().unwrap(),
                &self.options,
                state,
                &self.animation,
                now,
                &mut self.renderer.fonts,
            )?);
        }
        let layout = self.layout.as_mut().unwrap();
        if self.animation.notice().is_none() || compact {
            self.expanding_since = None;
        }
        // A caption shows over the status label of a Pill that can widen. It
        // may outlive Listening: the final words stay while work starts.
        let captioned = !compact
            && shows_notice(state)
            && !self.chrome.model.settings.muted
            && self.context.presentation == HudPresentation::None
            && layout.card.is_none();
        if !captioned {
            self.captions.reset();
            self.caption_frame = None;
        }
        let mut jupie_dirty = false;
        if layout.jupie.is_some() {
            jupie_dirty = self.paint_jupie(now, repaint)?;
        } else if repaint && !compact {
            layout.muted = self.chrome.model.settings.muted;
            let caption = if self.captions.active() {
                let metrics = self.renderer.caption_metrics(layout);
                self.captions.set_metrics(metrics);
                let renderer = &mut self.renderer;
                let mut measure = |text: &str| renderer.caption_width(text, metrics.scale);
                let frame = self.captions.frame(now, &mut measure);
                // A frame drawn once nothing moves shows the caption at rest:
                // the last one until the next word or the time to leave.
                self.caption_frame = self.captions.animating(now).then_some(now + CAPTION_FRAME);
                frame
            } else {
                self.caption_frame = None;
                None
            };
            // A notice widens the pill like a caption does. Without one the
            // width stays the state's own.
            let wide = shows_notice(state);
            let notice = wide.then(|| self.animation.notice()).flatten();
            if wide && layout.card.is_none() {
                let fraction = if notice.is_none() {
                    0.
                } else if let Some(start) = self.expanding_since {
                    let t = now.saturating_duration_since(start).as_secs_f32()
                        / SPEECH_EXPANSION.as_secs_f32();
                    1. - (1. - t.min(1.)).powi(2)
                } else {
                    1.
                };
                // A notice grows only as far as it needs; a caption to the cap.
                let want = notice.map_or(0, |text| {
                    let error = self.failed && *state == PillState::Paused;
                    let key = state_label(state, self.animation.phase(), error, layout.muted);
                    let label = I18nCatalog::new(layout.locale).text(key);
                    layout.notice_width(&mut self.renderer.fonts, label, text)
                });
                let growing = layout.widen_to(want, fraction);
                if let Some(frame) = &caption {
                    // The caption needs at least the notice's width.
                    let width = layout.caption_width(frame.width);
                    if width > layout.bounds.width {
                        layout.widen_to(width, 1.);
                    }
                } else if !growing {
                    self.expanding_since = None;
                }
            }
            let material = self.windows.supports_material();
            self.chrome.set_material(material);
            self.chrome.ensure_panel_view(
                layout,
                &self.options,
                state,
                &mut self.renderer.fonts,
            )?;
            // Heard speech is drawn as the caption.
            let text = match state {
                PillState::Editing => self.command.as_str(),
                _ => "",
            };
            if let Some((x, y)) = self.pointer.at {
                // The layout may have changed under a still pointer.
                self.pointer.hover = layout.part_at(state, x - layout.bounds.x, y - layout.bounds.y);
            }
            let phase = self.animation.phase();
            let disabled = *state == PillState::Running && phase.is_some_and(HudPhase::disables_pill);
            let look = PillLook {
                hover: self.pointer.hover.filter(|_| !disabled || self.pointer.hover == Some(PillPart::Stop)),
                pressed: self.pointer.pressed,
                disabled,
                error: self.failed && *state == PillState::Paused,
                lifted: self.pointer.drag.as_ref().is_some_and(|d| d.moved),
                material,
            };
            let fresh = self.renderer.pill_frame(
                state,
                layout,
                text,
                phase,
                notice,
                look,
                caption.as_ref(),
            )?;
            let key = (
                std::mem::discriminant(state),
                phase.filter(|_| *state == PillState::Running),
                (look.disabled, look.error, layout.muted),
            );
            // Native material backends animate: cross-fade a state change.
            if material
                && self.pill_key.is_some_and(|old| old != key)
                && let Some(old) = &self.pill
                && (old.width(), old.height()) == (fresh.width(), fresh.height())
            {
                self.fade = Some((old.clone(), now));
            }
            self.pill_key = Some(key);
            self.pill = Some(match self.fade.take() {
                Some((old, start))
                    if (old.width(), old.height()) == (fresh.width(), fresh.height())
                        && now.saturating_duration_since(start) < PILL_FADE =>
                {
                    let t = now.saturating_duration_since(start).as_secs_f32()
                        / PILL_FADE.as_secs_f32();
                    let eased = 1. - (1. - t).powi(3);
                    let blended = blend(&old, &fresh, eased);
                    self.fade = Some((old, start));
                    blended
                }
                _ => fresh,
            });
        }
        // The Jupie face painted through &mut self: borrow again.
        let scene = self.scene.as_ref().unwrap();
        let state = &scene.pill;
        let layout = self.layout.as_ref().unwrap();
        let partial = self.windows.supports_partial_canvas_updates();
        let mut cues = self.animation.cues(now, partial);
        if !self.live
            || !self.transient
            || matches!(state, PillState::Reviewing(_))
            || self.context.presentation != HudPresentation::None
        {
            cues = Cues::default();
        } else if !self.retired {
            self.shared.trail.lock().unwrap().paint(now, &mut cues);
        }
        self.fading = !cues.trail.is_empty();
        if let Some(replay) = &self.replay
            && (!self.transient || !replay.paint(now, &mut cues))
        {
            self.replay = None;
        }
        let transition = self.replay_visible != self.replay.is_some();
        if transition {
            self.replay_visible = self.replay.is_some();
            let base = if self.replay_visible {
                Pixmap::new(self.workspace.width, self.workspace.height).unwrap()
            } else {
                self.renderer.annotations(
                    scene,
                    self.workspace,
                    &self.canvas_presentation,
                    layout.scale,
                )?
            };
            self.canvas = Some(Canvas::new(base));
        }
        let full = full || transition;
        let canvas = self.canvas.as_mut().unwrap();
        let damage = canvas.update(
            &mut self.renderer,
            cues,
            self.workspace,
            layout,
            &self.chrome,
        );
        let pill = self.pill.as_ref().unwrap();
        let panel_dirty = self.last_panel_gen != Some(self.chrome.panel_gen);
        if full || repaint || jupie_dirty || panel_dirty || !damage.is_empty() {
            let face = if matches!(state, PillState::Reviewing(_))
                || matches!(self.context.presentation, HudPresentation::Trusted(_))
            {
                FaceKind::Trusted
            } else if self.chrome.compact {
                FaceKind::Companion
            } else {
                FaceKind::Pill
            };
            let pill_input = self
                .chrome
                .input(layout)
                .map(|rect| InputShape {
                    rect,
                    radius_px: if compact { 0 } else { layout.radius() },
                });
            let panel_input = self.chrome.view.as_ref().map(|p| InputShape {
                rect: Rect {
                    x: 0,
                    y: 0,
                    width: p.pixels.width(),
                    height: p.pixels.height(),
                },
                radius_px: p.radius_px,
            });
            self.windows.draw_update(DrawUpdate {
                canvas: (full || !damage.is_empty()).then_some(&canvas.pixels),
                damage: (!full).then_some(&damage),
                workspace: self.workspace,
                pill_bounds: layout.bounds,
                pill,
                panel: self.chrome.view.as_ref().map(|p| (&p.pixels, p.bounds)),
                panel_dirty,
                pill_dirty: repaint || jupie_dirty,
                pill_damage: None,
                dock_id: &self.dock_id,
                face,
                pill_input,
                panel_input,
            })?;
            self.last_panel_gen = Some(self.chrome.panel_gen);
        }
        Ok(())
    }

    fn finish_edit(&mut self) -> ResultOf<String> {
        self.desired_editing = false;
        self.set_focus(false)?;
        Ok(std::mem::take(&mut self.command))
    }

    fn emit(&mut self, event: OverlayEvent) -> ResultOf<()> {
        if self.chrome.open
            && matches!(
                event,
                OverlayEvent::StopClicked | OverlayEvent::BeginEdit | OverlayEvent::ResumeClicked
            )
        {
            self.chrome.close();
        }
        match event {
            OverlayEvent::StopClicked => {
                if self.replay.take().is_some() {
                    self.deferred = true;
                }
                // A disappearing focus target must never swallow Stop.
                let result = self.finish_edit();
                self.events.send(event);
                return result.map(drop);
            }
            OverlayEvent::BeginEdit if self.desired_editing => return Ok(()),
            _ => {}
        }
        self.events.send(event);
        Ok(())
    }

    fn click(
        &mut self,
        state: &PillState,
        local: (i32, i32),
        root: Option<(i32, i32)>,
        server: Option<(u32, bool)>,
        (source, captured_at, allow_companion_toggle): (InputSource, Instant, bool),
    ) -> ResultOf<()> {
        let disabled = self.disabled();
        let start_armed = self.start_armed(captured_at);
        let Some(layout) = &self.layout else {
            return Ok(());
        };
        let now = Instant::now();
        let time = server.map(|(time, _)| time);
        let queued_before_marker = server.is_some_and(|(_, before)| before);
        let delta_ms = time
            .zip(self.pill_presented_time)
            .map(|(e, p)| e.wrapping_sub(p) as i32);
        let predates = queued_before_marker
            || delta_ms.is_some_and(|d| d < 0)
            || (time.is_none() && self.pill_presented_instant.is_some_and(|p| captured_at < p));
        let confirm_settled = self.confirm_ready(captured_at)
            && time
                .zip(self.confirm_presented_time)
                .is_none_or(|(event, presented)| {
                    (event.wrapping_sub(presented) as i32) >= LAYOUT_SETTLE.as_millis() as i32
                });
        let hits_stop = |(button, screen): (Rect, Rect)| match root {
            Some((x, y)) => screen.contains(x, y) && button.contains(local.0, local.1),
            None => button.contains(local.0, local.1),
        };
        let old_stop = self.prior_stops.iter().any(|prior| {
            let eligible = match time.zip(prior.replaced_at) {
                Some((e, r)) => {
                    let d = e.wrapping_sub(r) as i32;
                    let before_replace = d < 0
                        || (queued_before_marker
                            && prior.replaced_at == self.pill_presented_time
                            && d == 0);
                    let after_present = prior
                        .presented_at
                        .is_none_or(|p| (e.wrapping_sub(p) as i32) >= 0);
                    before_replace && after_present
                }
                None => captured_at < prior.expires,
            };
            eligible && hits_stop((prior.local, prior.screen))
        });
        let current = self.displayed == Some(layout.interactive(state));
        let displayed_stop =
            !current && !predates && self.displayed.and_then(|d| d.stop).is_some_and(hits_stop);
        // A queued X11 event carries both origins. Never authorize a
        // confirmation if its local coordinates belong to a different frame.
        let point = root.map_or(local, |(x, y)| {
            (
                x.saturating_sub(layout.bounds.x),
                y.saturating_sub(layout.bounds.y),
            )
        });
        let event = layout.hit_test(state, point.0, point.1, now, source);
        let stationary_stop_screen = root.is_some_and(|(x, y)| {
            self.prior_stops.iter().any(|prior| {
                prior.replaced_at == self.pill_presented_time
                    && prior.screen.contains(x, y)
                    && prior
                        .presented_at
                        .zip(time)
                        .is_none_or(|(p, e)| (e.wrapping_sub(p) as i32) >= 0)
            })
        });
        let current_stop = current
            && point == local
            && event == Some(OverlayEvent::StopClicked)
            && (!predates || stationary_stop_screen);
        if old_stop || displayed_stop || current_stop {
            return self.emit(OverlayEvent::StopClicked);
        }
        if self.hidden != 0
            || predates
            || point != local
            || !current
            || self.deferred
            || self.retired
            || !self.mapped
        {
            return Ok(());
        }
        if self.chrome.compact {
            if source == InputSource::Physical
                && allow_companion_toggle
                && !self.chrome.dragging()
                && self
                    .chrome
                    .input(layout)
                    .is_some_and(|r| r.contains(point.0, point.1))
            {
                self.chrome.toggle(&self.options.skin);
                self.redraw_chrome()?;
            }
            return Ok(());
        }
        if matches!(
            event,
            Some(OverlayEvent::ConfirmClicked(_) | OverlayEvent::AgentPermissionDecided { .. })
        ) && !confirm_settled
        {
            return Ok(());
        }
        if let Some(event) = event {
            match event {
                OverlayEvent::BeginEdit if disabled => {}
                OverlayEvent::ResumeClicked if *state == PillState::Terminated && !start_armed => {}
                event => self.emit(event)?,
            }
        } else if source == InputSource::Physical
            && layout.contains(point.0, point.1)
            && !disabled
            && Chrome::allows_panel(state, &self.context.presentation)
        {
            // A press that may become a drag opens the panel on release.
            if let Some(drag) = &mut self.pointer.drag {
                drag.tap = true;
            } else {
                self.chrome.toggle(&self.options.skin);
                self.redraw_chrome()?;
            }
        }
        Ok(())
    }

    fn disabled(&self) -> bool {
        self.scene
            .as_ref()
            .is_some_and(|s| s.pill == PillState::Running)
            && self.animation.phase().is_some_and(HudPhase::disables_pill)
    }

    fn start_armed(&self, at: Instant) -> bool {
        self.start_armed_at.is_none_or(|armed| at >= armed)
    }

    fn draggable(&self, state: &PillState) -> bool {
        self.windows.supports_pill_drag()
            && !self.chrome.compact
            && !matches!(self.context.presentation, HudPresentation::Trusted(_))
            && !matches!(state, PillState::Editing | PillState::Reviewing(_))
            && !self.disabled()
            && self.layout.as_ref().is_some_and(|l| l.card.is_none())
    }

    fn part_at(&self, state: &PillState, (x, y): (i32, i32)) -> Option<PillPart> {
        let layout = self.layout.as_ref()?;
        layout.part_at(state, x - layout.bounds.x, y - layout.bounds.y)
    }

    /// A physical press in global pixels. Controls act on the Click in the
    /// same batch; a press on the body may become a drag.
    fn pointer_press(&mut self, state: &PillState, at: (i32, i32)) -> bool {
        let part = self.part_at(state, at);
        self.pointer.drag = (part == Some(PillPart::Body) && self.draggable(state)).then(|| {
            let b = self.layout.as_ref().unwrap().bounds;
            PillDrag {
                start: at,
                origin: (b.x, b.y),
                moved: false,
                tap: false,
            }
        });
        let changed = self.pointer.pressed != part || self.pointer.hover != part;
        self.pointer.at = Some(at);
        self.pointer.pressed = part;
        self.pointer.hover = part;
        changed
    }

    fn pointer_motion(&mut self, state: &PillState, at: (i32, i32)) -> ResultOf<bool> {
        self.pointer.at = Some(at);
        let scale = self.layout.as_ref().map_or(1., |l| l.scale);
        if let Some(drag) = &mut self.pointer.drag {
            let (dx, dy) = (at.0 - drag.start.0, at.1 - drag.start.1);
            let first = !drag.moved;
            if first {
                let slop = DRAG_SLOP * scale;
                if ((dx * dx + dy * dy) as f32) < slop * slop {
                    return Ok(false);
                }
                drag.moved = true;
                self.pointer.pressed = None;
                self.chrome.close();
            }
            let origin = (drag.origin.0 + dx, drag.origin.1 + dy);
            // drag_to presents the moved Pill; repaint only to lift it.
            self.drag_to(origin, at)?;
            return Ok(first);
        }
        let part = self.part_at(state, at);
        let changed = self.pointer.hover != part;
        self.pointer.hover = part;
        Ok(changed)
    }

    fn pointer_release(&mut self, state: &PillState) -> bool {
        let mut repaint = self.pointer.pressed.take().is_some();
        match self.pointer.drag.take() {
            Some(drag) if drag.moved => {
                self.persist_position();
                repaint = true;
            }
            Some(drag) if drag.tap && Chrome::allows_panel(state, &self.context.presentation) => {
                self.chrome.toggle(&self.options.skin);
                repaint = true;
            }
            _ => {}
        }
        repaint
    }

    fn persist_position(&self) {
        if let Some(position) = self.options.position.clone() {
            self.shared
                .actions
                .send(PanelAction::SetHudPosition(position));
        }
    }

    /// Drop any press or drag without treating it as a click.
    fn end_drag(&mut self) {
        if self.pointer.drag.take().is_some_and(|d| d.moved) {
            self.persist_position();
        }
        self.pointer = PillPointer::default();
        if self.cursor != PillCursor::Arrow {
            self.cursor = PillCursor::Arrow;
            self.windows.set_pill_cursor(PillCursor::Arrow);
        }
    }

    /// Move the Pill so its origin follows the pointer, onto the display
    /// under the pointer, clamped to that display's work area.
    fn drag_to(&mut self, (left, top): (i32, i32), pointer: (i32, i32)) -> ResultOf<()> {
        let Some(layout) = &self.layout else {
            return Ok(());
        };
        if let Some(position) = self.jupie_drag(layout, (left, top), pointer) {
            return self.move_to(position);
        }
        let displays = &self.renderer.displays;
        let Some(target) = displays
            .iter()
            .find(|d| d.bounds.contains(pointer.0, pointer.1))
            .or_else(|| displays.iter().find(|d| d.id == self.dock_id))
        else {
            return Ok(());
        };
        let dock = target
            .work_area
            .and_then(|work| layout::intersection(target.bounds, work))
            .unwrap_or(target.bounds);
        // The stored position describes the resting live Pill, which shares
        // the right edge with wider states.
        let ratio = target.scale_factor as f32 / layout.scale;
        let live = (layout.live_width() as f32 * ratio).round() as i32;
        let height = (layout.bounds.height as f32 * ratio).round() as i32;
        let live_left = left + layout.bounds.width as i32 - layout.live_width() as i32;
        let fraction = |value: i32, origin: i32, room: i32| {
            if room > 0 {
                (value - origin) as f32 / room as f32
            } else {
                0.5
            }
        };
        let position = HudPosition::new(
            target.id.clone(),
            fraction(live_left, dock.x, dock.width as i32 - live),
            fraction(top, dock.y, dock.height as i32 - height),
        );
        if self.options.position.as_ref() == Some(&position) {
            return Ok(());
        }
        self.options.position = Some(position);
        match self.scene.clone() {
            Some(scene) => self.present(scene, false),
            None => Ok(()),
        }
    }

    fn sync_cursor(&mut self, state: &PillState) {
        let cursor = if self.pointer.drag.as_ref().is_some_and(|d| d.moved) {
            PillCursor::ClosedHand
        } else if self.pointer.hover == Some(PillPart::Body) && self.draggable(state) {
            PillCursor::OpenHand
        } else {
            PillCursor::Arrow
        };
        if self.cursor != cursor {
            self.cursor = cursor;
            self.windows.set_pill_cursor(cursor);
        }
    }

    fn poll(&mut self) -> ResultOf<()> {
        let inputs = self.windows.poll()?;
        let retired = self.retire_cues();
        let Some(scene) = &self.scene else {
            return Ok(());
        };
        let state = scene.pill.clone();
        let now = Instant::now();
        let countdown = state.countdown(now);
        let mut repaint = retired || self.countdown != countdown;
        if let PillState::Reviewing(prompt) = &state
            && now >= prompt.deadline
            && self.expired_presentation != Some(prompt.presentation_id)
        {
            self.expired_presentation = Some(prompt.presentation_id);
            self.emit(OverlayEvent::CancelClicked(prompt.review_id))?;
        }
        // Input coordinates are local to the bitmap visible at collection.
        // Commit any DPI/dock change once, after resolving this whole batch.
        let mut redraw = false;
        let panel_gen = self.chrome.panel_gen;
        let has_press = inputs.iter().any(|i| matches!(i, UiInput::Press(..)));
        for input in inputs {
            match input {
                UiInput::Redraw => redraw = true,
                UiInput::Click(x, y, source, captured_at) => {
                    self.click(
                        &state,
                        (x, y),
                        None,
                        None,
                        (source, captured_at, !has_press),
                    )?;
                }
                UiInput::RootClick {
                    source,
                    local,
                    root,
                    time,
                    predates,
                } => {
                    self.click(
                        &state,
                        local,
                        Some(root),
                        Some((time, predates)),
                        (source, now, !has_press),
                    )?;
                }
                _ if self.hidden != 0 => {}
                UiInput::PillClick(x, y)
                    if !self.chrome.compact
                        && Chrome::allows_panel(&state, &self.context.presentation) =>
                {
                    // Layer-shell can operate ordinary controls but cannot attest a decision.
                    let layout = self.layout.as_ref().unwrap();
                    if layout.contains(x, y) {
                        match layout.hit_test(&state, x, y, now, InputSource::Synthetic) {
                            Some(OverlayEvent::ResumeClicked)
                                if state == PillState::Terminated && !self.start_armed(now) => {}
                            Some(
                                event @ (OverlayEvent::StopClicked | OverlayEvent::ResumeClicked),
                            ) => self.emit(event)?,
                            None => self.chrome.toggle(&self.options.skin),
                            _ => {}
                        }
                        repaint = true;
                    }
                }
                UiInput::PanelClick(x, y) if self.last_panel_gen == Some(panel_gen) => {
                    if let Some(action) = self.chrome.panel_click(x, y) {
                        self.shared.actions.send(action);
                    }
                }
                UiInput::PanelScroll(rows) => repaint |= self.chrome.panel_scroll(rows),
                UiInput::PanelHover(point) => repaint |= self.chrome.panel_hover(point),
                UiInput::PanelDrag(x, y, end) => repaint |= self.chrome.panel_drag(x, y, end),
                UiInput::CardScroll(rows) => {
                    let layout = self.layout.as_mut().unwrap();
                    if let Some(card) = &mut layout.card {
                        repaint |= card.scroll_by(rows, layout.scale);
                    }
                }
                UiInput::Leave if self.chrome.compact => {
                    let layout = self.layout.as_ref().unwrap();
                    repaint |= self.chrome.hover(layout, None);
                }
                UiInput::CancelDrag if self.chrome.compact => {
                    self.chrome.cancel_drag();
                }
                UiInput::TogglePanel
                    if Chrome::allows_panel(&state, &self.context.presentation) =>
                {
                    self.chrome.toggle(&self.options.skin);
                    repaint = true;
                }
                UiInput::Press(x, y) | UiInput::Motion(x, y) | UiInput::Release(x, y)
                    if self.chrome.compact =>
                {
                    let layout = self.layout.as_ref().unwrap();
                    let hovered = self.chrome.motion.hovered;
                    if let Some(anchor) =
                        self.chrome
                            .pointer(&input, (x, y), layout, &self.options.skin)
                    {
                        self.options.anchor = anchor;
                        self.shared.actions.send(PanelAction::SetHudAnchor(anchor));
                    }
                    repaint |= hovered != self.chrome.motion.hovered
                        || matches!(input, UiInput::Release(..));
                }
                UiInput::Press(x, y) => repaint |= self.pointer_press(&state, (x, y)),
                UiInput::Motion(x, y) => repaint |= self.pointer_motion(&state, (x, y))?,
                UiInput::Release(..) => repaint |= self.pointer_release(&state),
                UiInput::Leave => {
                    self.pointer.at = None;
                    repaint |= self.pointer.hover.take().is_some()
                        | self.pointer.pressed.take().is_some();
                }
                UiInput::Escape | UiInput::FocusLost if self.chrome.open => {
                    self.chrome.close();
                    repaint = true;
                }
                _ if self.desired_editing && !self.focused_editing => {}
                UiInput::Text(s) if self.desired_editing => {
                    self.command.extend(s.chars().filter(|c| !c.is_control()));
                    repaint = true;
                }
                UiInput::Backspace if self.desired_editing => {
                    self.command.pop();
                    repaint = true;
                }
                UiInput::Enter if self.desired_editing && !self.command.trim().is_empty() => {
                    let command = self.finish_edit()?;
                    self.emit(OverlayEvent::SubmitCommand(command))?;
                    repaint = true;
                }
                UiInput::Escape | UiInput::FocusLost if self.desired_editing => {
                    self.finish_edit()?;
                    self.emit(OverlayEvent::CancelEdit)?;
                    repaint = true;
                }
                UiInput::Escape => {
                    if let PillState::Reviewing(p) = &state {
                        self.emit(OverlayEvent::CancelClicked(p.review_id))?;
                    }
                }
                _ => {}
            }
        }
        repaint |= self.last_panel_gen != Some(self.chrome.panel_gen);
        if let Some(scene) = &self.scene {
            let state = scene.pill.clone();
            self.sync_cursor(&state);
        }
        // A redraw can displace another Stop after this batch has drained.
        for prior in &mut self.prior_stops {
            prior.drained = true;
        }
        self.prior_stops.retain(|p| !p.drained || now < p.expires);
        if redraw {
            return self.present(self.scene.clone().unwrap(), false);
        }
        if self.hidden != 0 {
            self.deferred |= repaint;
            return Ok(());
        }
        self.refresh(now, state, countdown, repaint)
    }

    fn present_ready(&mut self) -> ResultOf<()> {
        let scene = Scene {
            revision: 0,
            bounds: self.windows.workspace()?,
            shapes: vec![],
            pill: PillState::Ready,
        };
        self.live = true;
        self.present(scene, true)
    }

    fn relayout(&mut self) -> ResultOf<()> {
        if let Some(scene) = self.scene.clone() {
            self.present(scene, false)?;
        } else if self.chrome.model.recording.is_active() {
            self.present_ready()?;
        }
        Ok(())
    }

    fn redraw_chrome(&mut self) -> ResultOf<()> {
        if self.scene.is_none() {
            return Ok(());
        }
        if self.hidden > 0 {
            self.deferred = true;
            return Ok(());
        }
        self.paint(Instant::now(), true, false)?;
        self.acknowledge_layout()
    }

    fn wait_duration(&self, now: Instant) -> Option<Duration> {
        let mut wait = self.windows.poll_interval();
        let mut until = |at: Instant| {
            let delay = at.saturating_duration_since(now);
            wait = Some(wait.map_or(delay, |old| old.min(delay)));
        };
        let Some(scene) = &self.scene else {
            return wait;
        };
        for at in self
            .confirm_armed_at
            .into_iter()
            .chain(self.prior_stops.iter().map(|p| p.expires))
        {
            if at > now {
                until(at);
            }
        }
        if let PillState::Reviewing(prompt) = &scene.pill
            && self.expired_presentation != Some(prompt.presentation_id)
        {
            let left = prompt.deadline.saturating_duration_since(now);
            until(
                prompt.deadline
                    - Duration::from_secs(left.saturating_sub(Duration::from_nanos(1)).as_secs()),
            );
        }
        if self.hidden == 0 {
            if self.pending_remap || self.deferred {
                until(now + FRAME);
            }
            if self.chrome.compact
                && let Some(deadline) = self.chrome.motion.next
            {
                until(deadline);
            }
            let partial = self.windows.supports_partial_canvas_updates();
            let continuous = self.live
                && !self.retired
                && self.context.presentation == HudPresentation::None
                && self.transient
                && (self.fading || self.shared.trail.lock().unwrap().has_samples());
            if self.replay.is_some()
                || continuous
                || self.expanding_since.is_some()
                || self.fade.is_some()
            {
                until(self.next_frame);
            }
            if let Some(at) = self.animation.deadline(self.next_frame, partial) {
                until(at);
            }
            // The caption asks for frames only while it moves; at rest it
            // waits for the next word or for the time to leave.
            for at in self.caption_frame.into_iter().chain(self.captions.next_event()) {
                until(at);
            }
            if let Some(at) = self.jupie_next(now) {
                until(at);
            }
        }
        wait
    }

    fn refresh(
        &mut self,
        now: Instant,
        state: PillState,
        countdown: Option<String>,
        mut repaint: bool,
    ) -> ResultOf<()> {
        let partial = self.windows.supports_partial_canvas_updates();
        let live = self.live && !self.retired;
        let pending = live && self.shared.feedback.lock().unwrap().has_pending();
        let trail = live && self.shared.trail.lock().unwrap().has_samples();
        let caption = self
            .caption_frame
            .into_iter()
            .chain(self.captions.next_event())
            .any(|at| at <= now);
        let expanding = ((self.expanding_since.is_some() || self.fade.is_some())
            && now >= self.next_frame)
            || caption;
        let tick = expanding
            || (now >= self.next_frame
                && (self.replay.is_some()
                    || (live && (self.animation.active() || self.fading || trail))))
            || self
                .animation
                .deadline(self.next_frame, partial)
                .is_some_and(|at| at <= now);
        if tick || pending {
            if tick {
                self.next_frame = now + FRAME;
            }
            let changed = self.accept_pending(self.context.generation_id);
            if changed
                && self.chrome.compact
                && matches!(state, PillState::Running | PillState::Listening)
            {
                self.chrome.motion.request_frame(now);
            }
            repaint |= expanding || (changed && !self.chrome.compact);
        }
        if self.chrome.compact {
            if let Ok(Some(p)) = self.windows.pointer_position() {
                repaint |= self.chrome.hover(self.layout.as_ref().unwrap(), Some(p));
            }
            repaint |= self.chrome.motion.next.is_some_and(|at| now >= at);
        }
        if repaint
            || tick
            || pending
            || self.deferred
            || (self.pending_remap && self.animation.active())
            || self.jupie_due(now)
        {
            self.paint(now, repaint || self.deferred, self.deferred)?;
            self.deferred = false;
            self.countdown = countdown;
        }
        if self.pending_remap
            && let Err(error) = self.set_mapped(true)
        {
            // A transient map failure must not terminate the polling worker.
            tracing::debug!(%error, "HUD remap still pending");
        }
        if let Err(error) = self.acknowledge_layout() {
            tracing::debug!(%error, "HUD presentation acknowledgement still pending");
        }
        Ok(())
    }
}

/// Premultiplied linear interpolation between two equal-sized frames.
fn blend(from: &Pixmap, to: &Pixmap, t: f32) -> Pixmap {
    let mut out = to.clone();
    let t = (t.clamp(0., 1.) * 256.) as u32;
    for (o, (a, b)) in out
        .data_mut()
        .iter_mut()
        .zip(from.data().iter().zip(to.data()))
    {
        *o = ((u32::from(*a) * (256 - t) + u32::from(*b) * t) >> 8) as u8;
    }
    out
}

#[derive(Clone)]
pub(super) struct PanelEvents(broadcast::Sender<PanelAction>);
impl Default for PanelEvents {
    fn default() -> Self {
        Self(broadcast::channel(64).0)
    }
}
impl PanelEvents {
    pub(super) fn send(&self, action: PanelAction) {
        let _ = self.0.send(action);
    }
    pub(super) fn stream(&self) -> BoxStream<'static, PanelAction> {
        Box::pin(futures::stream::unfold(
            self.0.subscribe(),
            |mut rx| async move {
                loop {
                    match rx.recv().await {
                        Ok(item) => return Some((item, rx)),
                        Err(broadcast::error::RecvError::Closed) => return None,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    }
                }
            },
        ))
    }
}
