//! Fork: `[control.early_start] interim_ms`, interim transcripts while the
//! user is still speaking. One request at a time, the newest audio waiting,
//! cumulative previews, nothing at all when the option is off.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use deskdive::{
    config::{AppConfig, SpeechSensitivity},
    control::ControlConfig,
    models::{Ctx, ProfileConfig, Speech, SpeechEvent, speech},
};
use futures::{StreamExt, TryStreamExt, channel::mpsc::unbounded};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::Instant,
};

const RATE: usize = 16_000;

fn context() -> Ctx {
    Ctx {
        budget: None,
        execution_mode: Default::default(),
        command_origin: None,
        memory: Default::default(),
        session_id: "mic".into(),
        generation_id: 1,
        deadline: Instant::now() + Duration::from_secs(10),
        cancellation_token: Default::default(),
    }
}

/// The synthetic voice of the VAD suite: a glottal pulse train through vowel
/// formants in 250 ms syllables, which the neural detector hears as speech.
fn voice(seconds: f32, level: f32) -> Vec<i16> {
    let n = (seconds * 16_000.0) as usize;
    let vowels = [
        (730.0, 1090.0, 2440.0),
        (270.0, 2290.0, 3010.0),
        (300.0, 870.0, 2240.0),
        (530.0, 1840.0, 2480.0),
    ];
    let (mut out, mut phase, mut state, mut seed) =
        (Vec::with_capacity(n), 0.0f32, [[0.0f32; 2]; 3], 12345u32);
    for i in 0..n {
        let t = i as f32 / 16_000.0;
        let (f1, f2, f3) = vowels[(t / 0.25) as usize % vowels.len()];
        let within = t % 0.25;
        phase += (120.0 + 15.0 * (std::f32::consts::TAU * 0.7 * t).sin()) / 16_000.0;
        let pulse = if phase >= 1.0 {
            phase -= 1.0;
            1.0
        } else {
            0.0
        };
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
        let voiced = within < 0.18;
        let envelope = if voiced {
            (std::f32::consts::PI * within / 0.18).sin()
        } else {
            0.15
        };
        let source = if voiced { pulse * 30.0 } else { noise * 0.6 };
        let mut y = 0.0;
        for (k, (f, bandwidth)) in [(f1, 80.0), (f2, 100.0), (f3, 120.0)]
            .into_iter()
            .enumerate()
        {
            let r = (-std::f32::consts::PI * bandwidth / 16_000.0).exp();
            let v = source * (1.0 - r)
                + 2.0 * r * (std::f32::consts::TAU * f / 16_000.0).cos() * state[k][0]
                - r * r * state[k][1];
            state[k] = [v, state[k][0]];
            y += v;
        }
        out.push(y * envelope);
    }
    let rms = (out.iter().map(|s| s * s).sum::<f32>() / n as f32).sqrt();
    out.iter()
        .map(|s| (s * level / rms).round() as i16)
        .collect()
}

fn hiss(seconds: f32, rms: f32, seed: u32) -> Vec<i16> {
    let mut seed = seed;
    let raw: Vec<f32> = (0..(seconds * 16_000.0) as usize)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5
        })
        .collect();
    let now = (raw.iter().map(|s| s * s).sum::<f32>() / raw.len() as f32).sqrt();
    raw.iter().map(|s| (s * rms / now).round() as i16).collect()
}

fn neural(interim_ms: u64) -> ControlConfig {
    ControlConfig {
        speech_sensitivity: SpeechSensitivity::Neural,
        min_silence_ms: 1000,
        early_asr_ms: 300,
        interim_ms,
        ..Default::default()
    }
}

/// One transcription request as the fake server saw it.
#[derive(Clone, Debug)]
struct Seen {
    samples: usize,
    arrived: Instant,
    answered: Option<Instant>,
}

/// Synthetic voice has no pause, so every request but the last one, which
/// the pause after the voice opens and the end of the utterance reuses, is
/// an interim taken while speaking.
fn split(seen: &[Seen]) -> (&[Seen], &Seen) {
    let (last, live) = seen.split_last().expect("nothing was transcribed");
    (live, last)
}

/// A local recognizer answering every request with the number of samples it
/// carried, after `delay`, any number at a time.
async fn recognizer(delay: Duration) -> (Arc<dyn Speech>, Arc<Mutex<Vec<Seen>>>) {
    recognizer_saying(delay, "").await
}

/// The same, each answer starting with `prefix`.
async fn recognizer_saying(
    delay: Duration,
    prefix: &'static str,
) -> (Arc<dyn Speech>, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let profile = ProfileConfig {
        adapter: "openai-stt".into(),
        model: Some("base".into()),
        endpoint: Some(format!("http://{}/v1", listener.local_addr().unwrap())),
        api_key_env: None,
        thinking: None,
        reasoning_effort: None,
        cache: None,
        timeout_secs: None,
        vision_max_edge: None,
    };
    let seen = Arc::new(Mutex::new(Vec::<Seen>::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let log = log.clone();
            tokio::spawn(async move {
                let mut socket = BufReader::new(socket);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") {
                    if socket.read_line(&mut header).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
                let size: usize = header
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut body = vec![0; size];
                if socket.read_exact(&mut body).await.is_err() {
                    return;
                }
                let start = body.windows(4).position(|w| w == b"RIFF").unwrap();
                let samples = u32::from_le_bytes(body[start + 40..start + 44].try_into().unwrap())
                    as usize
                    / 2;
                let index = {
                    let mut log = log.lock().unwrap();
                    log.push(Seen {
                        samples,
                        arrived: Instant::now(),
                        answered: None,
                    });
                    log.len() - 1
                };
                tokio::time::sleep(delay).await;
                let json = format!(r#"{{"text":"{prefix}heard {samples}"}}"#);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                );
                let _ = socket.get_mut().write_all(response.as_bytes()).await;
                log.lock().unwrap()[index].answered = Some(Instant::now());
            });
        }
    });
    (speech::build(&profile, None).unwrap(), seen)
}

/// Feeds the audio at `speed` times real time and returns every event up to
/// the end of the utterance.
async fn hear(
    stt: &dyn Speech,
    config: &ControlConfig,
    pcm: Vec<i16>,
    speed: u32,
) -> Vec<SpeechEvent> {
    let (mic, rx) = unbounded();
    let mut events = speech::open_controlled(stt, context(), rx.boxed(), config);
    let feeder = tokio::spawn(async move {
        for chunk in pcm.chunks(320) {
            mic.unbounded_send(chunk.to_vec()).unwrap();
            tokio::time::sleep(Duration::from_millis(20 / u64::from(speed))).await;
        }
        // Keep the microphone open: an end of stream would retract.
        std::future::pending::<()>().await;
        drop(mic);
    });
    let mut seen = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_secs(10), events.try_next())
        .await
        .map(Result::unwrap)
    {
        let ended = event == SpeechEvent::SpeechEnded;
        seen.push(event);
        if ended {
            break;
        }
    }
    feeder.abort();
    seen
}

fn utterance(seconds: f32) -> Vec<i16> {
    [
        hiss(1.0, 180.0, 21),
        voice(seconds, 450.0),
        hiss(3.0, 180.0, 22),
    ]
    .concat()
}

#[tokio::test]
async fn interims_follow_the_speech_at_the_set_cadence() {
    let (stt, seen) = recognizer(Duration::ZERO).await;
    let events = hear(stt.as_ref(), &neural(500), utterance(4.0), 4).await;
    let seen = seen.lock().unwrap().clone();
    let (live, last) = split(&seen);
    let live: Vec<usize> = live.iter().map(|s| s.samples).collect();
    // 4 s of voice, the detector's hangover and 500 ms steps: about eight.
    assert!((6..=11).contains(&live.len()), "{live:?}");
    // Each covers more of the utterance, about 500 ms more, give or take the
    // 300 ms searched for a quiet place to cut.
    for pair in live.windows(2) {
        let step = pair[1] as i64 - pair[0] as i64;
        assert!(
            (RATE as i64 * 2 / 10..=RATE as i64 * 8 / 10).contains(&step),
            "{live:?}"
        );
    }
    // Every answer is offered, in order, as the utterance so far, then the final.
    let partials: Vec<&SpeechEvent> = events
        .iter()
        .filter(|e| matches!(e, SpeechEvent::Partial(t) if !t.is_empty()))
        .collect();
    for samples in &live {
        assert!(
            partials.contains(&&SpeechEvent::Partial(format!("heard {samples}"))),
            "{samples} missing from {events:?}"
        );
    }
    assert!(last.samples > *live.last().unwrap());
    assert_eq!(events.last(), Some(&SpeechEvent::SpeechEnded));
    assert_eq!(
        events[events.len() - 2],
        SpeechEvent::Final(format!("heard {}", last.samples))
    );
}

#[tokio::test]
async fn one_interim_at_a_time_and_only_the_newest_audio_waits() {
    // A slow recognizer: 400 ms per request while the audio comes 4x fast,
    // so about 1.6 s of speech passes during each request.
    let (stt, seen) = recognizer(Duration::from_millis(400)).await;
    let events = hear(stt.as_ref(), &neural(300), utterance(5.0), 4).await;
    let seen = seen.lock().unwrap().clone();
    let (live, _) = split(&seen);
    assert!(live.len() >= 2, "{seen:?}");
    for pair in live.windows(2) {
        // The next starts only once the previous one is answered.
        let answered = pair[0].answered.expect("an interim was dropped mid-speech");
        assert!(pair[1].arrived >= answered, "{seen:?}");
        // What waited was the newest snapshot, not the next one in line,
        // which would be 300 ms on, less up to 300 ms to cut between words.
        assert!(pair[1].samples - pair[0].samples > RATE * 2 / 3, "{seen:?}");
    }
    // An interim answered after a newer one was shown is never offered.
    let shown: Vec<usize> = events
        .iter()
        .filter_map(|e| match e {
            SpeechEvent::Partial(t) => t.strip_prefix("heard ").and_then(|n| n.parse().ok()),
            _ => None,
        })
        .collect();
    assert!(shown.windows(2).all(|w| w[0] < w[1]), "{shown:?}");
    assert!(
        matches!(events[events.len() - 2], SpeechEvent::Final(_)),
        "{events:?}"
    );
}

#[tokio::test]
async fn with_the_option_off_only_pauses_and_the_final_are_transcribed() {
    let (stt, seen) = recognizer(Duration::ZERO).await;
    let events = hear(stt.as_ref(), &neural(0), utterance(4.0), 4).await;
    let seen = seen.lock().unwrap().clone();
    // The pause's interim is reused as the final: one request in all.
    assert_eq!(seen.len(), 1, "{seen:?}");
    let heard = format!("heard {}", seen[0].samples);
    assert_eq!(
        events,
        [
            SpeechEvent::SpeechStarted,
            SpeechEvent::Partial(heard.clone()),
            SpeechEvent::Final(heard),
            SpeechEvent::SpeechEnded
        ]
    );
}

#[tokio::test]
async fn no_interims_after_eight_seconds_of_one_utterance() {
    let (stt, seen) = recognizer(Duration::ZERO).await;
    hear(stt.as_ref(), &neural(1000), utterance(12.0), 8).await;
    let seen = seen.lock().unwrap().clone();
    let (live, last) = split(&seen);
    let live: Vec<usize> = live.iter().map(|s| s.samples).collect();
    assert!(
        live.len() >= 6 && live.iter().all(|&n| n <= 8 * RATE),
        "{live:?}"
    );
    assert!(last.samples > 12 * RATE, "{seen:?}");
}

#[test]
fn interims_need_the_neural_detector_and_a_sane_cadence() {
    let config = |control: &str| {
        AppConfig::from_toml_str(&format!("version = 1\n[routing]\n[control]\n{control}"))
    };
    assert!(
        config("speech_sensitivity = \"neural\"\n[control.early_start]\ninterim_ms = 700").is_ok()
    );
    assert!(
        config("speech_sensitivity = \"neural\"\n[control.early_start]\ninterim_ms = 0").is_ok()
    );
    assert!(config("[control.early_start]\ninterim_ms = 700").is_err());
    assert!(
        config("speech_sensitivity = \"neural\"\n[control.early_start]\ninterim_ms = 50").is_err()
    );
    assert!(config("[control.early_start]\nmode = \"speculate\"").is_ok());
    assert!(config("[control.early_start]\nmode = \"act\"").is_err());
}

#[test]
fn two_interims_agree_on_their_leading_words() {
    use speech::agreed_words;
    assert_eq!(
        agreed_words("Claude, open Chrome", "claude open Chrome and go"),
        3
    );
    assert_eq!(
        agreed_words("Claude, open Crome", "Claude, open Chrome and"),
        2
    );
    assert_eq!(agreed_words("קלוד, תפתח את", "קלוד תפתח את Chrome"), 3);
    assert_eq!(agreed_words("", "Claude"), 0);
    assert_eq!(agreed_words("Claude, open the", "Claude."), 1);
}

/// The detector keeps scoring voice for a few hundred milliseconds after the
/// last sound. An interim taken then would only hold up the pause's own
/// request at the recognizer, so none is.
#[tokio::test]
async fn no_interim_is_taken_once_the_voice_has_stopped() {
    let (stt, seen) = recognizer(Duration::ZERO).await;
    // A cadence of one frame: an interim is due at every chance.
    let config = neural(16);
    let events = hear(stt.as_ref(), &config, utterance(3.0), 4).await;
    let seen = seen.lock().unwrap().clone();
    let (live, last) = split(&seen);
    assert!(!live.is_empty(), "{seen:?}");
    // Samples count from 600 ms before the onset, which the detector finds
    // 48 ms or more into the voice at 1 s: the voice ends at most this far in.
    let voice_end = RATE * 4 - (RATE + 3 * 256 - RATE * 3 / 5);
    let hangover = last.samples - RATE * 3 / 10 - voice_end;
    assert!(
        hangover > RATE / 10,
        "the detector lingers: {hangover} samples"
    );
    for request in live {
        assert!(
            request.samples <= voice_end,
            "{} > {voice_end}: {seen:?}",
            request.samples
        );
    }
    assert!(
        matches!(events[events.len() - 2], SpeechEvent::Final(_)),
        "{events:?}"
    );
}

// ---------------------------------------------------------------- captions

#[path = "control_support.rs"]
#[allow(dead_code, unused_imports)]
mod support;

/// The whole path, as the daemon runs it: microphone audio through the
/// neural detector and the recognizer to the owner's captions. With
/// interims on, the Pill shows words while the user is still speaking.
#[tokio::test]
async fn captions_show_words_while_the_user_is_still_speaking() {
    use deskdive::control::start_control;
    use deskdive::models::{LocalDecider, ModelBundle};
    use deskdive::overlay::HudCueKind;
    let (stt, _) = recognizer_saying(Duration::from_millis(50), "Claude, ").await;
    let recorder = support::Recorder::listening(false);
    let io = &recorder.io;
    let _control = start_control(
        ControlConfig {
            wake_enabled: true,
            wake_words: vec!["claude".into()],
            speech_sensitivity: SpeechSensitivity::Neural,
            min_silence_ms: 1000,
            early_asr_ms: 300,
            interim_ms: 500,
            ..support::config()
        },
        io.clone(),
        recorder.clone(),
        Some(io.clone()),
        ModelBundle {
            decider: Arc::new(LocalDecider {
                wake_words: vec!["claude".into()],
            }),
            speech: stt,
            brain: io.clone(),
            motor: io.clone(),
            verify: io.clone(),
            capabilities: io.capabilities,
        },
    )
    .await
    .unwrap();
    let mic = io.microphones.lock().unwrap()[0].clone();
    // 1 s of room, 4 s of voice, then quiet, at four times real time.
    let (before, voiced, after) = (
        hiss(1.0, 180.0, 21),
        voice(4.0, 450.0),
        hiss(3.0, 180.0, 22),
    );
    let mut voice_ended = None;
    for (part, audio) in [before, voiced, after].iter().enumerate() {
        for chunk in audio.chunks(320) {
            mic.unbounded_send(chunk.to_vec()).unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if part == 1 {
            voice_ended = Some(Instant::now());
        }
    }
    let voice_ended = voice_ended.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while io.brain_inputs.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the command reached the brain");
    let cues = recorder.cues.lock().unwrap().clone();
    let captions: Vec<_> = cues
        .iter()
        .filter_map(|cue| match &cue.kind {
            HudCueKind::Caption(update) => Some((cue.at, update.clone())),
            _ => None,
        })
        .collect();
    let early = captions
        .iter()
        .filter(|(at, u)| !u.is_final && *at < voice_ended)
        .count();
    assert!(early >= 2, "{captions:?}");
    assert!(captions.last().unwrap().1.is_final, "{captions:?}");
    assert!(
        recorder.partials().is_empty(),
        "never both partials and captions"
    );
}
