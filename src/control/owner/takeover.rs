//! Fork: the user taking the desktop back from a running command.
//!
//! A click, a key, a scroll or Escape always pauses the session. Pointer
//! motion pauses it as `[control] pointer_takeover` says. The Pill then says
//! in plain words why it paused, and the command is kept: Resume, or a wake
//! word followed by "continue", carries it on. A command the brain had
//! already read goes back to it with a note to continue; one it never got
//! (paused while the screenshot was being taken) is simply started again.
use std::collections::VecDeque;

use super::*;
use crate::config::PointerTakeover;

/// `deliberate`: the pointer travels this far, start to end, within
/// `DELIBERATE_WINDOW`. The commands lost live were single 8 to 10 px
/// deltas; a hand settling on the mouse makes a few small deltas that
/// partly cancel; a bump is one or two. Reaching for something moves the
/// pointer at 600 px/s or more (physical pixels), well past 150 px in half
/// a second, and the click that usually follows pauses in any mode.
const DELIBERATE_PX: f64 = 150.0;
const DELIBERATE_WINDOW: Duration = Duration::from_millis(500);

/// What the user did that paused the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Takeover {
    Motion,
    Button,
    Scroll,
    Key,
    Escape,
}

impl Takeover {
    fn did(self) -> &'static str {
        match self {
            Self::Motion => "You moved the mouse",
            Self::Button => "You clicked",
            Self::Scroll => "You scrolled",
            Self::Key => "You pressed a key",
            Self::Escape => "You pressed Escape",
        }
    }

    fn by(self) -> &'static str {
        match self {
            Self::Motion => "moving the mouse",
            Self::Button => "clicking",
            Self::Scroll => "scrolling",
            Self::Key => "pressing a key",
            Self::Escape => "pressing Escape",
        }
    }
}

/// A command the user paused, kept for Resume or "continue".
#[derive(Clone, Debug)]
pub(super) struct PausedTask {
    text: String,
    origin: CommandOrigin,
    /// The brain had read it, so it continues rather than starts over.
    delivered: bool,
    cause: Takeover,
}

/// Physical pointer motion of the last `DELIBERATE_WINDOW`.
#[derive(Default)]
pub(super) struct PointerTravel(VecDeque<(Instant, f64, f64)>);

impl PointerTravel {
    /// Start-to-end travel of the window after this delta.
    fn push(&mut self, at: Instant, dx: f64, dy: f64) -> f64 {
        self.0.push_back((at, dx, dy));
        while self
            .0
            .front()
            .is_some_and(|(then, ..)| at.saturating_duration_since(*then) > DELIBERATE_WINDOW)
        {
            self.0.pop_front();
        }
        let (x, y) = self
            .0
            .iter()
            .fold((0.0, 0.0), |(x, y), (_, dx, dy)| (x + dx, y + dy));
        x.hypot(y)
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

/// Fork: mouse buttons pressed on DeskDive's own windows (the Pill, Jupie's
/// orb, the quick panel, a card) and still held. Pointer motion meanwhile
/// drags DeskDive's window, it does not take the desktop back.
#[derive(Default)]
pub(super) struct OverlayDrag(u8);

impl OverlayDrag {
    pub(super) fn button(&mut self, button: MouseButton, pressed: bool, on_overlay: bool) {
        let bit = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
        };
        // A press elsewhere also ends a hold whose release went missing.
        if pressed && on_overlay {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }

    pub(super) fn held(&self) -> bool {
        self.0 != 0
    }
}

/// "continue", "go on", "המשך", alone after the wake word.
fn continue_word(command: &str) -> bool {
    let words: Vec<String> = command
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .filter(|w| !matches!(w.as_str(), "please" | "בבקשה"))
        .collect();
    matches!(
        words
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice(),
        ["continue"]
            | ["go", "on"]
            | ["keep", "going"]
            | ["carry", "on"]
            | ["resume"]
            | ["המשך"]
            | ["תמשיך"]
            | ["תמשיכי"]
            | ["להמשיך"]
            | ["תמשיך", "בעבודה"]
    )
}

impl Owner {
    /// Whether this physical pointer delta takes the desktop back from a
    /// running command.
    pub(super) fn pointer_takes_over(&mut self, at: Instant, dx: f64, dy: f64) -> bool {
        match self.config.pointer_takeover {
            PointerTakeover::Any => dx.hypot(dy) > self.config.deadband_px,
            PointerTakeover::Never => false,
            PointerTakeover::Deliberate => self.pointer_travel.push(at, dx, dy) >= DELIBERATE_PX,
        }
    }

    /// Pauses for physical input: keeps the command, never counts as a
    /// failure, and tells the user why and how to go on.
    pub(super) async fn pause_for_takeover(&mut self, cause: Takeover) {
        let task = self
            .hud_command
            .clone()
            .filter(|_| !self.instant_turn && matches!(self.status.state, Running | Reviewing))
            .zip(self.command_origin)
            .filter(|(_, origin)| {
                matches!(
                    origin,
                    CommandOrigin::CommittedSpeech
                        | CommandOrigin::LocalText
                        | CommandOrigin::Cli
                        | CommandOrigin::Tui
                )
            })
            .map(|(text, origin)| PausedTask {
                text: text.to_string(),
                origin,
                delivered: self.dialogue.as_ref().is_some_and(|brain| !brain.dormant),
                cause,
            });
        tracing::info!(
            cause = cause.did(),
            kept = task.as_ref().map(|t| t.text.as_str()).unwrap_or_default(),
            delivered = task.as_ref().is_some_and(|t| t.delivered),
            "Session paused: physical input took over"
        );
        let _ = self.interrupt(Paused).await;
        self.pointer_travel.clear();
        // After the "Paused" label and before the Resume button, at most
        // about 45 characters fit before the Pill ellipsizes.
        let wake = self
            .config
            .wake_words
            .first()
            .filter(|_| self.config.wake_enabled);
        let notice = match (&task, wake) {
            (None, _) => format!("{}.", cause.did()),
            (Some(_), Some(wake)) => {
                let mut wake = wake.trim().chars();
                let wake: String = wake
                    .next()
                    .into_iter()
                    .flat_map(char::to_uppercase)
                    .chain(wake)
                    .collect();
                format!("{}. Say \u{201c}{wake}, continue\u{201d}", cause.did())
            }
            (Some(_), None) => format!("{}. Press Resume to go on", cause.did()),
        };
        self.paused_task = task;
        if self.status.state == Paused {
            self.feedback().send(HudCueKind::Notice(notice));
        }
    }

    /// What a wake-word command heard while paused runs: "continue" carries
    /// on the paused command; anything else replaces it.
    pub(super) fn continuation(&mut self, command: String) -> String {
        match self.paused_task.take() {
            Some(task) if continue_word(&command) => {
                tracing::info!(command = %task.text, "Continuing the paused command");
                task.prompt()
            }
            _ => command,
        }
    }

    /// Resume carries on the command physical input paused, if any.
    pub(super) async fn resume_paused_task(&mut self) {
        let Some(task) = self.paused_task.take() else {
            return;
        };
        tracing::info!(command = %task.text, "Resumed: continuing the paused command");
        let origin = task.origin;
        let prompt = task.prompt();
        self.command(origin, prompt, None).await;
    }
}

impl PausedTask {
    /// The brain's next message: the command itself when it never read it,
    /// otherwise a note to carry it on.
    fn prompt(self) -> String {
        if self.delivered {
            format!(
                "(The user paused you by {} and now asks you to continue. Carry on with their request: \"{}\". The screen may have changed since; look before you act.)",
                self.cause.by(),
                self.text
            )
        } else {
            self.text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continue_words_alone_carry_on_the_paused_command() {
        for word in [
            "continue.",
            "Continue please",
            "go on!",
            "keep going",
            "המשך",
            "תמשיך בבקשה.",
        ] {
            assert!(continue_word(word), "{word}");
        }
        for other in [
            "continue with the next file",
            "open mail",
            "",
            "don't continue",
        ] {
            assert!(!continue_word(other), "{other}");
        }
    }

    #[test]
    fn deliberate_travel_counts_start_to_end_within_half_a_second() {
        let mut travel = PointerTravel::default();
        let t = Instant::now();
        // A bump and a settling hand: small deltas that cancel.
        assert!(travel.push(t, 9.0, 2.0) < DELIBERATE_PX);
        for i in 0..40 {
            let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
            assert!(
                travel.push(t + Duration::from_millis(10 * i), 8.0 * sign, 3.0 * sign)
                    < DELIBERATE_PX
            );
        }
        travel.clear();
        // A slow drift: 20 px every 100 ms never adds up within the window.
        for i in 0..30 {
            assert!(travel.push(t + Duration::from_millis(100 * i), 20.0, 0.0) < DELIBERATE_PX);
        }
        travel.clear();
        // Reaching across: 30 px every 16 ms passes 150 px in under 0.1 s.
        let reached = (0..10).position(|i| {
            travel.push(t + Duration::from_millis(16 * i), 30.0, 5.0) >= DELIBERATE_PX
        });
        assert_eq!(reached, Some(4));
    }
}
