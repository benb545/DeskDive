//! Fork: `[control.early_start]`, work started before the user has finished
//! speaking. `prepare` takes the screenshot and starts the brain's process
//! at the first addressed interim transcript; neither is visible.
use futures::{FutureExt, future::Shared};

use super::timeline::Timelines;
use super::*;
use crate::config::EarlyStartMode;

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
