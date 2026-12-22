//! Jupie: the prototype's orb character as the HUD indicator (`HudStyle::Jupie`).
//!
//! The character is the prototype's own code on a small transparent page
//! that the native backend shows at the orb (`assets/jupie`,
//! `overlay/macos/jupie.rs`). Everything around it is native: the caption
//! pill on the system glass, the quick panel, the input. This module decides
//! what the character shows ([`mood`]), what the caption pill says, and
//! where everything goes ([`geometry`]). Jupie publishes itself as the
//! cards' [`crate::overlay::cards::Indicator`] so message cards stack from
//! the orb, clear of its caption pill and open panel.

pub mod capsule;
pub mod geometry;
pub mod mood;
pub mod motion;
pub mod page;
pub mod told;

pub use told::told;

pub use geometry::{JupieLayout, Side};

use crate::desktop::Rect;
use crate::i18n::MsgKey;
use mood::{Caption, Facts, Situation};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

/// Owner inputs only the character uses, shared with the overlay worker.
#[derive(Debug, Default)]
pub struct Inputs {
    /// The microphone level, 0 to 1.
    pub level: f32,
    /// Characters of reply cards shown since the worker last looked.
    pub reply: usize,
    pub reply_at: Option<Instant>,
    /// A card's question waits for the user's answer.
    pub asking: bool,
    /// Something arrived that the worker has not seen.
    pub changed: bool,
    /// The Jupie face is showing: inputs are worth waking the worker for.
    pub active: bool,
}

/// What the overlay is doing at one instant.
#[derive(Clone, Copy, Debug, Default)]
pub struct View {
    pub stopped: bool,
    pub paused: bool,
    pub running: bool,
    pub compacting: bool,
    pub muted: bool,
    /// The last command failed.
    pub failed: bool,
    /// The live caption shows words.
    pub words: bool,
    /// The live caption is lit (0 neutral to 1 addressed).
    pub tint: f32,
    /// A partial transcript is shown by an older caller.
    pub partial: bool,
    /// The quick panel is open: where the eyes look.
    pub lock: Option<[f32; 2]>,
    /// The overlay is on screen.
    pub visible: bool,
}

/// The caption pill's content.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    /// Nothing: the pill closes.
    None,
    /// The live caption, with this label until the words take its place.
    Words(MsgKey),
    /// A label, with a notice after it.
    Label(MsgKey, Option<String>),
    /// A notice alone.
    Notice(String),
}

/// One frame for the native host.
#[derive(Clone, Debug, PartialEq)]
pub struct CharacterFrame {
    /// The page is shown. False hides it: another face, or no surface.
    pub shown: bool,
    /// The character box in local pixels of the Pill surface.
    pub orb: Rect,
    /// The orb centre in local pixels.
    pub center: (i32, i32),
    /// The caption pill in local pixels and its opacity, for the glass behind it.
    pub capsule: Option<(Rect, f32)>,
    /// Feed the pointer position to the eyes.
    pub follow: bool,
    /// The quick panel opens above the orb: it slides in from below.
    pub panel_up: bool,
    /// Scripts for the page, in order.
    pub scripts: Vec<String>,
    /// Everything the page shows now, for a page that (re)loads.
    pub snapshot: Value,
    /// Where message cards attach while Jupie shows.
    pub indicator: Option<crate::overlay::cards::Indicator>,
}

impl CharacterFrame {
    pub fn hidden() -> Self {
        Self {
            shown: false,
            orb: Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            center: (0, 0),
            capsule: None,
            follow: false,
            panel_up: false,
            scripts: vec![page::script(&json!({ "run": false }))],
            snapshot: json!({ "run": false }),
            indicator: None,
        }
    }

    /// Same place and look on screen: only scripts differ.
    pub fn same_place(&self, other: &Self) -> bool {
        (
            self.shown,
            self.orb,
            self.center,
            self.capsule,
            self.follow,
            self.panel_up,
        ) == (
            other.shown,
            other.orb,
            other.center,
            other.capsule,
            other.follow,
            other.panel_up,
        )
    }

    /// Fold a later frame into this one, keeping every script in order.
    pub fn merge(&mut self, later: Self) {
        let mut scripts = std::mem::take(&mut self.scripts);
        scripts.extend(later.scripts.iter().cloned());
        *self = Self { scripts, ..later };
    }
}

/// What the character and the caption pill show, from frame to frame.
pub struct Character {
    situation: Situation,
    since: Option<Instant>,
    /// A brief label and when it ends; `keep` outlives its situation.
    note: Option<(MsgKey, Instant, bool)>,
    failed: bool,
    failed_at: Option<Instant>,
    heard_until: Option<Instant>,
    /// A reply being told: the next mouth beat and when telling ends.
    telling: Option<(Instant, Instant)>,
    level_sent: f32,
    sent: Option<page::Snapshot>,
    /// The caption text width and the pill's opacity.
    pub width: motion::Tween,
    pub opacity: motion::Tween,
    /// The side the caption grows to; kept while the orb is dragged.
    pub side: Option<Side>,
    /// Orb centre offset from the surface origin when a drag began.
    pub drag_offset: std::cell::Cell<Option<(i32, i32)>>,
    /// The page has been told it is shown.
    pub shown: bool,
    pub reduce_motion: bool,
    pub painter: capsule::Painter,
    /// The last frame sent to the host.
    pub last: Option<CharacterFrame>,
    /// What the caption pill was last painted with.
    pub painted: Option<(u32, u8, Content, Rect)>,
    /// When the face must be painted again without new input: the
    /// [`Character::next_event`] of the last paint.
    pub wake_at: Option<Instant>,
}

impl Default for Character {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            situation: Situation::Waiting,
            since: None,
            note: None,
            failed: false,
            failed_at: None,
            heard_until: None,
            telling: None,
            level_sent: 0.,
            sent: None,
            width: motion::Tween::rest(0., now, motion::WIDTH),
            opacity: motion::Tween::rest(0., now, motion::FADE),
            side: None,
            drag_offset: Default::default(),
            shown: false,
            reduce_motion: false,
            painter: Default::default(),
            last: None,
            painted: None,
            wake_at: None,
        }
    }
}

fn secs(s: f32) -> Duration {
    Duration::from_secs_f32(s)
}

/// The result of one [`Character::update`].
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub situation: Situation,
    /// The message for the page, if anything changed.
    pub message: Option<Value>,
    /// The full state for a page that just (re)loaded.
    pub snapshot: Value,
    /// A brief label still showing.
    pub note: Option<MsgKey>,
    /// Feed the pointer to the eyes.
    pub follow: bool,
}

impl Character {
    pub fn situation(&self) -> Situation {
        self.situation
    }

    /// Advance to `now`. `inputs` gives up the reply characters it holds.
    pub fn update(&mut self, now: Instant, view: &View, inputs: &mut Inputs) -> Step {
        if view.failed && !self.failed {
            self.failed_at = Some(now);
        }
        self.failed = view.failed;
        let reply = std::mem::take(&mut inputs.reply);
        if reply > 0 {
            let at = inputs.reply_at.unwrap_or(now);
            let told = (reply as f32 / mood::REPLY_CHARS_PER_SECOND)
                .clamp(mood::REPLY_MIN_SECONDS, mood::REPLY_MAX_SECONDS);
            let end = self.telling.map_or(at, |(_, end)| end.max(at)) + secs(told);
            self.telling = Some((now, end.min(now + secs(mood::REPLY_MAX_SECONDS))));
        }
        // A beat now, while the reply is told.
        let beat = match self.telling {
            Some((next, end)) if now >= next && now < end => {
                self.telling = Some((now + secs(mood::REPLY_BEAT_SECONDS), end));
                true
            }
            _ => false,
        };
        let level = inputs.level.clamp(0., 1.);
        if level >= mood::HEARD_LEVEL && !view.muted {
            self.heard_until = Some(now + secs(mood::HEARD_TAIL_SECONDS));
        }
        inputs.changed = false;
        let before = |at: Option<Instant>| at.is_some_and(|at| now < at);
        let facts = Facts {
            stopped: view.stopped,
            paused: view.paused,
            failing: self
                .failed_at
                .is_some_and(|at| now < at + secs(mood::FAILED_SECONDS)),
            replying: before(
                self.telling
                    .map(|(_, end)| end + secs(mood::REPLY_TAIL_SECONDS)),
            ),
            asking: inputs.asking,
            running: view.running,
            compacting: view.compacting,
            muted: view.muted,
            addressed: view.tint > 0.01 && (view.words || view.partial),
            hearing: view.words || view.partial || before(self.heard_until),
        };
        let situation = mood::classify(facts);
        let mut cue = None;
        if situation != self.situation || self.since.is_none() {
            if self.note.is_some_and(|(_, _, keep)| !keep) {
                self.note = None;
            }
            let look = situation.look();
            // The first frame describes the moment, it does not react to it,
            // and the wake word is acknowledged as it is heard, not again
            // when its caption is still up after the command.
            let heard = !matches!(situation, Situation::Woken)
                || matches!(self.situation, Situation::Waiting | Situation::Hearing);
            if self.since.is_some() && heard {
                cue = look.cue;
            }
            if let Caption::Label {
                key,
                seconds: Some(s),
                keep,
            } = look.caption
            {
                let key = key.unwrap_or(match situation {
                    Situation::Stopped => MsgKey::StatusStopped,
                    _ => MsgKey::StatusReady,
                });
                self.note = Some((key, now + secs(s), keep));
            }
            self.situation = situation;
            self.since = Some(now);
        }
        if self.note.is_some_and(|(_, until, _)| now >= until) {
            self.note = None;
        }
        let look = situation.look();
        let snapshot = page::Snapshot {
            mood: page::Mood {
                s: look.pose.name(),
                auto: look.behaviours,
                blinks: look.blinks,
                follow: look.follow,
                hold: look.face,
                dim: page::round(look.dim),
                level: look.drive.name(),
                rest: look.rest,
            },
            lock: view.lock.map(|[x, y]| [page::round(x), page::round(y)]),
            run: view.visible,
        };
        let mut message = snapshot
            .changes(self.sent.as_ref())
            .unwrap_or_else(|| json!({}));
        let out = message.as_object_mut().unwrap();
        // The prototype blinks as its menu opens (`setMenu`).
        let menu =
            snapshot.lock.is_some() && self.sent.as_ref().is_some_and(|sent| sent.lock.is_none());
        if let Some(cue) = cue.or(menu.then_some("menu")) {
            out.insert("cue".into(), json!(cue));
        }
        let level = if look.drive == mood::Drive::Voice && !view.muted {
            level
        } else {
            0.
        };
        if (level - self.level_sent).abs() > 0.015 || (level == 0. && self.level_sent != 0.) {
            out.insert("level".into(), json!(page::round(level)));
            self.level_sent = level;
        }
        if beat && look.drive == mood::Drive::Reply {
            out.insert("reply".into(), json!(12));
        }
        let message = (!out.is_empty()).then_some(message);
        self.sent = Some(snapshot.clone());
        let mut full = snapshot.full();
        full["level"] = json!(page::round(self.level_sent.max(0.)));
        Step {
            situation,
            message,
            snapshot: full,
            note: self.note.map(|(k, _, _)| k),
            follow: look.follow && look.pose == mood::Pose::Idle,
        }
    }

    /// Forget what the page was told: the next update sends everything.
    pub fn resend(&mut self) {
        self.sent = None;
        self.level_sent = -1.;
    }

    /// What the caption pill shows. `label` is the overlay's own label for
    /// the state; `notice` a notice the overlay shows; `words` whether the
    /// live caption has anything to draw.
    pub fn content(&self, label: MsgKey, notice: Option<&str>, words: bool) -> Content {
        let notice = notice.map(str::trim).filter(|n| !n.is_empty());
        let look = self.situation.look();
        match look.caption {
            // Heard words stay while work starts, then the label takes over.
            _ if words && !matches!(self.situation, Situation::Replying | Situation::Stopped) => {
                Content::Words(match look.caption {
                    Caption::Words(key) => key,
                    _ => label,
                })
            }
            _ if self.note.is_some() => {
                Content::Label(self.note.unwrap().0, notice.map(str::to_owned))
            }
            Caption::Words(key) => Content::Words(key),
            Caption::Label {
                seconds: None, key, ..
            } => Content::Label(key.unwrap_or(label), notice.map(str::to_owned)),
            _ => notice.map_or(Content::None, |n| Content::Notice(n.to_owned())),
        }
    }

    /// When something changes next without new input.
    pub fn next_event(&self, now: Instant) -> Option<Instant> {
        let ends = [
            self.note.map(|(_, until, _)| until),
            self.failed_at.map(|at| at + secs(mood::FAILED_SECONDS)),
            self.telling.map(|(next, end)| next.min(end)),
            self.telling
                .map(|(_, end)| end + secs(mood::REPLY_TAIL_SECONDS)),
            self.heard_until,
        ];
        let mut next = ends.into_iter().flatten().filter(|&at| at > now).min();
        if self.width.moving(now) || self.opacity.moving(now) {
            let frame = now + Duration::from_nanos(16_666_667);
            next = Some(next.map_or(frame, |n| n.min(frame)));
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(c: &mut Character, now: Instant, view: View) -> Step {
        c.update(now, &view, &mut Inputs::default())
    }

    fn visible() -> View {
        View {
            visible: true,
            ..View::default()
        }
    }

    #[test]
    fn first_frame_sends_everything_then_only_changes() {
        let mut c = Character::default();
        let t = Instant::now();
        let s = step(&mut c, t, visible());
        assert_eq!(s.situation, Situation::Waiting);
        let m = s.message.unwrap();
        assert_eq!(m["mood"]["s"], "idle");
        assert_eq!(m["mood"]["auto"], true);
        assert_eq!(m["run"], true);
        assert!(m.get("cue").is_none(), "no reaction to the first frame");
        assert_eq!(step(&mut c, t, visible()).message, None);
        c.resend();
        assert!(
            step(&mut c, t, visible())
                .message
                .unwrap()
                .get("mood")
                .is_some()
        );
    }

    #[test]
    fn wake_word_acknowledges_once() {
        let mut c = Character::default();
        let t = Instant::now();
        step(&mut c, t, visible());
        let hearing = View {
            words: true,
            ..visible()
        };
        let s = step(&mut c, t, hearing);
        assert_eq!(s.situation, Situation::Hearing);
        assert_eq!(s.message.unwrap()["mood"]["s"], "listening");
        let woken = View {
            tint: 0.3,
            ..hearing
        };
        let s = step(&mut c, t, woken);
        assert_eq!(s.situation, Situation::Woken);
        assert_eq!(s.message.unwrap()["cue"], "ack");
        assert_eq!(
            step(
                &mut c,
                t,
                View {
                    tint: 1.,
                    ..hearing
                }
            )
            .message,
            None
        );
        // The command runs and ends with its caption still up: no second ack.
        step(
            &mut c,
            t,
            View {
                running: true,
                ..woken
            },
        );
        let s = step(&mut c, t, woken);
        assert_eq!(s.situation, Situation::Woken);
        assert!(s.message.unwrap().get("cue").is_none());
    }

    #[test]
    fn voice_level_moves_listening_only() {
        let mut c = Character::default();
        let t = Instant::now();
        step(&mut c, t, visible());
        let mut inputs = Inputs {
            level: 0.5,
            ..Inputs::default()
        };
        let s = c.update(t, &visible(), &mut inputs);
        // A voice alone counts as speech being heard.
        assert_eq!(s.situation, Situation::Hearing);
        assert_eq!(s.message.unwrap()["level"], 0.5);
        // Tiny changes are not sent.
        inputs.level = 0.505;
        assert!(c.update(t, &visible(), &mut inputs).message.is_none());
        // Quiet: still listening for the tail, then waiting.
        inputs.level = 0.;
        let s = c.update(t + secs(0.5), &visible(), &mut inputs);
        assert_eq!(s.situation, Situation::Hearing);
        assert_eq!(s.message.unwrap()["level"], 0.);
        let s = c.update(t + secs(1.4), &visible(), &mut inputs);
        assert_eq!(s.situation, Situation::Waiting);
        // Muted: the level is ignored.
        inputs.level = 0.9;
        let s = c.update(
            t + secs(2.),
            &View {
                muted: true,
                ..visible()
            },
            &mut inputs,
        );
        assert_eq!(s.situation, Situation::Muted);
        assert!(s.message.is_none_or(|m| m.get("level").is_none()));
    }

    #[test]
    fn reply_cards_are_told_then_settle() {
        let mut c = Character::default();
        let t = Instant::now();
        step(&mut c, t, visible());
        let mut inputs = Inputs {
            reply: 50,
            reply_at: Some(t),
            ..Inputs::default()
        };
        let s = c.update(t, &visible(), &mut inputs);
        assert_eq!(s.situation, Situation::Replying);
        let m = s.message.unwrap();
        assert_eq!(
            (m["mood"]["s"].as_str(), m["reply"].as_u64()),
            (Some("speaking"), Some(12))
        );
        assert_eq!(m["mood"]["level"], "reply");
        assert_eq!(inputs.reply, 0);
        // 50 characters are told for 2 s, a beat every 0.24 s.
        let beat = secs(mood::REPLY_BEAT_SECONDS);
        assert_eq!(c.next_event(t), Some(t + beat));
        assert!(step(&mut c, t + beat / 2, visible()).message.is_none());
        assert_eq!(
            step(&mut c, t + beat, visible()).message.unwrap()["reply"],
            12
        );
        let s = step(&mut c, t + secs(2.1), visible());
        assert_eq!(
            s.situation,
            Situation::Replying,
            "the speaking pose settles"
        );
        assert!(s.message.is_none_or(|m| m.get("reply").is_none()));
        assert_eq!(
            step(&mut c, t + secs(2.9), visible()).situation,
            Situation::Waiting
        );
        // A long card is told for at most 4 s.
        let t2 = t + secs(3.);
        let mut inputs = Inputs {
            reply: 5000,
            reply_at: Some(t2),
            ..Inputs::default()
        };
        c.update(t2, &visible(), &mut inputs);
        assert_eq!(
            step(&mut c, t2 + secs(4.7), visible()).situation,
            Situation::Replying
        );
        assert_eq!(
            step(&mut c, t2 + secs(4.9), visible()).situation,
            Situation::Waiting
        );
    }

    #[test]
    fn failure_reacts_briefly_and_keeps_its_label() {
        let mut c = Character::default();
        let t = Instant::now();
        step(&mut c, t, visible());
        let failed = View {
            failed: true,
            ..visible()
        };
        let s = step(&mut c, t, failed);
        assert_eq!(s.situation, Situation::Failed);
        assert_eq!(s.message.unwrap()["cue"], "unhappy");
        assert_eq!(
            c.content(MsgKey::StatusReady, None, false),
            Content::Label(MsgKey::CliLabelError, None)
        );
        // After the reaction: idle, the label stays until 3 s.
        let s = step(&mut c, t + secs(2.), failed);
        assert_eq!(s.situation, Situation::Waiting);
        assert_eq!(s.note, Some(MsgKey::CliLabelError));
        let s = step(&mut c, t + secs(3.1), failed);
        assert_eq!(s.note, None);
        assert_eq!(c.content(MsgKey::StatusReady, None, false), Content::None);
        // Still failed: no second reaction.
        assert!(step(&mut c, t + secs(4.), failed).message.is_none());
    }

    #[test]
    fn paused_holds_sleepy_and_stopped_rests_dimmed() {
        let mut c = Character::default();
        let t = Instant::now();
        step(&mut c, t, visible());
        let m = step(
            &mut c,
            t,
            View {
                paused: true,
                ..visible()
            },
        )
        .message
        .unwrap();
        assert_eq!(m["mood"]["hold"], "sleepy");
        assert_eq!(m["mood"]["auto"], false);
        assert_eq!(m["mood"]["blinks"], true);
        assert_eq!(
            c.content(MsgKey::StatusPausedShort, None, false),
            Content::Label(MsgKey::StatusPausedShort, None)
        );
        let m = step(
            &mut c,
            t,
            View {
                stopped: true,
                ..visible()
            },
        )
        .message
        .unwrap();
        assert_eq!(m["mood"]["hold"], "resting");
        assert_eq!(m["mood"]["dim"], 0.55);
        assert_eq!(m["mood"]["rest"], true);
        assert_eq!(
            c.content(MsgKey::StatusStopped, None, false),
            Content::Label(MsgKey::StatusStopped, None)
        );
        step(
            &mut c,
            t + secs(2.5),
            View {
                stopped: true,
                ..visible()
            },
        );
        assert_eq!(c.content(MsgKey::StatusStopped, None, false), Content::None);
    }

    #[test]
    fn running_shows_the_words_then_the_phase() {
        let mut c = Character::default();
        let t = Instant::now();
        step(&mut c, t, visible());
        let s = step(
            &mut c,
            t,
            View {
                running: true,
                words: true,
                ..visible()
            },
        );
        assert_eq!(s.situation, Situation::Running);
        assert_eq!(s.message.unwrap()["mood"]["s"], "thinking");
        assert_eq!(
            c.content(MsgKey::PhaseClicking, None, true),
            Content::Words(MsgKey::PhaseClicking)
        );
        assert_eq!(
            c.content(MsgKey::PhaseClicking, None, false),
            Content::Label(MsgKey::PhaseClicking, None)
        );
        let s = step(
            &mut c,
            t,
            View {
                running: true,
                compacting: true,
                ..visible()
            },
        );
        assert_eq!(s.situation, Situation::Compacting);
        assert_eq!(
            c.content(
                MsgKey::PhaseCompacting,
                Some("  Compacted 12 turns "),
                false
            ),
            Content::Label(MsgKey::PhaseCompacting, Some("Compacted 12 turns".into()))
        );
        // Waiting shows nothing, or a notice alone.
        step(&mut c, t, visible());
        assert_eq!(c.content(MsgKey::StatusReady, None, false), Content::None);
        assert_eq!(
            c.content(MsgKey::StatusReady, Some("Done"), false),
            Content::Notice("Done".into())
        );
    }

    #[test]
    fn muted_says_mic_off_for_a_moment() {
        let mut c = Character::default();
        let t = Instant::now();
        step(&mut c, t, visible());
        step(
            &mut c,
            t,
            View {
                muted: true,
                ..visible()
            },
        );
        assert_eq!(
            c.content(MsgKey::StatusMicMuted, None, false),
            Content::Label(MsgKey::StatusMicMuted, None)
        );
        step(
            &mut c,
            t + secs(3.),
            View {
                muted: true,
                ..visible()
            },
        );
        assert_eq!(
            c.content(MsgKey::StatusMicMuted, None, false),
            Content::None
        );
        // Unmuting clears a label still showing.
        step(
            &mut c,
            t + secs(4.),
            View {
                muted: false,
                ..visible()
            },
        );
        step(
            &mut c,
            t + secs(5.),
            View {
                muted: true,
                ..visible()
            },
        );
        step(
            &mut c,
            t + secs(5.5),
            View {
                muted: false,
                ..visible()
            },
        );
        assert_eq!(
            c.content(MsgKey::StatusListening, None, false),
            Content::None
        );
    }

    #[test]
    fn menu_gaze_and_visibility_reach_the_page() {
        let mut c = Character::default();
        let t = Instant::now();
        step(&mut c, t, visible());
        let m = step(
            &mut c,
            t,
            View {
                lock: Some([0.4, 1.]),
                ..visible()
            },
        )
        .message
        .unwrap();
        assert_eq!(m, json!({ "lock": [0.4, 1.0], "cue": "menu" }));
        let m = step(
            &mut c,
            t,
            View {
                lock: Some([0.5, 1.]),
                ..visible()
            },
        )
        .message
        .unwrap();
        assert_eq!(m, json!({ "lock": [0.5, 1.0] }), "blinks once as it opens");
        let m = step(
            &mut c,
            t,
            View {
                lock: None,
                visible: false,
                ..View::default()
            },
        )
        .message
        .unwrap();
        assert_eq!(m, json!({ "lock": null, "run": false }));
    }

    #[test]
    fn frames_merge_in_order() {
        let mut a = CharacterFrame::hidden();
        let mut b = CharacterFrame::hidden();
        b.shown = true;
        b.scripts = vec!["b".into()];
        assert!(!a.same_place(&b));
        a.merge(b.clone());
        assert!(a.shown);
        assert_eq!(a.scripts.len(), 2);
        assert_eq!(a.scripts[1], "b");
        assert!(a.same_place(&b));
    }
}
