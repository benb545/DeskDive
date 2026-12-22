//! What Jupie shows in each overlay situation.
//!
//! This is a table, not logic: change a row of [`TABLE`] to change how Jupie
//! reacts. The prototype defines the four poses and the idle behaviours;
//! every row marked `prototype: false` combines them in a way the prototype
//! does not show and is a proposal.

use crate::i18n::MsgKey;

/// The prototype's four states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pose {
    Idle,
    Listening,
    Thinking,
    Speaking,
}

impl Pose {
    /// The name the character page knows the pose by.
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Listening => "listening",
            Self::Thinking => "thinking",
            Self::Speaking => "speaking",
        }
    }
}

/// What moves the mouth and the aura.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drive {
    None,
    /// The microphone level.
    Voice,
    /// A reply being shown, word by word.
    Reply,
}

impl Drive {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Voice => "voice",
            Self::Reply => "reply",
        }
    }
}

/// The situations of the overlay that Jupie tells apart, most urgent first
/// in [`Situation::ALL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Situation {
    /// Session stopped.
    Stopped,
    /// Session paused.
    Paused,
    /// A command just failed: a short reaction.
    Failed,
    /// A text reply is being shown.
    Replying,
    /// A card's question waits for the user's answer.
    Asking,
    /// The conversation is being compacted.
    Compacting,
    /// Any action phase of a running command.
    Running,
    /// The microphone is muted.
    Muted,
    /// The wake word was recognised in the speech being heard.
    Woken,
    /// Speech is being heard.
    Hearing,
    /// Waiting for the wake word.
    Waiting,
}

/// What the caption pill says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Caption {
    /// Nothing: the pill closes.
    None,
    /// The live caption of the speech, and this label until the first word.
    Words(MsgKey),
    /// A label: the overlay's own label for the state when `key` is None.
    /// With `seconds`, only that long after the situation starts; `keep`
    /// lets it outlive a short situation.
    Label {
        key: Option<MsgKey>,
        seconds: Option<f32>,
        keep: bool,
    },
}

/// How Jupie looks in one situation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub pose: Pose,
    /// The prototype's idle behaviours: blinks in every pose; faces, ring
    /// spins and laughs in the idle pose.
    pub behaviours: bool,
    /// Blink now and then while the behaviours are off.
    pub blinks: bool,
    /// The eyes follow the pointer (the prototype does this when idle).
    pub follow: bool,
    /// A face held for the whole situation: a prototype face or one of the
    /// page's own (`resting`, `unhappy`).
    pub face: Option<&'static str>,
    /// Opacity of the whole character.
    pub dim: f32,
    pub drive: Drive,
    /// Nothing happens: the page may draw at its rest frame rate.
    pub rest: bool,
    /// A one-shot reaction on entering the situation.
    pub cue: Option<&'static str>,
    pub caption: Caption,
    /// The prototype shows exactly this; false marks a proposal.
    pub prototype: bool,
}

const IDLE: Look = Look {
    pose: Pose::Idle,
    behaviours: true,
    blinks: false,
    follow: true,
    face: None,
    dim: 1.,
    drive: Drive::None,
    rest: false,
    cue: None,
    caption: Caption::None,
    prototype: true,
};

/// One row per situation. Edit here.
pub const TABLE: [(Situation, Look); 11] = [
    // Waiting for the wake word: the prototype's idle with its behaviours.
    (Situation::Waiting, IDLE),
    // Speech is heard: listening, the aura and mouth follow the voice.
    (
        Situation::Hearing,
        Look {
            pose: Pose::Listening,
            drive: Drive::Voice,
            caption: Caption::Words(MsgKey::StatusListening),
            ..IDLE
        },
    ),
    // The wake word: listening, plus a double blink and a sparkle burst.
    (
        Situation::Woken,
        Look {
            pose: Pose::Listening,
            drive: Drive::Voice,
            cue: Some("ack"),
            caption: Caption::Words(MsgKey::StatusListening),
            prototype: false,
            ..IDLE
        },
    ),
    // Every action phase: thinking, with the phase as the label.
    (
        Situation::Running,
        Look {
            pose: Pose::Thinking,
            caption: Caption::Label {
                key: None,
                seconds: None,
                keep: false,
            },
            ..IDLE
        },
    ),
    (
        Situation::Compacting,
        Look {
            pose: Pose::Thinking,
            caption: Caption::Label {
                key: None,
                seconds: None,
                keep: false,
            },
            prototype: false,
            ..IDLE
        },
    ),
    // A reply card: speaking, the mouth moves while it is told.
    (
        Situation::Replying,
        Look {
            pose: Pose::Speaking,
            drive: Drive::Reply,
            prototype: false,
            ..IDLE
        },
    ),
    // A card's question waits for the user: listening, since the answer
    // is spoken or clicked. The prototype has no look for this.
    (
        Situation::Asking,
        Look {
            pose: Pose::Listening,
            drive: Drive::Voice,
            caption: Caption::Words(MsgKey::StatusListening),
            prototype: false,
            ..IDLE
        },
    ),
    // Paused: idle with the sleepy face held and slow blinks.
    (
        Situation::Paused,
        Look {
            behaviours: false,
            blinks: true,
            follow: false,
            face: Some("sleepy"),
            caption: Caption::Label {
                key: None,
                seconds: None,
                keep: false,
            },
            prototype: false,
            ..IDLE
        },
    ),
    // Stopped: idle, dimmed, eyes resting.
    (
        Situation::Stopped,
        Look {
            behaviours: false,
            follow: false,
            face: Some("resting"),
            dim: 0.55,
            rest: true,
            caption: Caption::Label {
                key: None,
                seconds: Some(2.),
                keep: false,
            },
            prototype: false,
            ..IDLE
        },
    ),
    // A failed command: a short unhappy reaction, then idle with the label.
    (
        Situation::Failed,
        Look {
            behaviours: false,
            follow: false,
            cue: Some("unhappy"),
            caption: Caption::Label {
                key: Some(MsgKey::CliLabelError),
                seconds: Some(3.),
                keep: true,
            },
            prototype: false,
            ..IDLE
        },
    ),
    // Muted: idle, and "Mic off" for a moment.
    (
        Situation::Muted,
        Look {
            caption: Caption::Label {
                key: Some(MsgKey::StatusMicMuted),
                seconds: Some(2.5),
                keep: false,
            },
            prototype: false,
            ..IDLE
        },
    ),
];

/// How long the unhappy reaction to a failed command lasts.
pub const FAILED_SECONDS: f32 = 1.6;
/// A reply keeps the speaking pose this long after its last words.
pub const REPLY_TAIL_SECONDS: f32 = 0.8;
/// A reply card is told at this pace, between the bounds below.
pub const REPLY_CHARS_PER_SECOND: f32 = 25.;
pub const REPLY_MIN_SECONDS: f32 = 1.;
pub const REPLY_MAX_SECONDS: f32 = 4.;
/// While it is told, the mouth gets a syllable burst this often.
pub const REPLY_BEAT_SECONDS: f32 = 0.24;
/// A voice this loud counts as speech being heard.
pub const HEARD_LEVEL: f32 = 0.08;
/// Heard speech keeps the listening pose this long after it falls quiet.
pub const HEARD_TAIL_SECONDS: f32 = 0.8;

impl Situation {
    pub const ALL: [Situation; 11] = [
        Self::Stopped,
        Self::Paused,
        Self::Failed,
        Self::Replying,
        Self::Asking,
        Self::Compacting,
        Self::Running,
        Self::Muted,
        Self::Woken,
        Self::Hearing,
        Self::Waiting,
    ];

    pub fn look(self) -> &'static Look {
        &TABLE
            .iter()
            .find(|(s, _)| *s == self)
            .expect("every situation has a row")
            .1
    }
}

/// Facts about the overlay at one instant, the input of [`classify`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Facts {
    pub stopped: bool,
    pub paused: bool,
    /// Within [`FAILED_SECONDS`] of a failed command.
    pub failing: bool,
    /// Within [`REPLY_TAIL_SECONDS`] of reply text being shown.
    pub replying: bool,
    /// A card's question is open.
    pub asking: bool,
    pub running: bool,
    pub compacting: bool,
    pub muted: bool,
    /// The live caption is lit: the wake word was recognised.
    pub addressed: bool,
    /// Speech is being heard: caption words, a partial transcript or a voice.
    pub hearing: bool,
}

/// The situation for a set of facts: the first of [`Situation::ALL`] that holds.
pub fn classify(f: Facts) -> Situation {
    Situation::ALL
        .into_iter()
        .find(|s| match s {
            Situation::Stopped => f.stopped,
            Situation::Paused => f.paused,
            Situation::Failed => f.failing,
            Situation::Replying => f.replying,
            Situation::Asking => f.asking,
            Situation::Compacting => f.running && f.compacting,
            Situation::Running => f.running,
            Situation::Muted => f.muted,
            Situation::Woken => f.addressed,
            Situation::Hearing => f.hearing,
            Situation::Waiting => true,
        })
        .unwrap_or(Situation::Waiting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_situation_has_exactly_one_row() {
        for s in Situation::ALL {
            assert_eq!(
                TABLE.iter().filter(|(row, _)| *row == s).count(),
                1,
                "{s:?}"
            );
        }
        assert_eq!(TABLE.len(), Situation::ALL.len());
    }

    #[test]
    fn the_starting_table() {
        use Pose::*;
        let pose = |s: Situation| s.look().pose;
        assert_eq!(pose(Situation::Waiting), Idle);
        assert!(Situation::Waiting.look().behaviours);
        assert_eq!(pose(Situation::Hearing), Listening);
        assert_eq!(Situation::Hearing.look().drive, Drive::Voice);
        assert_eq!(pose(Situation::Woken), Listening);
        assert_eq!(Situation::Woken.look().cue, Some("ack"));
        assert_eq!(pose(Situation::Running), Thinking);
        assert_eq!(pose(Situation::Compacting), Thinking);
        assert_eq!(pose(Situation::Replying), Speaking);
        assert_eq!(Situation::Replying.look().drive, Drive::Reply);
        assert_eq!(pose(Situation::Asking), Listening);
        assert_eq!(Situation::Asking.look().drive, Drive::Voice);
        assert_eq!(pose(Situation::Paused), Idle);
        assert_eq!(Situation::Paused.look().face, Some("sleepy"));
        assert!(!Situation::Paused.look().behaviours);
        let stopped = Situation::Stopped.look();
        assert_eq!((stopped.pose, stopped.face), (Idle, Some("resting")));
        assert!(stopped.dim < 1. && stopped.rest);
        let failed = Situation::Failed.look();
        assert_eq!((failed.pose, failed.cue), (Idle, Some("unhappy")));
        assert!(matches!(
            failed.caption,
            Caption::Label {
                keep: true,
                seconds: Some(_),
                ..
            }
        ));
        assert_eq!(pose(Situation::Muted), Idle);
        // Only the poses and behaviours the prototype shows are marked as its own.
        let own: Vec<_> = TABLE
            .iter()
            .filter(|(_, l)| l.prototype)
            .map(|(s, _)| *s)
            .collect();
        assert_eq!(
            own,
            [Situation::Waiting, Situation::Hearing, Situation::Running]
        );
    }

    #[test]
    fn urgent_situations_win() {
        let all = Facts {
            stopped: true,
            paused: true,
            failing: true,
            replying: true,
            asking: true,
            running: true,
            compacting: true,
            muted: true,
            addressed: true,
            hearing: true,
        };
        let mut f = all;
        assert_eq!(classify(f), Situation::Stopped);
        f.stopped = false;
        assert_eq!(classify(f), Situation::Paused);
        f.paused = false;
        assert_eq!(classify(f), Situation::Failed);
        f.failing = false;
        assert_eq!(classify(f), Situation::Replying);
        f.replying = false;
        assert_eq!(classify(f), Situation::Asking);
        f.asking = false;
        assert_eq!(classify(f), Situation::Compacting);
        f.compacting = false;
        assert_eq!(classify(f), Situation::Running);
        f.running = false;
        assert_eq!(classify(f), Situation::Muted);
        f.muted = false;
        assert_eq!(classify(f), Situation::Woken);
        f.addressed = false;
        assert_eq!(classify(f), Situation::Hearing);
        f.hearing = false;
        assert_eq!(classify(f), Situation::Waiting);
        // Compacting is a running phase only.
        assert_eq!(
            classify(Facts {
                compacting: true,
                ..Facts::default()
            }),
            Situation::Waiting
        );
    }
}
