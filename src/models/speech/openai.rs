//! Split live audio into bounded WAVs. Only a confirmed pause commits the
//! joined utterance. File transcription also flushes its last WAV on EOF.
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use futures::{FutureExt, StreamExt};
use tokio::time::{Duration, Instant, timeout_at};
use uuid::Uuid;

use super::{Ctx, Input, ModelError, Output, Pcm, ProfileConfig, Speech, SpeechEvent};
use crate::models::brain::transport::{Events, Transport, invalid_response, output};
use crate::models::exchange::{
    bounded::{BoundedWire, Reports},
    usage::Billing,
};

pub(super) const RATE: usize = 16_000;
const BLOCK: usize = RATE / 50;
const PRE_ROLL: usize = 4 * BLOCK; // 80 ms, including the first loud block
const MIN_FLOOR: f32 = 160.0;
const MAX_FLOOR: f32 = 512.0;
pub(super) const MAX_SAMPLES: usize = RATE * 30;
const SILENCE: usize = RATE * 2 / 5;
const PREVIEW_CHARS: usize = 512;
const PREVIEW_INTERVAL: Duration = Duration::from_millis(100);
/// Fork: the longest an interim taken while speaking waits for the one in
/// flight before it is dropped (`early_start.interim_ms`).
const LIVE_WAIT: Duration = Duration::from_millis(250);

fn stream_rejected(message: &str) -> bool {
    let status = message
        .split_once(" (")
        .map_or(message, |(status, _)| status);
    matches!(status, "HTTP 400" | "HTTP 422" | "HTTP 501")
}

#[derive(Clone)]
pub(super) struct Transcriber {
    billing: Billing,
    local: bool,
    timeout_secs: Option<u64>,
    transport: Transport,
    model: String,
    streaming: Arc<AtomicBool>,
}

impl Transcriber {
    pub fn new(
        profile: &ProfileConfig,
        key: Option<&str>,
        billing: Billing,
    ) -> Result<Self, ModelError> {
        let endpoint = profile.endpoint_url()?;
        let transport = Transport::new(endpoint, key, "authorization")?;
        if transport.websocket() {
            return Err(ModelError::Config(
                "Transcription requires an HTTP endpoint".into(),
            ));
        }
        let model = profile
            .model_id()
            .ok_or_else(|| ModelError::Config("Transcription requires a model".into()))?;
        Ok(Self {
            billing,
            timeout_secs: profile.timeout_secs,
            local: url::Url::parse(endpoint)
                .ok()
                .is_some_and(|url| super::loopback(&url)),
            transport,
            streaming: Arc::new(AtomicBool::new(model != "whisper-1")),
            model,
        })
    }

    async fn transcribe(
        &self,
        ctx: &Ctx,
        pcm: Pcm,
        previews: Option<&Events<SpeechEvent>>,
        controlled: bool,
    ) -> Result<String, ModelError> {
        let try_stream = self.streaming.load(Ordering::Relaxed);
        let send = async |stream| {
            let boundary = Uuid::new_v4().simple().to_string();
            let request = self
                .transport
                .post("/audio/transcriptions")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(multipart(&boundary, &self.model, &pcm, stream));
            BoundedWire::start(
                ctx,
                &self.billing,
                self.timeout_secs,
                Reports::Cumulative(None),
                || request,
            )
            .await
            .map_err(|e| e.error)
        };
        let (mut records, retried_without_streaming) = match send(try_stream).await {
            Ok(records) => (records, false),
            Err(ModelError::Transport(ref msg)) if try_stream && stream_rejected(msg) => {
                (send(false).await?, true)
            }
            Err(error) => return Err(error),
        };
        let mut text = String::new();
        let mut due = None;
        let mut dirty = false;
        loop {
            let mut next = std::pin::pin!(records.next());
            // Coalesce each burst without cancelling the pending record read.
            let record = match (controlled, previews, due) {
                (true, Some(events), Some(at)) => match timeout_at(at, &mut next).await {
                    Ok(record) => record,
                    Err(_) => {
                        events.emit(SpeechEvent::Partial(preview(&text))).await?;
                        due = None;
                        next.await
                    }
                },
                _ => next.await,
            };
            let Some(record) = record.map_err(|e| e.error)? else {
                break;
            };
            match record["type"].as_str() {
                Some("transcript.text.delta") => {
                    let delta = record["delta"].as_str().ok_or_else(invalid_response)?;
                    if let Some(events) = previews
                        && !delta.is_empty()
                    {
                        text.push_str(delta);
                        if text.len() > PREVIEW_CHARS * 4 {
                            text = preview(&text);
                        }
                        let now = Instant::now();
                        if controlled {
                            due.get_or_insert(now + PREVIEW_INTERVAL);
                        } else if due.is_none_or(|at| now >= at) {
                            events.emit(SpeechEvent::Partial(preview(&text))).await?;
                            due = Some(now + PREVIEW_INTERVAL);
                            dirty = false;
                        } else {
                            dirty = true;
                        }
                    }
                }
                Some("transcript.text.done") | None => {
                    let final_text = record["text"].as_str().ok_or_else(invalid_response)?;
                    if retried_without_streaming {
                        self.streaming.store(false, Ordering::Relaxed);
                    }
                    if let Some(events) = previews
                        && dirty
                    {
                        events.emit(SpeechEvent::Partial(preview(&text))).await?;
                    }
                    return Ok(final_text.into());
                }
                _ => {}
            }
        }
        Err(ModelError::Protocol(
            "Transcription ended without final text".into(),
        ))
    }
}

fn preview(text: &str) -> String {
    if let Some((index, ch)) = text.char_indices().rev().nth(PREVIEW_CHARS - 1)
        && index > 0
    {
        format!("…{}", &text[index + ch.len_utf8()..])
    } else {
        text.into()
    }
}

fn append_segment(text: &mut String, segment: &str) {
    if !text.is_empty()
        && !segment.is_empty()
        && !text.ends_with(char::is_whitespace)
        && !segment.starts_with(char::is_whitespace)
    {
        text.push(' ');
    }
    text.push_str(segment);
}

// Zero padding can share a block with a short clip. Keep it in the WAV
// and count the trailing samples toward the pause without diluting the RMS.
fn block_level(block: &[i16]) -> (f32, usize) {
    let Some(last) = block.iter().rposition(|&s| s != 0) else {
        return (0.0, block.len());
    };
    let first = block.iter().take_while(|&&s| s == 0).count();
    let signal = &block[first..=last];
    let energy: i64 = signal.iter().map(|&s| i64::from(s).pow(2)).sum();
    let rms = (energy as f32 / signal.len() as f32).sqrt();
    (rms, block.len() - last - 1)
}

struct VoiceGate {
    floor: f32,
    /// Onset ratio over the floor, how fast louder sound raises the floor,
    /// and how much audio before the onset a controlled capture keeps.
    onset: f32,
    rise: f32,
    controlled_pre_roll: usize,
    pre_roll: VecDeque<i16>,
    controlled: bool,
    pending_samples: usize,
    in_speech: bool,
    quiet: usize,
    samples: Vec<i16>,
}

impl VoiceGate {
    fn new() -> Self {
        Self {
            floor: MIN_FLOOR,
            onset: 3.0,
            rise: 0.40,
            controlled_pre_roll: RATE / 10 + BLOCK,
            controlled: false,
            pre_roll: VecDeque::with_capacity(PRE_ROLL),
            pending_samples: 0,
            in_speech: false,
            quiet: 0,
            samples: Vec::new(),
        }
    }

    // A clip consisting of just one loud block can also be confirmed by
    // digital silence or EOF. A lone spike amid mic noise doesn't qualify.
    fn isolated_burst(&self) -> bool {
        self.pending_samples != 0 && self.pending_samples == self.pre_roll.len()
    }

    fn starts(&mut self, block: &[i16], level: f32) -> bool {
        let loud = level >= self.onset * self.floor;
        if (loud && self.pending_samples != 0) || (level == 0.0 && self.isolated_burst()) {
            self.pending_samples = 0;
            return true;
        }

        self.pending_samples = if loud { block.len() } else { 0 };
        // At startup the onset threshold can be below MAX_FLOOR. Let even
        // an unconfirmed peak in the ambient range inform the next block.
        if !loud || level <= MAX_FLOOR {
            // Adapt upward quickly within the ambient cap so a short warm-up noise
            // raises the noise floor before speech starts, while decaying slowly.
            let alpha = if level > self.floor { self.rise } else { 0.05 };
            self.floor = (self.floor + alpha * (level - self.floor)).clamp(MIN_FLOOR, MAX_FLOOR);
        }
        if level == 0.0 && !self.controlled {
            self.pre_roll.clear();
        } else {
            let excess = (self.pre_roll.len() + block.len()).saturating_sub(if self.controlled {
                self.controlled_pre_roll
            } else {
                PRE_ROLL
            });
            self.pre_roll.drain(..excess);
            self.pre_roll.extend(block);
        }
        false
    }
}

pub(super) enum Segment {
    Start,
    Early(Pcm),
    Retract,
    /// `speech` counts the samples the detector judged to be voice.
    Upload {
        samples: Pcm,
        finish: bool,
        speech: usize,
    },
    /// Fork: audio the detector opened and then judged not worth uploading.
    Discard { samples: Pcm, reason: String },
    /// Fork: the utterance so far, taken while the user is still speaking
    /// (`early_start.interim_ms`).
    Live(Pcm),
}

/// Fork: one line per utterance, with its place in the stream, so every
/// upload and every discarded sound can be explained from the log.
pub(super) fn log_segment(outcome: &str, start: usize, end: usize, speech: usize, reason: &str) {
    let ms = |samples: usize| samples / (RATE / 1000);
    tracing::info!(
        outcome,
        start_ms = ms(start),
        end_ms = ms(end),
        speech_ms = ms(speech),
        reason,
        "Speech segment"
    );
}

fn segments(
    ctx: Ctx,
    mut pcm: Input<Pcm>,
    mut policy: Option<super::CapturePolicy>,
    local: bool,
    hint: super::neural::Hint,
) -> Output<Segment> {
    if let Some(policy) = policy.take_if(|p| p.neural) {
        return super::neural::segments(ctx, pcm, policy, local, hint);
    }
    output(ctx, move |events| async move {
        let mut gate = VoiceGate::new();
        gate.controlled = policy.is_some();
        if policy.as_ref().is_some_and(|p| p.sensitive) {
            // Fork: speech_sensitivity = "high".
            gate.onset = 2.0;
            gate.rise = 0.15;
            gate.controlled_pre_roll = RATE * 2 / 5 + BLOCK;
        }
        let eot = policy.as_mut().and_then(|p| p.eot.take());
        let mut previous_tail = Vec::new();
        let mut extended = false;
        let (early, silence, minimum, check) = policy.map_or((SILENCE, SILENCE, 0, None), |cfg| {
            (cfg.early, cfg.silence, cfg.minimum, cfg.check)
        });
        let mut block = Vec::with_capacity(BLOCK);
        let mut speculative = false;
        let mut rolled = false;
        let mut voiced = 0;
        let mut frame = Vec::new().into_iter();
        // Stream positions, for the log only.
        let mut consumed = 0;
        let mut began = 0;
        loop {
            let mut eof = false;
            while block.len() < BLOCK {
                if let Some(sample) = frame.next() {
                    block.push(sample);
                    if gate.samples.len() + block.len() == MAX_SAMPLES {
                        break;
                    }
                    if gate.in_speech
                        && [
                            early,
                            if extended {
                                silence.saturating_mul(2)
                            } else {
                                silence
                            },
                        ]
                        .contains(&(gate.quiet + block.len()))
                        && block_level(&block).0 < 2.0 * gate.floor
                    {
                        break;
                    }
                } else if let Some(next) = pcm.next().await {
                    tokio::task::consume_budget().await;
                    frame = next.into_iter();
                } else {
                    eof = true;
                    break;
                }
            }
            let (level, padding) = block_level(&block);
            let at = consumed;
            consumed += block.len();
            if !gate.in_speech {
                let pending = gate.pending_samples;
                if !gate.starts(&block, level) {
                    gate.quiet = padding;
                    block.clear();
                    if !eof {
                        continue;
                    }
                    if !gate.isolated_burst() || minimum > 0 {
                        break;
                    }
                }
                voiced = pending;
                tracing::info!(
                    level = level.round(),
                    floor = gate.floor.round(),
                    "Speech started"
                );
                began = at.saturating_sub(gate.pre_roll.len());
                gate.samples.extend(gate.pre_roll.drain(..));
                if voiced >= minimum {
                    events.emit(Segment::Start).await?;
                }
            }
            gate.samples.extend_from_slice(&block);
            if level < 2.0 * gate.floor {
                gate.quiet += block.len();
            } else {
                let previous = voiced;
                voiced += block.len() - padding;
                if previous < minimum && voiced >= minimum {
                    events.emit(Segment::Start).await?;
                }
                gate.quiet = padding;
                extended = false;
                if speculative {
                    events.emit(Segment::Retract).await?;
                    speculative = false;
                }
            }
            block.clear();
            let full = gate.samples.len() >= MAX_SAMPLES;
            let mut pause = gate.quiet >= silence && check.is_none_or(|test| test(&gate.samples));
            if pause
                && voiced >= minimum
                && let Some(sidecar) = &eot
            {
                // A low probability can extend this pause once, never shorten
                // the configured silence or defer an utterance indefinitely.
                if !extended {
                    extended = !sidecar.complete(&previous_tail, &gate.samples).await;
                }
                pause = !extended || gate.quiet >= silence.saturating_mul(2);
            }
            gate.in_speech = !pause;
            if gate.controlled && full && !pause {
                if eot.is_some() {
                    previous_tail =
                        gate.samples[MAX_SAMPLES - crate::models::wire::turn::WINDOW..].to_vec();
                }
                log_segment("rolled", began, consumed, voiced, "30 s limit");
                began = consumed;
                events
                    .emit(Segment::Upload {
                        samples: std::mem::take(&mut gate.samples),
                        finish: false,
                        speech: voiced,
                    })
                    .await?;
                rolled = true;
                speculative = false;
            } else if eof || full || pause {
                if gate.controlled && pause {
                    let keep = gate.quiet.min(RATE / 10).min(gate.samples.len());
                    gate.pre_roll
                        .extend(&gate.samples[gate.samples.len() - keep..]);
                }
                // Only a real pause can commit a live utterance. A quiet tail
                // across the WAV boundary needs no additional transcription.
                let has_voice = gate.samples.len() > gate.quiet;
                if (!gate.controlled || pause) && (rolled || has_voice) && voiced >= minimum {
                    if !has_voice {
                        gate.samples.clear();
                    }
                    log_segment("committed", began, consumed, voiced, "pause");
                    events
                        .emit(Segment::Upload {
                            samples: std::mem::take(&mut gate.samples),
                            finish: true,
                            speech: voiced,
                        })
                        .await?;
                } else {
                    let reason = if voiced < minimum {
                        "shorter than min_speech_ms"
                    } else if pause || full {
                        "no voice"
                    } else {
                        "end of stream"
                    };
                    log_segment("discarded", began, consumed, voiced, reason);
                    if speculative || rolled {
                        events.emit(Segment::Retract).await?;
                    }
                }
                gate.samples.clear();
                speculative = false;
                rolled = false;
                extended = false;
                previous_tail.clear();
            } else if !speculative
                && local
                && early < silence
                && gate.quiet >= early.max(1)
                && voiced >= minimum
                && gate.samples.len() > gate.quiet
            {
                speculative = true;
                events.emit(Segment::Early(gate.samples.clone())).await?;
            }
            if eof {
                break;
            }
        }
        Ok(())
    })
}

// Keep the microphone draining even while a committed upload or a Decider
// is pending. Bound the queue by utterance events, not by tiny PCM packets.
fn continuous(mut segments: Output<Segment>) -> Output<Segment> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = tx.closed() => break,
                next = segments.next() => {
                    let Some(event) = next else { break };
                    if tx.send(event).await.is_err() { break; }
                }
            }
        }
    });
    futures::stream::poll_fn(move |cx| rx.poll_recv(cx)).boxed()
}

impl Speech for Transcriber {
    fn open(&self, ctx: Ctx, pcm: Input<Pcm>) -> Output<SpeechEvent> {
        super::capture(ctx, pcm, self.local, |ctx, pcm, policy| {
            self.recognize(ctx, pcm, policy)
        })
    }
}

impl Transcriber {
    fn recognize(
        &self,
        ctx: Ctx,
        pcm: Input<Pcm>,
        policy: Option<super::CapturePolicy>,
    ) -> Output<SpeechEvent> {
        let controlled = policy.is_some();
        let neural = policy.as_ref().is_some_and(|p| p.neural);
        // Fork: interims while speaking (`early_start.interim_ms`).
        let live_on = policy.as_ref().is_some_and(|p| p.neural && p.interim > 0);
        let free = self.local
            && self
                .billing
                .route()
                .is_none_or(|r| matches!(r.tariff, None | Some(crate::models::Tariff::FreeLocal)));
        let hint = super::neural::Hint::default();
        let chunks = segments(ctx.clone(), pcm, policy, free, hint.clone());
        let mut chunks = if controlled {
            continuous(chunks)
        } else {
            chunks
        };
        let client = self.clone();
        let mut clips = controlled.then(super::neural::Clips::from_env).flatten();
        output(ctx.clone(), move |events| async move {
            let request = |samples, preview: bool| {
                client
                    .transcribe(&ctx, samples, preview.then_some(&events), controlled)
                    .boxed()
            };
            // Dropping this single speculative future cancels its HTTP request.
            let mut active = None;
            let mut text: Option<String> = None;
            let mut prefix = String::new();
            let mut discard = false;
            let mut epoch = 0;
            // Neural mode: speech went on after the pause the active request
            // covers, so its result is an interim transcript, not reusable.
            let mut interim = false;
            // Fork: the interim taken while speaking that is in flight, with
            // the samples it covers, and the newest one waiting for it.
            let mut live: Option<(futures::future::BoxFuture<'_, Result<String, ModelError>>, usize)> = None;
            let mut live_next: Option<(Pcm, std::time::Instant)> = None;
            let mut live_requests = 0;
            // Samples covered by the interim shown last, so an older result
            // that comes back later never replaces a newer one.
            let mut shown = 0;
            let mut active_len = 0;
            loop {
                tokio::select! {
                    biased;
                    chunk = chunks.next() => match chunk.transpose()? {
                        None => return Ok(()),
                        Some(Segment::Start) => {
                            (live, live_next, shown) = (None, None, 0);
                            events.emit(SpeechEvent::SpeechStarted).await?
                        }
                        Some(Segment::Early(samples)) => {
                            // A pause: this request covers more than any waiting.
                            live_next = None;
                            if !discard {
                                epoch = hint.epoch();
                                interim = false;
                                active_len = samples.len();
                                active = Some(request(samples, prefix.is_empty()));
                            }
                        }
                        Some(Segment::Live(_)) if discard => {}
                        Some(Segment::Live(samples)) => {
                            if live.is_none() {
                                live_requests += 1;
                                let len = samples.len();
                                live = Some((request(samples, false), len));
                            } else {
                                live_next = Some((samples, std::time::Instant::now()));
                            }
                        }
                        Some(Segment::Retract) => {
                            if neural && active.is_some() {
                                interim = true;
                            } else {
                                active = None;
                            }
                            text = None;
                            events.emit(SpeechEvent::Partial(String::new())).await?;
                        }
                        Some(Segment::Discard { samples, reason }) => {
                            if let Some(clips) = &mut clips {
                                clips.save(&samples, &format!("discarded: {reason}"));
                            }
                        }
                        Some(Segment::Upload { samples, finish, speech }) => {
                            if let Some(clips) = &mut clips {
                                clips.extend(&samples);
                            }
                            // The committed transcript supersedes every interim.
                            (live, live_next, shown) = (None, None, 0);
                            if std::mem::take(&mut interim) {
                                active = None;
                            }
                            if let Some(done) = text.take() {
                                append_segment(&mut prefix, &done);
                            } else if !discard && !samples.is_empty() {
                                let show_preview = finish && prefix.is_empty();
                                let upload = active.take().unwrap_or_else(|| request(samples, show_preview));
                                match upload.await {
                                    Ok(done) => append_segment(&mut prefix, &done),
                                    Err(ModelError::DeadlineExceeded) if controlled => {
                                        // A missing segment invalidates the whole command.
                                        // Keep draining the same mic through its next pause.
                                        tracing::warn!("Speech upload timed out, dropping incomplete utterance");
                                        prefix.clear();
                                        discard = true;
                                    }
                                    Err(error) => return Err(error),
                                }
                            }
                            if finish {
                                let heard = std::mem::take(&mut prefix);
                                let dropped = if discard {
                                    Some("upload timed out")
                                } else if neural {
                                    super::neural::phantom(&heard, speech)
                                } else {
                                    None
                                };
                                let speech_ms = speech / (RATE / 1000);
                                if let Some(reason) = dropped {
                                    tracing::info!(heard = %heard.trim(), speech_ms, reason, "Transcript dropped");
                                } else if live_on {
                                    tracing::debug!(heard = %heard.trim(), speech_ms, live_requests, "Transcript");
                                } else {
                                    tracing::debug!(heard = %heard.trim(), speech_ms, "Transcript");
                                }
                                live_requests = 0;
                                if let Some(clips) = &mut clips {
                                    clips.finish(&match dropped {
                                        Some(reason) => format!("dropped: {reason}\n{heard}"),
                                        None => heard.clone(),
                                    });
                                }
                                if dropped.is_none() {
                                    events.emit(SpeechEvent::Final(heard)).await?;
                                }
                                discard = false;
                                events.emit(SpeechEvent::SpeechEnded).await?;
                            }
                        }
                    },
                    result = async { active.as_mut().unwrap().await }, if active.is_some() => {
                        active = None;
                        // Retry a failed speculative upload only at commit.
                        match result {
                            Ok(done) => {
                                let mut hypothesis = preview(&prefix);
                                append_segment(&mut hypothesis, &done);
                                let stale = live_on && active_len < shown;
                                if live_on && !stale {
                                    shown = active_len;
                                }
                                if std::mem::take(&mut interim) {
                                    // The utterance so far, after its retraction.
                                    if !stale {
                                        events.emit(SpeechEvent::Partial(preview(&hypothesis))).await?;
                                    }
                                } else {
                                    hint.offer(epoch, &hypothesis);
                                    events.emit(SpeechEvent::Partial(preview(&hypothesis))).await?;
                                    text = Some(done);
                                }
                            }
                            Err(_) if std::mem::take(&mut interim) => {}
                            Err(_) => hint.offer_failure(epoch),
                        }
                    }
                    result = async { live.as_mut().unwrap().0.as_mut().await }, if live.is_some() => {
                        let (_, len) = live.take().unwrap();
                        match result {
                            Ok(done) if len > shown && !discard => {
                                shown = len;
                                let mut hypothesis = preview(&prefix);
                                append_segment(&mut hypothesis, &done);
                                events.emit(SpeechEvent::Partial(preview(&hypothesis))).await?;
                            }
                            Ok(_) => {}
                            Err(error) => tracing::debug!(%error, "Interim transcript failed"),
                        }
                        // One that waited long may have been cut just before the
                        // user stopped, and would delay the pause's request.
                        if let Some((next, _)) = live_next.take().filter(|(_, at)| at.elapsed() <= LIVE_WAIT) {
                            live_requests += 1;
                            let len = next.len();
                            live = Some((request(next, false), len));
                        }
                    }
                }
            }
        })
    }
}

// The frozen reqwest feature set omits multipart. Each upload has a fresh
// boundary, a model field, an optional stream field, and a little-endian PCM WAV.
fn multipart(boundary: &str, model: &str, pcm: &[i16], stream: bool) -> Vec<u8> {
    let field =
        |name: &str| format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"");
    let mut bytes = format!("{}\r\n\r\n{model}\r\n", field("model")).into_bytes();
    if stream {
        bytes.extend(format!("{}\r\n\r\ntrue\r\n", field("stream")).bytes());
    }
    bytes.extend(
        format!(
            "{}; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n",
            field("file")
        )
        .bytes(),
    );

    let size = (pcm.len() * 2) as u32;
    bytes.extend(b"RIFF");
    bytes.extend((36 + size).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes()); // PCM
    bytes.extend(1_u16.to_le_bytes()); // mono
    bytes.extend((RATE as u32).to_le_bytes());
    bytes.extend((RATE as u32 * 2).to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(size.to_le_bytes());
    bytes.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    bytes.extend(format!("\r\n--{boundary}--\r\n").bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::stream_rejected;

    #[test]
    fn retry_only_recognized_http_statuses_with_or_without_details() {
        for status in ["HTTP 400", "HTTP 422", "HTTP 501"] {
            assert!(stream_rejected(status));
            assert!(stream_rejected(&format!("{status} (unsupported stream)")));
        }
        for other in [
            "HTTP 4000",
            "HTTP 401",
            "HTTP 503 (HTTP 422)",
            "HTTP request failed",
        ] {
            assert!(!stream_rejected(other));
        }
    }
}
