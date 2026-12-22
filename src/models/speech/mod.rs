mod eot;
mod keyword;
mod neural;
mod openai;

pub use eot::with_eot;

use std::sync::Arc;

use futures::{StreamExt, stream};

use super::{
    Ctx, Input, ModelError, Output, Pcm, ProfileConfig, Speech, SpeechEvent,
    exchange::usage::Billing,
};

/// Already-transcribed input bypasses STT. Speech::open accepts only PCM, so
/// passthrough also forwards raw audio unchanged for an audio-capable brain.
pub fn passthrough(text: impl Into<String>) -> SpeechEvent {
    SpeechEvent::Final(text.into())
}

impl SpeechEvent {
    /// The frozen event contract uses SpeechStarted to interrupt local playback.
    #[allow(non_upper_case_globals)]
    pub const BargeIn: Self = Self::SpeechStarted;
}

struct Disabled;
pub(super) struct Passthrough;

impl Speech for Disabled {
    fn open(&self, _: Ctx, _: Input<Pcm>) -> Output<SpeechEvent> {
        stream::empty().boxed()
    }
}

impl Speech for Passthrough {
    fn open(&self, ctx: Ctx, pcm: Input<Pcm>) -> Output<SpeechEvent> {
        capture(ctx, pcm, false, |ctx, pcm, _| {
            futures::stream::unfold(Some((ctx.cancellation_token, pcm)), |state| async move {
                let (cancel, mut pcm) = state?;
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Some((Err(ModelError::Cancelled), None)),
                    frame = pcm.next() => {
                        frame.map(|audio| (Ok(SpeechEvent::Audio(audio)), Some((cancel, pcm))))
                    }
                }
            })
            .boxed()
        })
    }
}

pub fn build(
    profile: &ProfileConfig,
    api_key: Option<&str>,
) -> Result<Arc<dyn Speech>, ModelError> {
    bind(profile, api_key, Billing::default())
}

pub(super) fn bind(
    profile: &ProfileConfig,
    api_key: Option<&str>,
    billing: Billing,
) -> Result<Arc<dyn Speech>, ModelError> {
    match profile.adapter.as_str() {
        "disabled" => Ok(Arc::new(Disabled)),
        "passthrough" => Ok(Arc::new(Passthrough)),
        "gemini-live" => Ok(Arc::new(
            super::brain::gemini_live::Live::new(profile, api_key)?.routed(billing, false),
        )),
        "openai-realtime" => Ok(Arc::new(
            super::wire::realtime::OpenAiRealtime::client(
                profile,
                api_key,
                super::brain::MotorMode::Unspecified,
                true,
            )?
            .routed(billing, false),
        )),
        "openai-transcription" | "openai-transcribe" | "openai-stt" => Ok(Arc::new(
            openai::Transcriber::new(profile, api_key, billing)?,
        )),
        _ => Err(ModelError::Config("Unknown speech adapter".into())),
    }
}

// Speech::open is shared with streaming duplex adapters. Bind the per-owner
// policy only while constructing a stream, never globally across sessions.
pub type TurnCheck = fn(&[i16]) -> bool;

fn loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    }
}

pub(super) struct CapturePolicy {
    eot: Option<eot::Sidecar>,
    early: usize,
    silence: usize,
    minimum: usize,
    sensitive: bool,
    /// Fork: speech_sensitivity = "neural".
    neural: bool,
    check: Option<TurnCheck>,
    // When wake is required, only a verified local recognizer can take PCM.
    local_only: Option<Input<Pcm>>,
    /// Fork: the owner's timeline marks.
    clock: Option<SpeechClock>,
    /// Fork: samples of speech between interim transcripts while speaking; 0 for none.
    interim: usize,
}

tokio::task_local! {
    static POLICY: std::cell::RefCell<Option<CapturePolicy>>;
}

pub fn open_controlled(
    speech: &dyn Speech,
    ctx: Ctx,
    pcm: Input<Pcm>,
    config: &crate::control::ControlConfig,
) -> Output<SpeechEvent> {
    open_policy(speech, ctx, pcm, config, None, None)
}

/// Fork: like `open_controlled`, and the clock learns when voice began and
/// ended, as the neural detector heard it.
pub fn open_clocked(
    speech: &dyn Speech,
    ctx: Ctx,
    pcm: Input<Pcm>,
    config: &crate::control::ControlConfig,
    clock: SpeechClock,
) -> Output<SpeechEvent> {
    open_policy(speech, ctx, pcm, config, None, Some(clock))
}

/// A local end-of-turn check may extend a pause, never shorten it.
pub fn open_with_turncheck(
    speech: &dyn Speech,
    ctx: Ctx,
    pcm: Input<Pcm>,
    config: &crate::control::ControlConfig,
    check: Option<TurnCheck>,
) -> Output<SpeechEvent> {
    open_policy(speech, ctx, pcm, config, check, None)
}

/// Fork: when the open utterance's voice began and when the last committed
/// one's voice ended, for the owner's timeline. Only the neural detector
/// keeps it. Its onset lags the first sound by the detector's 70-160 ms and
/// its end follows the last sound by its hangover, about 350 ms.
#[derive(Clone, Default)]
pub struct SpeechClock(Arc<std::sync::Mutex<SpeechMarks>>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpeechMarks {
    pub onset: Option<tokio::time::Instant>,
    pub voice_end: Option<tokio::time::Instant>,
}

impl SpeechClock {
    pub fn marks(&self) -> SpeechMarks {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, change: impl FnOnce(&mut SpeechMarks)) {
        change(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// Voice began `ago` before now.
    pub(super) fn began(&self, ago: std::time::Duration) {
        let at = tokio::time::Instant::now().checked_sub(ago);
        self.update(|marks| marks.onset = at);
    }

    /// The committed utterance's voice ended `ago` before now.
    pub(super) fn ended(&self, ago: std::time::Duration) {
        let at = tokio::time::Instant::now().checked_sub(ago);
        self.update(|marks| marks.voice_end = at);
    }
}

/// Fork: how many leading words two interim transcripts of one utterance
/// share, ignoring case and punctuation. Words that two interims in a row
/// agree on seldom change again, so a consumer can treat them as settled.
pub fn agreed_words(previous: &str, current: &str) -> usize {
    let words = |text: &str| {
        text.split(|c: char| !c.is_alphanumeric() && c != '\'')
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
    };
    words(previous)
        .iter()
        .zip(words(current).iter())
        .take_while(|(a, b)| a == b)
        .count()
}

/// Fork: the first `words` words of `text` as spoken, as counted by
/// `agreed_words`, without what follows them.
pub fn leading_words(text: &str, words: usize) -> &str {
    let word = |c: char| c.is_alphanumeric() || c == '\'';
    let mut seen = 0;
    let mut inside = false;
    for (at, c) in text.char_indices() {
        if word(c) {
            if !inside {
                if seen == words {
                    return text[..at].trim_end_matches(|c: char| !word(c)).trim_start();
                }
                seen += 1;
            }
            inside = true;
        } else {
            inside = false;
        }
    }
    text.trim()
}

fn open_policy(
    speech: &dyn Speech,
    ctx: Ctx,
    pcm: Input<Pcm>,
    config: &crate::control::ControlConfig,
    check: Option<TurnCheck>,
    clock: Option<SpeechClock>,
) -> Output<SpeechEvent> {
    let (pcm, local_only) = if config.wake_enabled {
        (stream::pending().boxed(), Some(pcm))
    } else {
        (pcm, None)
    };
    let samples = |ms: u64| (ms as usize).saturating_mul(16);
    let policy = CapturePolicy {
        early: samples(config.early_asr_ms),
        silence: samples(config.min_silence_ms),
        minimum: samples(config.min_speech_ms),
        sensitive: config.speech_sensitivity == crate::config::SpeechSensitivity::High,
        neural: config.speech_sensitivity == crate::config::SpeechSensitivity::Neural,
        check,
        eot: None,
        local_only,
        clock,
        interim: samples(config.interim_ms),
    };
    POLICY.sync_scope(std::cell::RefCell::new(Some(policy)), || {
        speech.open(ctx, pcm)
    })
}

/// Only built-in live microphone streams outlive the caller's request
/// deadline. Files and third-party Speech implementations keep their context.
pub(super) fn capture(
    mut ctx: Ctx,
    pcm: Input<Pcm>,
    loopback_stt: bool,
    open: impl FnOnce(Ctx, Input<Pcm>, Option<CapturePolicy>) -> Output<SpeechEvent>,
) -> Output<SpeechEvent> {
    let Some(mut policy) = POLICY.try_with(|slot| slot.take()).ok().flatten() else {
        return open(ctx, pcm, None);
    };
    let pcm = match policy.local_only.take() {
        Some(local) if loopback_stt => local,
        Some(_) => {
            return stream::once(async {
                Err(ModelError::Config(
                    "Wake words require local transcription".into(),
                ))
            })
            .boxed();
        }
        None => pcm,
    };
    // Match the owner's warm dialogue horizon. Cancellation owns capture,
    // and each HTTP upload gets a fresh deadline in BoundedWire.
    ctx.deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(u32::MAX.into());
    keyword::monitor(pcm, |pcm| open(ctx, pcm, Some(policy)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_passthrough_preserves_whitespace_and_unicode() {
        assert_eq!(
            passthrough("  你好\n"),
            SpeechEvent::Final("  你好\n".into())
        );
    }
}
