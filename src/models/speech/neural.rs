//! Fork: speech_sensitivity = "neural".
//!
//! A small neural voice detector (Earshot: pure Rust, about 20 KiB of
//! weights, no runtime library) scores every 16 ms of microphone audio, so
//! speech is told from noise by its sound rather than its loudness. Quiet
//! syllables keep an utterance open at any input volume, and most taps and
//! clicks open none; a cough that does is left to the recognizer's voice
//! check and the phantom filter below. 600 ms before the onset are kept, so
//! the first word is not clipped. An utterance ends after `min_silence_ms` without voice;
//! when the interim transcript of that moment stops mid-phrase ("open Chrome
//! and", "תפתח את") the pause may last twice as long. An interim transcript of
//! the utterance so far is made at every pause of `early_asr_ms`.
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::StreamExt;

use super::{
    CapturePolicy, Ctx, Input, Output, Pcm,
    openai::{MAX_SAMPLES, RATE, Segment, log_segment},
};
use crate::models::brain::transport::output;

const FRAME: usize = earshot::FRAME_SIZE;
/// Audio kept from before the onset is detected. Detection takes 70-160 ms
/// of speech, so at least 400 ms before the first sound reaches the recognizer.
const PRE_ROLL: usize = RATE * 3 / 5;
/// Quiet audio kept after the last voiced frame of an upload.
const TAIL: usize = RATE * 3 / 10;
/// Smoothed probability that opens an utterance, and the lower one that
/// keeps it open. Above `SUSTAIN` the model lingers about 350 ms after the
/// last sound, which bridges mid-sentence pauses of up to 1.2 s at a 1 s
/// `min_silence_ms`; a lone "Claude," before a pause also counts as enough
/// voice. At 0.5 the evaluation cut four commands of 42.
const ATTACK: f32 = 0.5;
const SUSTAIN: f32 = 0.3;
const SMOOTHING: f32 = 0.4;
/// Consecutive voiced frames that open an utterance (48 ms).
const START_FRAMES: usize = 3;
/// Less voice than this is a sound (a tap, a click, a short alert), not an
/// utterance. Voice is counted as the model scores it, so it includes the
/// model's hangover; a lone "Claude." measured about 800 ms. Coughs pass and
/// are left to the recognizer's own voice check and the phantom filter.
const MIN_SPEECH: usize = RATE * 7 / 20;
/// How long a pause waits for an interim transcript still in flight.
const INTERIM_WAIT: Duration = Duration::from_millis(300);
/// Fork: interim transcripts while speaking (`early_start.interim_ms`) stop
/// after this much of an utterance. Whisper's latency is flat up to here,
/// and later words matter less to an early start than the first ones.
const LIVE_SPAN: usize = RATE * 8;
/// An interim taken while speaking ends at the quietest 20 ms of its last
/// 300 ms, between words where there is a gap: whisper, given a clip that
/// ends mid-word, sometimes loops on it for two seconds.
const CUT_SEARCH: usize = RATE * 3 / 10;
const CUT_WINDOW: usize = RATE / 50;
/// An interim is taken while speaking only while the voice is this sure.
/// Words score 0.85 to 0.96; after the last one the score sinks below 0.8
/// within about 150 ms but stays above `SUSTAIN` for 200 to 900 ms, and a
/// clip taken then only delays the pause's own request behind it (whisper
/// serves one request at a time and finishes those it was told to drop).
const LIVE_VOICE: f32 = 0.8;

/// Earshot's probabilities, smoothed over a few frames.
pub(super) struct Voice {
    detector: Box<earshot::Detector>,
    smoothed: f32,
}

impl Voice {
    pub(super) fn new() -> Self {
        Self {
            detector: earshot::Detector::default_boxed(),
            smoothed: 0.0,
        }
    }

    /// Smoothed voice probability of one 16 ms frame.
    pub(super) fn frame(&mut self, frame: &[i16]) -> f32 {
        let raw = self.detector.predict(frame).as_f32();
        self.smoothed = SMOOTHING * self.smoothed + (1.0 - SMOOTHING) * raw;
        self.smoothed
    }
}

#[derive(Default)]
struct Interim {
    epoch: u64,
    pending: bool,
    text: Option<String>,
}

/// The interim transcript of the open utterance. The segmenter starts and
/// clears it; the recognizer offers results tagged with the epoch it started.
#[derive(Clone, Default)]
pub(super) struct Hint(Arc<Mutex<Interim>>);

impl Hint {
    fn lock(&self) -> std::sync::MutexGuard<'_, Interim> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn begin(&self) {
        let mut interim = self.lock();
        interim.epoch += 1;
        interim.pending = true;
        interim.text = None;
    }

    fn clear(&self) {
        let mut interim = self.lock();
        interim.epoch += 1;
        interim.pending = false;
        interim.text = None;
    }

    pub(super) fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    pub(super) fn offer(&self, epoch: u64, text: &str) {
        let mut interim = self.lock();
        if interim.epoch == epoch {
            interim.pending = false;
            interim.text = Some(text.into());
        }
    }

    pub(super) fn offer_failure(&self, epoch: u64) {
        let mut interim = self.lock();
        if interim.epoch == epoch {
            interim.pending = false;
        }
    }

    async fn settled(&self) -> Option<String> {
        let deadline = tokio::time::Instant::now() + INTERIM_WAIT;
        loop {
            {
                let interim = self.lock();
                if !interim.pending {
                    return interim.text.clone();
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Drops the quiet audio beyond `TAIL` after the last voiced frame.
fn trimmed(samples: &[i16], quiet: usize) -> &[i16] {
    &samples[..samples.len() - quiet.saturating_sub(TAIL).min(samples.len())]
}

/// Where an interim taken while speaking should end: after the quietest
/// 20 ms window of the last 300 ms, searched every 10 ms.
pub(super) fn cut_point(samples: &[i16]) -> usize {
    let energy = |end: usize| -> u64 {
        samples[end - CUT_WINDOW..end]
            .iter()
            .map(|&s| (i64::from(s) * i64::from(s)) as u64)
            .sum()
    };
    let end = samples.len();
    if end < CUT_SEARCH + CUT_WINDOW {
        return end;
    }
    (0..=CUT_SEARCH / (CUT_WINDOW / 2))
        .map(|step| end - step * (CUT_WINDOW / 2))
        .min_by_key(|&at| (energy(at), std::cmp::Reverse(at)))
        .unwrap_or(end)
}

pub(super) fn segments(
    ctx: Ctx,
    mut pcm: Input<Pcm>,
    mut policy: CapturePolicy,
    local: bool,
    hint: Hint,
) -> Output<Segment> {
    output(ctx, move |events| async move {
        let eot = policy.eot.take();
        let silence = policy.silence.max(FRAME);
        let early = policy.early;
        let minimum = policy.minimum.max(MIN_SPEECH);
        let check = policy.check;
        let clock = policy.clock.take();
        // Fork: samples of speech between interims while speaking, 0 for none.
        let cadence = policy.interim;
        let mut next_live = 0;
        let ago = |samples: usize| Duration::from_millis((samples / (RATE / 1000)) as u64);
        let mut voice = Voice::new();
        let mut pre_roll: VecDeque<i16> = VecDeque::with_capacity(PRE_ROLL + FRAME);
        let mut samples: Vec<i16> = Vec::new();
        let mut frame: Vec<i16> = Vec::with_capacity(FRAME);
        let mut packet = Vec::new().into_iter();
        let mut previous_tail = Vec::new();
        // Stream position after the current frame, and of the utterance's start.
        let mut consumed = 0;
        let mut began = 0;
        let mut in_speech = false;
        let mut run = 0;
        let mut voiced = 0;
        let mut voiced_since_roll = 0;
        let mut quiet = 0;
        let mut started = false;
        let mut speculative = false;
        let mut rolled = false;
        let mut extended = false;
        loop {
            while frame.len() < FRAME {
                if let Some(sample) = packet.next() {
                    frame.push(sample);
                } else if let Some(next) = pcm.next().await {
                    tokio::task::consume_budget().await;
                    packet = next.into_iter();
                } else {
                    // A live command commits only at a pause.
                    if in_speech {
                        log_segment("discarded", began, consumed, voiced, "end of stream");
                    }
                    if speculative || rolled {
                        events.emit(Segment::Retract).await?;
                    }
                    return Ok(());
                }
            }
            let probability = voice.frame(&frame);
            consumed += FRAME;
            if !in_speech {
                run = if probability >= ATTACK { run + 1 } else { 0 };
                pre_roll.extend(frame.drain(..));
                let excess = pre_roll.len().saturating_sub(PRE_ROLL);
                pre_roll.drain(..excess);
                if run < START_FRAMES {
                    continue;
                }
                in_speech = true;
                began = consumed - pre_roll.len();
                samples.extend(pre_roll.drain(..));
                voiced = run * FRAME;
                // The first one comes `cadence` after the onset.
                next_live = samples.len() + cadence;
                if let Some(clock) = &clock {
                    clock.began(ago(voiced));
                }
                voiced_since_roll = voiced;
                (run, quiet, started, extended) = (0, 0, false, false);
                tracing::info!(
                    probability = (probability * 100.0).round() / 100.0,
                    "Speech started"
                );
                if voiced >= minimum {
                    started = true;
                    events.emit(Segment::Start).await?;
                }
                continue;
            }
            samples.append(&mut frame);
            if probability >= SUSTAIN {
                voiced += FRAME;
                voiced_since_roll += FRAME;
                quiet = 0;
                extended = false;
                if !started && voiced >= minimum {
                    started = true;
                    events.emit(Segment::Start).await?;
                }
                if speculative {
                    speculative = false;
                    hint.clear();
                    events.emit(Segment::Retract).await?;
                }
            } else {
                quiet += FRAME;
            }
            let full = samples.len() >= MAX_SAMPLES;
            let mut pause = quiet >= silence && check.is_none_or(|test| test(&samples));
            if pause && !extended && voiced >= minimum {
                // A low end-of-turn probability or an interim transcript that
                // stops mid-phrase extends this pause once, to twice the silence.
                let unsure = match &eot {
                    Some(sidecar) => !sidecar.complete(&previous_tail, &samples).await,
                    None => false,
                };
                let interim = hint.settled().await;
                let open = interim.as_deref().is_some_and(unfinished);
                if unsure || open {
                    extended = true;
                    tracing::info!(
                        interim = interim.as_deref().unwrap_or_default(),
                        reason = if open { "interim transcript ends mid-phrase" } else { "end-of-turn model" },
                        "Pause extended"
                    );
                }
            }
            if extended {
                pause = quiet >= silence.saturating_mul(2);
            }
            if full && !pause {
                if eot.is_some() {
                    previous_tail = samples[samples.len() - crate::models::wire::turn::WINDOW..].to_vec();
                }
                log_segment("rolled", began, consumed, voiced, "30 s limit");
                began = consumed;
                voiced_since_roll = 0;
                speculative = false;
                rolled = true;
                events
                    .emit(Segment::Upload {
                        samples: std::mem::take(&mut samples),
                        finish: false,
                        speech: voiced,
                    })
                    .await?;
                continue;
            }
            if pause {
                hint.clear();
                let upload = trimmed(&samples, quiet).to_vec();
                if voiced >= minimum {
                    log_segment("committed", began, consumed, voiced, "pause");
                    if let Some(clock) = &clock {
                        clock.ended(ago(quiet));
                    }
                    events
                        .emit(Segment::Upload {
                            samples: if voiced_since_roll > 0 { upload } else { Vec::new() },
                            finish: true,
                            speech: voiced,
                        })
                        .await?;
                } else {
                    let reason = format!("only {} ms of voice", voiced / (RATE / 1000));
                    log_segment("discarded", began, consumed, voiced, &reason);
                    if speculative || rolled {
                        events.emit(Segment::Retract).await?;
                    }
                    events.emit(Segment::Discard { samples: upload, reason }).await?;
                }
                // The quiet end of this utterance is the next one's pre-roll.
                let keep = quiet.min(PRE_ROLL).min(samples.len());
                pre_roll.extend(&samples[samples.len() - keep..]);
                samples.clear();
                previous_tail.clear();
                (in_speech, speculative, rolled, extended) = (false, false, false, false);
                continue;
            }
            if !speculative && local && early < silence && quiet >= early.max(FRAME) && voiced >= minimum {
                speculative = true;
                hint.begin();
                events.emit(Segment::Early(trimmed(&samples, quiet).to_vec())).await?;
            }
            // Fork: the utterance so far, while voice goes on. The recognizer
            // runs one at a time and keeps only the newest waiting.
            if cadence > 0
                && local
                && started
                && probability >= LIVE_VOICE
                && !rolled
                && samples.len() >= next_live
                && samples.len() <= LIVE_SPAN
            {
                next_live = samples.len() + cadence;
                events.emit(Segment::Live(samples[..cut_point(&samples)].to_vec())).await?;
            }
        }
    })
}

/// Whether an interim transcript stops mid-phrase: on a comma, dash or
/// ellipsis, or on a word that cannot end a request (a conjunction, a
/// preposition, an article, a filler, or a lone Hebrew prefix letter).
pub(super) fn unfinished(text: &str) -> bool {
    let text = text.trim();
    if text.ends_with([',', '-', '־', '–', '—', ':', '…']) || text.ends_with("...") {
        return true;
    }
    let last = text
        .trim_end_matches(|c: char| !c.is_alphanumeric())
        .rsplit(|c: char| !c.is_alphanumeric() && c != '\'')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    const ENGLISH: &[&str] = &[
        "and", "or", "but", "so", "then", "to", "the", "a", "an", "of", "for", "with", "in", "on", "at", "from",
        "into", "onto", "about", "by", "my", "your", "our", "their", "his", "her", "its", "if", "because", "than",
        "as", "um", "uh", "uhm", "erm", "hmm",
    ];
    const HEBREW: &[&str] = &[
        "את", "של", "עם", "על", "אל", "או", "גם", "וגם", "ואז", "אחרי", "לפני", "כמו", "בתוך", "מתוך", "לתוך", "כי",
        "אבל", "אם", "אצל", "בין", "עד", "מן", "ש", "ו", "ל", "ב", "מ", "ה", "כ", "אמ", "אממ", "אה", "אהה", "יעני",
    ];
    ENGLISH.contains(&last.as_str()) || HEBREW.contains(&last.as_str())
}

/// Why a transcript is a recognizer phantom rather than speech: whisper turns
/// noise into "*cough*", "[Music]" or "Thank you.". A stock phrase counts
/// only when the detector heard less than two seconds of voice.
pub(super) fn phantom(text: &str, speech: usize) -> Option<&'static str> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut spoken = String::new();
    let mut depth = 0i32;
    let mut starred = false;
    for c in text.chars() {
        match c {
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => depth -= 1,
            '*' => starred = !starred,
            '♪' | '♫' | '🎵' | '🎶' => {}
            _ if depth <= 0 && !starred => spoken.push(c),
            _ => {}
        }
    }
    if !spoken.chars().any(char::is_alphanumeric) {
        return Some("only a non-speech annotation");
    }
    let words: Vec<String> = spoken
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect();
    const STOCK: &[&str] = &[
        "thank you",
        "thank you very much",
        "thank you so much",
        "thanks",
        "thanks for watching",
        "thank you for watching",
        "thanks for listening",
        "thank you for listening",
        "please subscribe",
        "like and subscribe",
        "bye",
        "bye bye",
        "goodbye",
        "you",
        "so",
        "oh",
        "hmm",
        "mm",
        "uh",
        "um",
        "the end",
        "okay",
        "ok",
        "subtitles by the amara org community",
        "תודה",
        "תודה רבה",
        "תודה רבה לכם",
        "תודה לכם",
        "תודה שצפיתם",
        "תודה על הצפייה",
        "תודה שהאזנתם",
        "ביי",
        "ביי ביי",
        "כתוביות",
        "תרגום",
        "אמ",
        "אה",
        "הממ",
        // Japanese subtitle credits whisper invents for noise even when the
        // language is forced.
        "ご視聴ありがとうございました",
        "ありがとうございました",
        "はい",
        "そう",
        "うん",
    ];
    (speech < 2 * RATE && STOCK.contains(&words.join(" ").as_str())).then_some("a stock phrase on little voice")
}

/// Fork: `DESKDIVE_SAVE_CLIPS=<dir>` keeps every utterance as a WAV with a
/// text file beside it (the transcript, or why it was dropped), for tuning
/// with real recordings. Off by default.
pub(super) struct Clips {
    dir: PathBuf,
    audio: Vec<i16>,
    count: usize,
}

impl Clips {
    pub(super) fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("DESKDIVE_SAVE_CLIPS").filter(|d| !d.is_empty())?);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            tracing::warn!(dir = %dir.display(), %error, "Cannot save speech clips");
            return None;
        }
        tracing::info!(dir = %dir.display(), "Saving speech clips");
        Some(Self {
            dir,
            audio: Vec::new(),
            count: 0,
        })
    }

    pub(super) fn extend(&mut self, samples: &[i16]) {
        self.audio.extend_from_slice(samples);
    }

    pub(super) fn finish(&mut self, note: &str) {
        let audio = std::mem::take(&mut self.audio);
        self.save(&audio, note);
    }

    pub(super) fn save(&mut self, audio: &[i16], note: &str) {
        self.count += 1;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let base = self.dir.join(format!("{stamp}-{:03}", self.count));
        let wav = wav(audio);
        let note = note.to_string();
        // Never stall the recognizer on the disk.
        tokio::task::spawn_blocking(move || {
            let _ = std::fs::write(base.with_extension("wav"), wav);
            let _ = std::fs::write(base.with_extension("txt"), note);
        });
    }
}

fn wav(pcm: &[i16]) -> Vec<u8> {
    let size = (pcm.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + pcm.len() * 2);
    bytes.extend(b"RIFF");
    bytes.extend((36 + size).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend((RATE as u32).to_le_bytes());
    bytes.extend((RATE as u32 * 2).to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(size.to_le_bytes());
    bytes.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interim_transcripts_that_stop_mid_phrase_are_unfinished() {
        for text in [
            "Claude, open Chrome and",
            "Claude, reply to the last email from",
            "קלוד, תפתח את",
            "קלוד, תפתח את.",
            "קלוד, תיכנס ל",
            "Claude,",
            "Claude, open...",
            "קלוד, תשלח הודעה של",
        ] {
            assert!(unfinished(text), "{text}");
        }
        for text in [
            "Claude, open a new tab.",
            "קלוד, תפתח את כרום",
            "קלוד, תסגור את זה.",
            "Claude, scroll down",
            "",
        ] {
            assert!(!unfinished(text), "{text}");
        }
    }

    #[test]
    fn phantoms_are_annotations_or_stock_phrases_on_little_voice() {
        let short = RATE;
        for text in ["*cough*", "[Music]", "(applause)", " ♪ ", "*Clap*", "*sad music*"] {
            assert_eq!(phantom(text, 10 * RATE), Some("only a non-speech annotation"), "{text}");
        }
        for text in ["Thank you.", "Bye.", "you", "תודה רבה.", "Thanks for watching!"] {
            assert!(phantom(text, short).is_some(), "{text}");
            assert_eq!(phantom(text, 3 * RATE), None, "{text}");
        }
        for text in ["Claude, thank you.", "stop", "Stop.", "cancel", "קלוד, תפתח את כרום", ""] {
            assert_eq!(phantom(text, short), None, "{text}");
        }
    }

    #[test]
    fn uploads_keep_only_a_short_quiet_tail() {
        let samples = vec![1i16; RATE * 2];
        assert_eq!(trimmed(&samples, RATE).len(), RATE + TAIL);
        assert_eq!(trimmed(&samples, TAIL / 2).len(), samples.len());
        assert_eq!(trimmed(&samples[..10], RATE).len(), 0);
    }
}

