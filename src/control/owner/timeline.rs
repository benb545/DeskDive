//! Fork: one log line per voice command with when each step happened, in
//! milliseconds from the start of speech, so early start can be measured on
//! the user's own commands. Logged under `deskdive::control::owner::timeline`
//! when the command finishes.
use tokio::time::Instant;

use crate::control::CommandOutcome;

/// How a speculative start ended, for the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // `speculate` mode comes in the next change.
pub(super) enum Speculation {
    /// The final words were the interim ones: every held call ran.
    Confirmed,
    /// The final words extended the interim ones: some held calls ran.
    Extended,
    /// The final words differed: every held call was answered as not run.
    Superseded,
    /// No command followed (not addressed, cancelled, rejected, timed out).
    Abandoned,
}

impl Speculation {
    fn name(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Extended => "extended",
            Self::Superseded => "superseded",
            Self::Abandoned => "abandoned",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Timeline {
    pub utterance: u64,
    speech_start: Instant,
    first_interim: Option<Instant>,
    first_addressed: Option<Instant>,
    interims: u32,
    speech_end: Option<Instant>,
    final_transcript: Option<Instant>,
    prefetched: Option<Instant>,
    turn_start: Option<Instant>,
    first_tool_call: Option<Instant>,
    first_action: Option<Instant>,
    speculative: Option<Instant>,
    speculation: Option<Speculation>,
    held: u32,
}

impl Timeline {
    fn new(utterance: u64, speech_start: Instant) -> Self {
        Self {
            utterance,
            speech_start,
            first_interim: None,
            first_addressed: None,
            interims: 0,
            speech_end: None,
            final_transcript: None,
            prefetched: None,
            turn_start: None,
            first_tool_call: None,
            first_action: None,
            speculative: None,
            speculation: None,
            held: 0,
        }
    }

    fn line(&self, outcome: CommandOutcome) -> String {
        let at = |mark: Option<Instant>| match mark {
            Some(at) if at >= self.speech_start => {
                format!("+{}", at.duration_since(self.speech_start).as_millis())
            }
            Some(at) => format!("-{}", self.speech_start.duration_since(at).as_millis()),
            None => "-".into(),
        };
        let mut line = format!(
            "utt={} speech_start=0 first_interim={} first_addressed={} interims={} speech_end={} final={} \
             turn_start={} first_tool_call={} first_action={}",
            self.utterance,
            at(self.first_interim),
            at(self.first_addressed),
            self.interims,
            at(self.speech_end),
            at(self.final_transcript),
            at(self.turn_start),
            at(self.first_tool_call),
            at(self.first_action),
        );
        if let (Some(end), Some(action)) = (self.speech_end, self.first_action) {
            let gap = action.saturating_duration_since(end).as_millis();
            line.push_str(&format!(" end_to_action={gap}"));
        }
        if self.prefetched.is_some() {
            line.push_str(&format!(" prefetched={}", at(self.prefetched)));
        }
        match (self.speculative, self.speculation) {
            (Some(start), outcome) => line.push_str(&format!(
                " speculative={} speculation={} held={}",
                at(Some(start)),
                outcome.map_or("open", Speculation::name),
                self.held
            )),
            (None, _) => line.push_str(" speculative=no"),
        }
        line.push_str(&format!(" outcome={outcome:?}"));
        line
    }
}

/// The utterance being heard and the command being run, each with its own
/// timeline. A command's line is written when it finishes or is replaced.
#[derive(Default)]
pub(super) struct Timelines {
    next: u64,
    heard: Option<Timeline>,
    command: Option<Timeline>,
}

impl Timelines {
    /// The detector's onset when it has one, else now.
    pub fn speech_started(&mut self, onset: Option<Instant>) {
        self.dropped();
        self.next += 1;
        let now = Instant::now();
        let start = onset.filter(|at| *at <= now).unwrap_or(now);
        self.heard = Some(Timeline::new(self.next, start));
    }

    pub fn utterance(&self) -> Option<u64> {
        self.heard.as_ref().map(|t| t.utterance)
    }

    /// Milliseconds since the heard utterance began, for early-start logs.
    pub fn elapsed_ms(&self) -> u128 {
        self.heard
            .as_ref()
            .or(self.command.as_ref())
            .map_or(0, |t| t.speech_start.elapsed().as_millis())
    }

    pub fn interim(&mut self, addressed: bool) {
        let Some(t) = &mut self.heard else { return };
        let now = Instant::now();
        t.interims += 1;
        t.first_interim.get_or_insert(now);
        if addressed {
            t.first_addressed.get_or_insert(now);
        }
    }

    pub fn final_transcript(&mut self, voice_end: Option<Instant>) {
        let Some(t) = &mut self.heard else { return };
        let now = Instant::now();
        t.final_transcript = Some(now);
        t.speech_end = voice_end.filter(|end| *end >= t.speech_start && *end <= now);
    }

    pub fn prefetched(&mut self) {
        if let Some(t) = &mut self.heard {
            t.prefetched.get_or_insert(Instant::now());
        }
    }

    #[allow(dead_code)] // `speculate` mode comes in the next change.
    pub fn speculating(&mut self) {
        if let Some(t) = &mut self.heard {
            t.speculative.get_or_insert(Instant::now());
        }
    }

    #[allow(dead_code)] // `speculate` mode comes in the next change.
    pub fn held(&mut self) {
        if let Some(t) = self.heard.as_mut().or(self.command.as_mut()) {
            t.held += 1;
        }
    }

    #[allow(dead_code)] // `speculate` mode comes in the next change.
    pub fn resolved(&mut self, outcome: Speculation) {
        if let Some(t) = self.heard.as_mut().or(self.command.as_mut())
            && t.speculative.is_some()
        {
            t.speculation.get_or_insert(outcome);
        }
    }

    /// The heard utterance became the running command. A command still open
    /// is written first.
    pub fn command_started(&mut self) {
        if let Some(previous) = self.command.take() {
            log(&previous, CommandOutcome::Cancelled);
        }
        self.command = self.heard.take();
    }

    /// An utterance that led to no command. Only a speculative one is written.
    pub fn dropped(&mut self) {
        if let Some(t) = self.heard.take()
            && t.speculative.is_some()
        {
            let mut t = t;
            t.speculation.get_or_insert(Speculation::Abandoned);
            log(&t, CommandOutcome::Cancelled);
        }
    }

    pub fn turn_started(&mut self) {
        let target = match (&mut self.command, &mut self.heard) {
            (Some(command), _) => command,
            (None, Some(heard)) if heard.speculative.is_some() => heard,
            _ => return,
        };
        target.turn_start.get_or_insert(Instant::now());
    }

    pub fn tool_call(&mut self) {
        let target = match (&mut self.command, &mut self.heard) {
            (Some(command), _) => command,
            (None, Some(heard)) if heard.speculative.is_some() => heard,
            _ => return,
        };
        target.first_tool_call.get_or_insert(Instant::now());
    }

    pub fn action(&mut self) {
        if let Some(t) = &mut self.command {
            t.first_action.get_or_insert(Instant::now());
        }
    }

    pub fn finish(&mut self, outcome: CommandOutcome) {
        if let Some(t) = self.command.take() {
            log(&t, outcome);
        }
    }
}

fn log(timeline: &Timeline, outcome: CommandOutcome) {
    tracing::info!(target: "deskdive::control::owner::timeline", "Voice command timeline {}", timeline.line(outcome));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn marks_are_offsets_from_the_onset_in_order() {
        let mut timelines = Timelines::default();
        let onset = Instant::now();
        tokio::time::advance(Duration::from_millis(200)).await;
        timelines.speech_started(Some(onset));
        tokio::time::advance(Duration::from_millis(600)).await;
        timelines.interim(false);
        tokio::time::advance(Duration::from_millis(400)).await;
        timelines.interim(true);
        let end = Instant::now();
        tokio::time::advance(Duration::from_millis(1300)).await;
        timelines.final_transcript(Some(end));
        timelines.command_started();
        tokio::time::advance(Duration::from_millis(10)).await;
        timelines.turn_started();
        tokio::time::advance(Duration::from_millis(2000)).await;
        timelines.tool_call();
        tokio::time::advance(Duration::from_millis(50)).await;
        timelines.action();
        let line = timelines
            .command
            .as_ref()
            .unwrap()
            .line(CommandOutcome::Completed);
        assert_eq!(
            line,
            "utt=1 speech_start=0 first_interim=+800 first_addressed=+1200 interims=2 speech_end=+1200 \
             final=+2500 turn_start=+2510 first_tool_call=+4510 first_action=+4560 end_to_action=3360 \
             speculative=no outcome=Completed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_utterance_without_a_command_is_not_written_unless_it_speculated() {
        let mut timelines = Timelines::default();
        timelines.speech_started(None);
        timelines.dropped();
        assert!(timelines.heard.is_none() && timelines.command.is_none());
        timelines.speech_started(None);
        timelines.speculating();
        timelines.turn_started();
        assert!(timelines.heard.as_ref().unwrap().turn_start.is_some());
        let mut t = timelines.heard.clone().unwrap();
        t.speculation = Some(Speculation::Abandoned);
        assert!(
            t.line(CommandOutcome::Cancelled)
                .contains("speculation=abandoned")
        );
        timelines.dropped();
        assert!(timelines.heard.is_none());
    }
}
