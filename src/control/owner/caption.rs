//! Fork: live captions of what the microphone hears, for the Pill.
//!
//! Each interim and final transcript heard while listening becomes a
//! `HudCueKind::Caption` with the whole utterance, wake word included, the
//! number of leading words that will not change any more (two interims in a
//! row agree on them), and whether it is addressed. Unaddressed speech is
//! captioned too, in a neutral look, so the user sees it was heard and
//! ignored. Captions replace `HudCueKind::Partial` for speech: the overlay
//! reads an empty partial as the end of the utterance, which would end a
//! caption that is still valid.
use super::*;
use crate::overlay::{CaptionAddress, CaptionUpdate};

#[derive(Default)]
pub(super) struct Captions {
    /// The interim of this utterance shown last.
    previous: Option<String>,
    /// A caption of this utterance is on show without its final transcript.
    live: bool,
    /// The final caption is on show and the decider has yet to answer.
    pub(super) deciding: bool,
}

impl Owner {
    /// An interim transcript. A retraction (empty text) leaves the caption
    /// as it is: the next interim revises it.
    pub(super) fn caption_interim(&mut self, text: &str, address: CaptionAddress) {
        let text = text.trim();
        if self.status.state != Listening || text.is_empty() {
            return;
        }
        let stable_words = self
            .caption
            .previous
            .as_deref()
            .map_or(0, |previous| stable_words(&self.config, previous, text));
        self.caption.previous = Some(text.to_owned());
        self.caption.live = true;
        self.caption.deciding = false;
        // An addressed utterance under way holds back epoch rotation.
        self.has_partial = address != CaptionAddress::Unaddressed;
        self.feedback().send(HudCueKind::Caption(CaptionUpdate {
            text: text.to_owned(),
            stable_words,
            address,
            is_final: false,
        }));
    }

    /// The final transcript, before anything acts on it. False when no
    /// caption was shown (not listening, nothing heard).
    pub(super) fn caption_final(&mut self, text: &str, address: CaptionAddress) -> bool {
        let shown = std::mem::take(&mut self.caption.live);
        self.caption.previous = None;
        let text = text.trim();
        if text.is_empty() {
            if shown {
                self.feedback().send(HudCueKind::CaptionCleared);
            }
            return false;
        }
        if self.status.state != Listening && !shown {
            return false;
        }
        self.feedback().send(HudCueKind::Caption(CaptionUpdate {
            text: text.to_owned(),
            stable_words: text.split_whitespace().count(),
            address,
            is_final: true,
        }));
        true
    }

    /// The decider turned down the utterance whose final caption is shown.
    pub(super) fn caption_rejected(&mut self) {
        if std::mem::take(&mut self.caption.deciding) {
            self.feedback().send(HudCueKind::CaptionCleared);
        }
    }

    /// The utterance ended (or its microphone stopped) without a final
    /// transcript.
    pub(super) fn caption_ended(&mut self) {
        self.caption.previous = None;
        if std::mem::take(&mut self.caption.live) {
            self.feedback().send(HudCueKind::CaptionCleared);
        }
    }

    /// A new utterance: its words are compared only with each other.
    pub(super) fn caption_started(&mut self) {
        self.caption.previous = None;
    }

    /// A new generation or an interrupt: the overlay drops the caption itself.
    pub(super) fn caption_forget(&mut self) {
        self.caption = Captions::default();
    }
}

/// Leading words two transcripts of one utterance share, as the overlay
/// counts words (split at whitespace), ignoring case and the punctuation
/// around a word. The recognizer writes the wake word in either script
/// ("Claude," then "קלוד,"); two spellings of it count as the same word.
pub(super) fn stable_words(config: &ControlConfig, previous: &str, current: &str) -> usize {
    let key = |word: &str| {
        word.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    };
    let wake = |word: &str| {
        config.wake_enabled
            && crate::control::wake::addressed(config, word).is_some_and(|rest| rest.is_empty())
    };
    previous
        .split_whitespace()
        .zip(current.split_whitespace())
        .take_while(|(a, b)| key(a) == key(b) || (wake(a) && wake(b)))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> ControlConfig {
        ControlConfig {
            wake_enabled: true,
            wake_words: vec!["claude".into(), "קלוד".into()],
            ..ControlConfig::default()
        }
    }

    #[test]
    fn stable_words_are_the_leading_words_two_transcripts_share() {
        let c = config();
        assert_eq!(
            stable_words(&c, "Claude, open the", "Claude, open the file"),
            3
        );
        assert_eq!(
            stable_words(&c, "Claude, open the fi", "Claude, open the file."),
            3
        );
        assert_eq!(stable_words(&c, "Claude open", "claude, OPEN."), 2);
        assert_eq!(
            stable_words(
                &c,
                "קלוד, תפתח את הקובץ האחר",
                "Claude, תפתח את הקובץ האחרון"
            ),
            4
        );
        assert_eq!(stable_words(&c, "Cloud, open", "Claude, close"), 1);
        assert_eq!(stable_words(&c, "hello there", "yellow there"), 0);
        assert_eq!(stable_words(&c, "", "Claude"), 0);
        // Without wake words "Claude" is just a word.
        let plain = ControlConfig::default();
        assert_eq!(stable_words(&plain, "קלוד, open", "Claude, open"), 0);
    }
}
