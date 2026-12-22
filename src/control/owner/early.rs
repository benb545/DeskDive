//! Fork: `[control.early_start]`, work started before the user has finished
//! speaking. `prepare` takes the screenshot and starts the brain's process
//! at the first addressed interim transcript; neither is visible.
//! `speculate` also starts the brain's turn on the interim words. Nothing it
//! asks for reaches the desktop or the HUD until the final transcript: then
//! each held call runs if it still fits the final words or is answered as not
//! run, and the final words are steered into the turn when they differ.
use futures::{FutureExt, future::Shared};

use super::dialogue::BrainStep;
use super::timeline::{Speculation as Verdict, Timelines};
use super::*;
use crate::config::EarlyStartMode;
use crate::models::speech::{agreed_words, leading_words};

/// A speculative turn the final transcript has not resolved by then is dropped.
const SPECULATION_LIMIT: Duration = Duration::from_secs(20);
/// More abandoned speculative turns than this in `ABANDON_WINDOW` pause
/// speculation until older ones age out.
const MAX_ABANDONS: usize = 3;
const ABANDON_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Speculation needs this many words of command after the wake word.
const MIN_WORDS: usize = 2;
/// Answer to a held call that no longer fits the final words.
const NOT_RUN_HELD: &str = "Not run: you planned this before the user finished speaking, and their final words changed the request. Do it again if it is still needed.";
/// Fork: the same for a card.
const NOT_SHOWN_HELD: &str = "Not shown: the user's final words changed the request.";

/// Logs of speculative turns, with the utterance and its milliseconds.
const LOG: &str = "deskdive::early";

/// A prefetched screenshot older than this is taken again at the command.
const PREFETCH_FRESH: Duration = Duration::from_secs(2);
/// A later addressed interim retakes a prefetched screenshot this old.
const PREFETCH_REFRESH: Duration = Duration::from_secs(1);

type Frame = Shared<BoxFuture<'static, Option<Observation>>>;

struct Prefetch {
    started: Instant,
    generation: u64,
    acted: u64,
    frame: Frame,
    /// Aborts the capture when the prefetch is dropped unused.
    task: Option<tokio::task::AbortHandle>,
}

impl Drop for Prefetch {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[derive(Default)]
pub(super) struct Early {
    pub timeline: Timelines,
    prefetch: Option<Prefetch>,
    /// Bumped by whatever may change the screen: an action, a click, a key.
    acted: u64,
    /// The utterance whose wake word already started the brain's process.
    warmed: Option<u64>,
    /// The open speculative turn.
    speculation: Option<Speculation>,
    /// The utterance that already started one; one per utterance.
    speculated: Option<u64>,
    /// The command words of the utterance's previous interim transcript.
    previous: Option<(Option<u64>, String)>,
    abandons: VecDeque<Instant>,
}

/// A turn started on interim words, before the final transcript.
struct Speculation {
    utterance: Option<u64>,
    /// The words it started on: the leading words two interims agreed on.
    words: String,
    /// Calls, cards and text of the turn, in order: none run or shown yet.
    held: Vec<Held>,
    /// Speech of the turn, played only if the final words match.
    audio: Vec<(u64, Pcm)>,
    started: Instant,
}

/// What a speculative turn asked for, kept in order: the text after its
/// last call is its reply, so text and calls must replay as they came.
enum Held {
    Call(Envelope, Update, ProposalOrigin),
    /// Fork: a `card` call. Shown once the final words keep the request.
    Card(String, serde_json::Value, ProposalOrigin),
    /// Shown only if the final words match.
    Text(String, ProposalOrigin),
}

impl Held {
    fn is_call(&self, command_id: &str) -> bool {
        matches!(self, Held::Call(envelope, ..) if envelope.command_id == command_id)
            || matches!(self, Held::Card(id, ..) if id == command_id)
    }
}

/// How the final words relate to the ones the speculative turn started on.
fn verdict(started: &str, final_words: &str) -> Verdict {
    let (count, total) = (agreed_words(started, started), agreed_words(final_words, final_words));
    match agreed_words(started, final_words) {
        agreed if agreed == count && total == count => Verdict::Confirmed,
        agreed if agreed == count => Verdict::Extended,
        _ => Verdict::Superseded,
    }
}

/// Whether a call held for the final words runs once they are known.
fn releases(update: &Update, verdict: Verdict) -> bool {
    match verdict {
        Verdict::Confirmed => true,
        // More words followed. Opening or focusing an app the shared words
        // named still fits; so does looking or drawing. Typing, clicking,
        // keys and stopping were planned on half a request.
        Verdict::Extended => match update {
            Update::SemanticAction { intent, .. } => {
                matches!(intent.as_str(), "launch_app" | "focus_window")
            }
            Update::Ready(Action::Stop) => false,
            other => !gate::acts_on_desktop(other),
        },
        Verdict::Superseded | Verdict::Abandoned => {
            matches!(update, Update::Ready(Action::Inspect { .. } | Action::Wait(_)))
        }
    }
}

fn interim_prompt(words: &str) -> String {
    format!(
        "(interim) The user is still speaking; their words so far: \"{words}\". Start on it now. \
         Your desktop actions wait until the user has finished; then each one runs if it still fits \
         their request, or comes back as not run. If their final words differ, they come in a message \
         that starts with \"(final)\"; follow that over these words."
    )
}

fn final_prompt(words: &str) -> String {
    format!(
        "(final) The user finished speaking. Their full request: \"{words}\". Follow it over the \
         words so far; actions of yours that no longer fit came back as not run."
    )
}

impl Owner {
    pub(super) fn early_mode(&self) -> EarlyStartMode {
        self.config.early_start
    }

    /// Nothing runs, is reviewed, is being edited or compacted, and the
    /// microphone is live: an addressed interim may start early work.
    pub(super) fn early_allowed(&self) -> bool {
        self.status.state == Listening
            && self.job.is_none()
            && self.pending.is_none()
            && self.turn.is_none()
            && !self.muted
            && !self.compacting()
            && self.authority.is_active()
            && self.dialogue.as_ref().is_none_or(|brain| brain.dormant)
            && self.desktop.capabilities().capture
    }

    /// An interim transcript of the open utterance arrived.
    pub(super) fn early_interim(&mut self, addressed: bool) {
        self.early.timeline.interim(addressed);
        if !addressed || self.early_mode() < EarlyStartMode::Prepare || !self.early_allowed() {
            return;
        }
        let utterance = self.early.timeline.utterance();
        if self.early.warmed != utterance {
            self.early.warmed = utterance;
            let mut ctx = self.context(CancellationToken::new());
            ctx.memory.snapshot = self.pending_memory.clone();
            tokio::spawn(self.models.brain.prewarm(ctx));
        }
        self.prefetch();
    }

    fn prefetch(&mut self) {
        let generation = self.status.generation_id;
        if self.early.prefetch.as_ref().is_some_and(|p| {
            p.generation == generation
                && p.acted == self.early.acted
                && p.started.elapsed() < PREFETCH_REFRESH
        }) {
            return;
        }
        // A child of the turn's token: a cancelled turn cancels it too.
        let work = self.work();
        let request = self.config.capture.clone();
        let task = tokio::spawn(async move { work.capture_raw(request, None).await.ok() });
        let abort = task.abort_handle();
        tracing::debug!(
            utt = self.early.timeline.utterance().unwrap_or_default(),
            t = self.early.timeline.elapsed_ms() as u64,
            "Early screenshot"
        );
        self.early.timeline.prefetched();
        self.early.prefetch = Some(Prefetch {
            started: Instant::now(),
            generation,
            acted: self.early.acted,
            frame: async move { task.await.ok().flatten() }.boxed().shared(),
            task: Some(abort),
        });
    }

    /// Something may have changed the screen since the prefetch.
    pub(super) fn early_acted(&mut self) {
        self.early.acted += 1;
        self.early.prefetch = None;
    }

    /// A speculative turn is open and the final transcript has not come.
    pub(super) fn early_speculating(&self) -> bool {
        self.early.speculation.is_some()
    }

    /// An addressed interim transcript with these command words, which are
    /// neither local nor instant commands: start the brain's turn on it
    /// when everything allows.
    pub(super) fn early_speculate(&mut self, command: &str) {
        let utterance = self.early.timeline.utterance();
        let previous = match self.early.previous.replace((utterance, command.to_owned())) {
            Some((at, words)) if at == utterance => Some(words),
            _ => None,
        };
        if self.early_mode() < EarlyStartMode::Speculate
            || self.early.speculation.is_some()
            || self.early.speculated == utterance
            || !self.models.brain.supports_steer()
            || !self.early_allowed()
            // Fork: the words may answer the card prompt on screen; the
            // final transcript decides.
            || self.may_answer_card(command)
        {
            return;
        }
        // With interims while speaking, start on the words two in a row agree
        // on; the last words of one are often cut mid-word. Without, an
        // interim comes only at a pause and is taken whole.
        let words = if self.config.interim_ms > 0 {
            let agreed = previous.as_deref().map_or(0, |p| agreed_words(p, command));
            leading_words(command, agreed)
        } else {
            command.trim()
        };
        if agreed_words(words, words) < MIN_WORDS {
            return;
        }
        let now = Instant::now();
        while self.early.abandons.front().is_some_and(|at| now.duration_since(*at) > ABANDON_WINDOW) {
            self.early.abandons.pop_front();
        }
        if self.early.abandons.len() >= MAX_ABANDONS {
            return;
        }
        // Only with the screen already taken: the turn starts with it or not now.
        let generation = self.status.generation_id;
        let Some(frame) = self.early.prefetch.as_ref().and_then(|p| {
            (p.generation == generation && p.acted == self.early.acted && p.started.elapsed() < PREFETCH_FRESH)
                .then(|| p.frame.clone().now_or_never())
                .flatten()
                .flatten()
        }) else {
            return;
        };
        let words = words.to_owned();
        tracing::info!(
            target: LOG,
            utt = utterance.unwrap_or_default(),
            t = self.early.timeline.elapsed_ms() as u64,
            words = %words,
            "Early start: Claude begins on the interim words"
        );
        self.early.speculated = utterance;
        self.early.timeline.speculating();
        self.status.observation_id = Some(frame.observation_id);
        self.last = Some(frame);
        self.capture_request = self.config.capture.clone();
        self.early.speculation = Some(Speculation {
            utterance,
            words: words.clone(),
            held: Vec::new(),
            audio: Vec::new(),
            started: now,
        });
        self.start_turn(BrainInput::Text(interim_prompt(&words)));
        if let Some(brain) = &mut self.dialogue {
            brain.deadline = Some(Instant::now() + SPECULATION_LIMIT);
        }
    }

    /// What the speculative turn sends is held, buffered or ends it; None
    /// when nothing more is to be done with the event.
    pub(super) fn early_hold(&mut self, event: BrainEvent, origin: &ProposalOrigin) -> Option<BrainEvent> {
        let Some(speculation) = &mut self.early.speculation else {
            return Some(event);
        };
        match event {
            BrainEvent::Update { envelope, update } => {
                if matches!(update, Update::Cancelled(_)) {
                    speculation.held.retain(|held| !held.is_call(&envelope.command_id));
                } else {
                    tracing::info!(
                        target: LOG,
                        utt = speculation.utterance.unwrap_or_default(),
                        t = self.early.timeline.elapsed_ms() as u64,
                        command_id = %envelope.command_id,
                        "Early start: held until the user finishes"
                    );
                    speculation.held.push(Held::Call(envelope, update, origin.clone()));
                    self.early.timeline.tool_call();
                    self.early.timeline.held();
                }
                None
            }
            BrainEvent::ToolWithdrawn { command_id, .. } => {
                speculation.held.retain(|held| !held.is_call(&command_id));
                None
            }
            BrainEvent::Card { command_id, call } => {
                tracing::info!(
                    target: LOG,
                    utt = speculation.utterance.unwrap_or_default(),
                    %command_id,
                    "Early start: card held until the user finishes"
                );
                speculation.held.push(Held::Card(command_id, call, origin.clone()));
                None
            }
            BrainEvent::TextDelta(text) => {
                speculation.held.push(Held::Text(text, origin.clone()));
                None
            }
            BrainEvent::Audio(pcm) => {
                speculation.audio.push((origin.turn_id, pcm));
                None
            }
            BrainEvent::Compaction(_) | BrainEvent::Interrupted => {
                self.early_abandon("the conversation was compacted or stopped");
                None
            }
            other => Some(other),
        }
    }

    /// The speculative turn ends unseen: its stream is dropped, which stops
    /// the turn and keeps the conversation.
    pub(super) fn early_abandon(&mut self, why: &str) {
        let Some(speculation) = self.early.speculation.take() else {
            return;
        };
        tracing::info!(
            target: LOG,
            utt = speculation.utterance.unwrap_or_default(),
            t = self.early.timeline.elapsed_ms() as u64,
            held = speculation.held.iter().filter(|h| !matches!(h, Held::Text(..))).count(),
            ran_ms = speculation.started.elapsed().as_millis() as u64,
            why,
            "Early start abandoned; nothing it asked for ran"
        );
        self.early.timeline.resolved(Verdict::Abandoned);
        self.early.abandons.push_back(Instant::now());
        self.dialogue = None;
    }

    /// The final transcript was accepted as a command while a speculative
    /// turn is open: it becomes the command. False when this command should
    /// run as usual instead (the speculation is then abandoned).
    pub(super) async fn early_commit(&mut self, text: &str) -> bool {
        let Some(speculation) = &self.early.speculation else {
            return false;
        };
        let verdict = verdict(&speculation.words, text);
        let words = speculation.words.clone();
        let connected = self.dialogue.as_ref().is_some_and(|brain| brain.live());
        if !connected || self.acquire_voice_grant().is_err() {
            self.early_abandon("the turn or the voice grant was lost");
            return false;
        }
        let speculation = self.early.speculation.take().unwrap();
        self.early.timeline.command_started();
        self.early.timeline.resolved(verdict);
        self.begin_turn();
        self.command_acted = false;
        self.command_origin = Some(CommandOrigin::CommittedSpeech);
        self.status.state = Running;
        self.hud_command = Some(Arc::from(text));
        let finished = self.dialogue.as_ref().is_some_and(|brain| brain.finished());
        let (mut released, mut refused) = (0, 0);
        // Fork: the cards of the last command leave as this one starts.
        self.cards_command_started();
        if finished && verdict != Verdict::Confirmed {
            // It already answered other words. The final ones run as a turn of
            // their own in the same conversation.
            self.dialogue = None;
            self.prepare_brain(BrainInput::Text(final_prompt(text)), None);
        } else {
            let revision = self.status.scene_revision;
            let timeout = self.brain_timeout;
            let brain = self.dialogue.as_mut().unwrap();
            brain.deadline = Some(Instant::now() + timeout);
            if verdict != Verdict::Confirmed {
                // Read with the first of the answers below.
                brain.enqueue(BrainInput::Steer(final_prompt(text)), None, revision);
            }
            let mut run = Vec::new();
            let mut refusals = Vec::new();
            let mut card_refusals = Vec::new();
            for held in speculation.held {
                match held {
                    Held::Call(envelope, update, origin) => {
                        if releases(&update, verdict) {
                            released += 1;
                            run.push(BrainStep::Event(BrainEvent::Update { envelope, update }, origin));
                        } else if !matches!(update, Update::Begin(_) | Update::Delta(_)) {
                            refusals.push(envelope.command_id);
                        }
                    }
                    // A card changes nothing on the desktop: it shows unless
                    // the final words ask for something else.
                    Held::Card(command_id, call, origin) => {
                        if verdict == Verdict::Superseded {
                            card_refusals.push(command_id);
                        } else {
                            released += 1;
                            run.push(BrainStep::Event(BrainEvent::Card { command_id, call }, origin));
                        }
                    }
                    // Replayed in place, so the reply is still the text after
                    // the last call.
                    Held::Text(text, origin) if verdict == Verdict::Confirmed => {
                        run.push(BrainStep::Event(BrainEvent::TextDelta(text), origin));
                    }
                    Held::Text(..) => {}
                }
            }
            refused = refusals.len() + card_refusals.len();
            for command_id in refusals {
                let result = self.nack(NOT_RUN_HELD);
                self.dialogue
                    .as_mut()
                    .unwrap()
                    .enqueue(BrainInput::ToolResult { command_id, result }, None, revision);
            }
            for command_id in card_refusals {
                self.dialogue.as_mut().unwrap().enqueue(
                    BrainInput::CardResult {
                        command_id,
                        result: serde_json::json!({ "error": NOT_SHOWN_HELD }),
                        is_error: true,
                    },
                    None,
                    revision,
                );
            }
            self.dialogue.as_mut().unwrap().release(run);
            if verdict == Verdict::Confirmed {
                self.audio_queue.extend(speculation.audio);
                self.start_playback();
            }
        }
        tracing::info!(
            target: LOG,
            utt = speculation.utterance.unwrap_or_default(),
            t = self.early.timeline.elapsed_ms() as u64,
            verdict = ?verdict,
            started_on = %words,
            final_words = %text.trim(),
            released,
            not_run = refused,
            head_start_ms = speculation.started.elapsed().as_millis() as u64,
            "Early start resolved by the final words"
        );
        if let Err(error) = self.present().await {
            self.report_error(error);
        }
        self.feedback().send(HudCueKind::Phase(HudPhase::Thinking));
        true
    }

    /// The turn ended or was replaced: a speculative turn still open is abandoned.
    pub(super) fn early_clear(&mut self) {
        if self.early.speculation.is_some() {
            self.early.speculation.take();
            self.early.timeline.resolved(Verdict::Abandoned);
            self.early.abandons.push_back(Instant::now());
            tracing::info!(target: LOG, "Early start abandoned with the turn");
        }
    }

    /// The prefetched screenshot, while it still shows the screen as it is.
    pub(super) fn take_prefetch(&mut self) -> Option<Frame> {
        let mut prefetch = self.early.prefetch.take()?;
        let fresh = prefetch.generation == self.status.generation_id
            && prefetch.acted == self.early.acted
            && prefetch.started.elapsed() < PREFETCH_FRESH;
        // A stale one is dropped, which aborts its capture.
        fresh.then(|| {
            prefetch.task = None;
            prefetch.frame.clone()
        })
    }
}

/// Waits for a prefetched screenshot, never longer than a fresh capture would take.
pub(super) async fn prefetched(frame: Option<Frame>) -> Option<Observation> {
    tokio::time::timeout(PREFETCH_FRESH, frame?)
        .await
        .ok()
        .flatten()
}
