//! Offline evaluation of DeskDive's voice input. See tools/voice-eval/README.md.
//!
//! `corpus` synthesizes the commands in corpus.toml with macOS `say` (to files,
//! never to the speakers), mixes them at a quiet microphone's level over a
//! noise bed with mid-sentence pauses and adds non-speech sounds. `gate` feeds
//! each scene through DeskDive's own live speech pipeline in real time, with a
//! recording proxy in front of a whisper server, and scores what the user would
//! have experienced. `asr` transcribes the perfectly cut commands, `frames`
//! writes per-frame VAD scores for silero_frames.py, and `interim` measures
//! interim transcript latency and stability.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use clap::{Parser, Subcommand};
use deskdive::{
    config::SpeechSensitivity,
    control::ControlConfig,
    models::{Ctx, ProfileConfig, SpeechEvent, speech},
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tracing_subscriber::layer::SubscriberExt;

const RATE: usize = 16_000;
const MS: usize = RATE / 1000;

#[derive(Parser)]
struct Cli {
    /// Where scenes, caches and reports go.
    #[arg(long, default_value = "target/voice-eval")]
    out: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Synthesize the corpus and build the scenes.
    Corpus {
        #[arg(long, default_value = "tools/voice-eval/corpus.toml")]
        corpus: PathBuf,
    },
    /// Run the scenes through DeskDive's live speech pipeline.
    Gate {
        /// standard, high or neural (the [control] speech_sensitivity).
        #[arg(long)]
        mode: String,
        #[arg(long, default_value = "http://127.0.0.1:8179/v1")]
        server: String,
        #[arg(long, default_value_t = 1600)]
        silence: u64,
        #[arg(long, default_value_t = 250)]
        early: u64,
        #[arg(long, default_value_t = 100)]
        min_speech: u64,
        /// Playback speed; 1 is real time.
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// Sent with every transcription request.
        #[arg(long)]
        language: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        /// Only scenes whose id contains this.
        #[arg(long)]
        only: Option<String>,
        /// Name of the report file.
        #[arg(long)]
        label: Option<String>,
        /// `[control.early_start] interim_ms`: interims while speaking, 0 for none.
        #[arg(long, default_value_t = 0)]
        interim: u64,
    },
    /// Transcribe each command as a perfect detector would cut it.
    Asr {
        #[arg(long, default_value = "http://127.0.0.1:8179/v1")]
        server: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        language: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        /// quiet or loud scenes.
        #[arg(long, default_value = "quiet")]
        condition: String,
    },
    /// Per-frame Earshot scores and labels for silero_frames.py.
    Frames,
    /// Score a saved `gate` run again (after changing the scoring or the wake matcher).
    Rescore {
        label: String,
    },
    /// Interim transcripts: latency at 2, 4 and 8 s and stability of earlier words.
    Interim {
        #[arg(long, default_value = "http://127.0.0.1:8179/v1")]
        server: String,
        #[arg(long)]
        language: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
    },
}

// ---------------------------------------------------------------- corpus

#[derive(Deserialize)]
struct Corpus {
    wake_words: Vec<String>,
    aliases: BTreeMap<String, Vec<String>>,
    command: Vec<CommandDef>,
}

#[derive(Deserialize)]
struct CommandDef {
    id: String,
    lang: String,
    reference: String,
    #[serde(default = "yes")]
    wake: bool,
    #[serde(default)]
    terms: Vec<String>,
    parts: Vec<PartDef>,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct PartDef {
    voice: String,
    say: String,
    #[serde(default)]
    pause: bool,
    pause_ms: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Scene {
    id: String,
    condition: String,
    samples: usize,
    items: Vec<Item>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Item {
    /// "command" or the kind of non-speech sound.
    kind: String,
    id: String,
    lang: String,
    start: usize,
    end: usize,
    /// Sample ranges of the spoken parts, without the pauses between them.
    phrases: Vec<(usize, usize)>,
    reference: String,
    wake: bool,
    terms: Vec<String>,
    /// Longest pause inside the command, in ms.
    pause_ms: usize,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    wake_words: Vec<String>,
    aliases: BTreeMap<String, Vec<String>>,
    scenes: Vec<Scene>,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
    fn gauss(&mut self) -> f32 {
        let (u, v) = (self.unit().max(1e-7), self.unit());
        (-2.0 * u.ln()).sqrt() * (std::f32::consts::TAU * v).cos()
    }
}

fn read_wav(path: &Path) -> Vec<i16> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        if id == b"data" {
            let end = (at + 8 + size).min(bytes.len());
            return bytes[at + 8..end]
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
        }
        at += 8 + size + (size & 1);
    }
    panic!("{}: no data chunk", path.display())
}

fn wav_bytes(pcm: &[i16]) -> Vec<u8> {
    let size = (pcm.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + pcm.len() * 2);
    b.extend(b"RIFF");
    b.extend((36 + size).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend((RATE as u32).to_le_bytes());
    b.extend((RATE as u32 * 2).to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(size.to_le_bytes());
    b.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    b
}

fn say(cache: &Path, voice: &str, text: &str) -> Vec<f32> {
    let key = xxhash_rust::xxh3::xxh3_64(format!("{voice}\0{text}").as_bytes());
    let path = cache.join(format!("{key:016x}.wav"));
    if !path.exists() {
        let status = Command::new("say")
            .args(["-v", voice, "-o"])
            .arg(&path)
            .args(["--file-format=WAVE", "--data-format=LEI16@16000", text])
            .status()
            .expect("say");
        assert!(status.success(), "say -v {voice} failed");
    }
    trim(&read_wav(&path).iter().map(|&s| f32::from(s)).collect::<Vec<_>>())
}

fn system_sound(cache: &Path, name: &str) -> Vec<f32> {
    let path = cache.join(format!("sound-{name}.wav"));
    if !path.exists() {
        let status = Command::new("afconvert")
            .args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
            .arg(format!("/System/Library/Sounds/{name}.aiff"))
            .arg(&path)
            .status()
            .expect("afconvert");
        assert!(status.success());
    }
    trim(&read_wav(&path).iter().map(|&s| f32::from(s)).collect::<Vec<_>>())
}

fn block_rms(x: &[f32]) -> Vec<f32> {
    x.chunks(20 * MS)
        .map(|b| (b.iter().map(|s| s * s).sum::<f32>() / b.len() as f32).sqrt())
        .collect()
}

/// Cuts the synthesizer's leading and trailing silence.
fn trim(x: &[f32]) -> Vec<f32> {
    let blocks = block_rms(x);
    let peak = blocks.iter().copied().fold(0.0, f32::max);
    let first = blocks.iter().position(|&r| r > peak * 0.01).unwrap_or(0);
    let last = blocks.iter().rposition(|&r| r > peak * 0.01).unwrap_or(0);
    x[first * 20 * MS..((last + 1) * 20 * MS).min(x.len())].to_vec()
}

/// RMS over the blocks within 30 dB of the loudest, i.e. while speaking.
fn active_rms(x: &[f32]) -> f32 {
    let blocks = block_rms(x);
    let peak = blocks.iter().copied().fold(0.0, f32::max);
    let active: Vec<f32> = blocks.into_iter().filter(|&r| r > peak * 0.03).collect();
    (active.iter().map(|r| r * r).sum::<f32>() / active.len().max(1) as f32).sqrt()
}

fn noise_bed(rng: &mut Rng, n: usize, rms: f32) -> Vec<f32> {
    let (mut hiss, mut rumble) = (0.0f32, 0.0f32);
    let mut x: Vec<f32> = (0..n)
        .map(|_| {
            let w = rng.gauss();
            hiss += 0.55 * (w - hiss);
            rumble += 0.04 * (w - rumble);
            hiss + 2.5 * rumble
        })
        .collect();
    let now = (x.iter().map(|s| s * s).sum::<f32>() / n as f32).sqrt();
    x.iter_mut().for_each(|s| *s *= rms / now);
    x
}

fn decaying_noise(rng: &mut Rng, ms: f32, tau_ms: f32, highpass: bool) -> Vec<f32> {
    let n = (ms * MS as f32) as usize;
    let mut prev = 0.0;
    (0..n)
        .map(|i| {
            let w = rng.gauss();
            let s = if highpass { w - prev } else { w };
            prev = w;
            s * (-(i as f32) / (tau_ms * MS as f32)).exp()
        })
        .collect()
}

fn resonate(x: &[f32], hz: f32, q: f32) -> Vec<f32> {
    // Two-pole resonator.
    let w = std::f32::consts::TAU * hz / RATE as f32;
    let r = (-w / (2.0 * q)).exp();
    let (a1, a2) = (2.0 * r * w.cos(), -r * r);
    let (mut y1, mut y2) = (0.0, 0.0);
    x.iter()
        .map(|&s| {
            let y = s * (1.0 - r) + a1 * y1 + a2 * y2;
            y2 = y1;
            y1 = y;
            y
        })
        .collect()
}

fn mix_formants(rng: &mut Rng, ms: f32, attack_ms: f32, tau_ms: f32, formants: &[f32]) -> Vec<f32> {
    let n = (ms * MS as f32) as usize;
    let noise: Vec<f32> = (0..n).map(|_| rng.gauss()).collect();
    let mut out = vec![0.0; n];
    for &f in formants {
        for (o, s) in out.iter_mut().zip(resonate(&noise, f, 6.0)) {
            *o += s;
        }
    }
    out.iter_mut().enumerate().for_each(|(i, s)| {
        let t = i as f32 / MS as f32;
        *s *= (t / attack_ms).min(1.0) * (-(t - attack_ms).max(0.0) / tau_ms).exp();
    });
    out
}

fn peak_window_rms(x: &[f32]) -> f32 {
    x.chunks(10 * MS)
        .map(|b| (b.iter().map(|s| s * s).sum::<f32>() / b.len() as f32).sqrt())
        .fold(0.0, f32::max)
}

fn scaled(mut x: Vec<f32>, peak: f32) -> Vec<f32> {
    let now = peak_window_rms(&x).max(1e-6);
    x.iter_mut().for_each(|s| *s *= peak / now);
    x
}

/// Non-speech sounds at a quiet microphone's level (input volume 27).
fn negatives(rng: &mut Rng, cache: &Path) -> Vec<(String, Vec<f32>)> {
    let clap = |rng: &mut Rng, peak: f32| {
        let mut c = decaying_noise(rng, 60.0, 2.5, true);
        let tail = decaying_noise(rng, 60.0, 25.0, false);
        c.iter_mut().zip(tail).for_each(|(s, t)| *s += 0.05 * t);
        scaled(c, peak)
    };
    let tap = |rng: &mut Rng, peak: f32| {
        let n = 80 * MS;
        let f = rng.range(150.0, 320.0);
        let x: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                (std::f32::consts::TAU * f * t).sin() * (-t / 0.012).exp()
                    + 0.3 * rng.gauss() * (-t / 0.002).exp()
            })
            .collect();
        scaled(x, peak)
    };
    let gap = |rng: &mut Rng, lo: f32, hi: f32| vec![0.0; (rng.range(lo, hi) * MS as f32) as usize];
    let mut out = Vec::new();
    let cough = mix_formants(rng, 380.0, 8.0, 70.0, &[450.0, 1400.0, 2600.0]);
    out.push(("cough".into(), scaled(cough, rng.range(1800.0, 3500.0))));
    let mut double = scaled(mix_formants(rng, 300.0, 6.0, 60.0, &[500.0, 1500.0]), 2500.0);
    double.extend(gap(rng, 120.0, 200.0));
    double.extend(scaled(mix_formants(rng, 260.0, 6.0, 50.0, &[480.0, 1450.0]), 1800.0));
    out.push(("cough x2".into(), double));
    let throat: Vec<f32> = mix_formants(rng, 450.0, 40.0, 200.0, &[300.0, 900.0])
        .iter()
        .enumerate()
        .map(|(i, s)| s * (1.0 + 0.8 * (std::f32::consts::TAU * 35.0 * i as f32 / RATE as f32).sin()))
        .collect();
    out.push(("throat clear".into(), scaled(throat, rng.range(900.0, 1500.0))));
    let peak = rng.range(2500.0, 6000.0);
    out.push(("desk tap".into(), tap(rng, peak)));
    let mut taps = tap(rng, 4000.0);
    taps.extend(gap(rng, 150.0, 300.0));
    taps.extend(tap(rng, 3500.0));
    out.push(("desk tap x2".into(), taps));
    let peak = rng.range(7000.0, 14000.0);
    out.push(("clap".into(), clap(rng, peak)));
    let mut claps = clap(rng, 10000.0);
    claps.extend(gap(rng, 200.0, 350.0));
    claps.extend(clap(rng, 9000.0));
    out.push(("clap x2".into(), claps));
    let mut typing = Vec::new();
    for _ in 0..14 {
        let press = scaled(decaying_noise(rng, 15.0, 1.5, true), rng.range(800.0, 2600.0));
        typing.extend(press);
        typing.extend(gap(rng, 50.0, 80.0));
        typing.extend(scaled(decaying_noise(rng, 10.0, 1.2, true), rng.range(400.0, 1200.0)));
        typing.extend(gap(rng, 60.0, 180.0));
    }
    out.push(("typing".into(), typing));
    let breath = mix_formants(rng, 700.0, 250.0, 250.0, &[1200.0, 2800.0]);
    out.push(("breath".into(), scaled(breath, rng.range(300.0, 450.0))));
    for name in ["Tink", "Pop", "Glass", "Funk", "Bottle", "Morse", "Purr"] {
        let mut s = system_sound(cache, name);
        let r = active_rms(&s);
        let target = rng.range(500.0, 1500.0);
        s.iter_mut().for_each(|x| *x *= target / r);
        out.push((format!("sound {name}"), s));
    }
    out
}

fn triple_clap(rng: &mut Rng) -> Vec<f32> {
    let mut x = Vec::new();
    for i in 0..3 {
        if i > 0 {
            x.extend(vec![0.0; (rng.range(220.0, 380.0) * MS as f32) as usize]);
        }
        let mut c = decaying_noise(rng, 60.0, 2.5, true);
        let tail = decaying_noise(rng, 60.0, 25.0, false);
        c.iter_mut().zip(tail).for_each(|(s, t)| *s += 0.05 * t);
        x.extend(scaled(c, rng.range(9000.0, 15000.0)));
    }
    x
}

fn to_i16(x: &[f32]) -> Vec<i16> {
    x.iter().map(|&s| s.round().clamp(-32768.0, 32767.0) as i16).collect()
}

const LEAD: usize = 1500 * MS;
const TAIL: usize = 4500 * MS;

fn build_corpus(out: &Path, corpus_path: &Path) {
    let corpus: Corpus = toml::from_str(&std::fs::read_to_string(corpus_path).unwrap()).unwrap();
    let cache = out.join("tts");
    let scenes_dir = out.join("scenes");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::create_dir_all(&scenes_dir).unwrap();
    let mut rng = Rng(0x5eed_d15c_0ffe_e123);
    let mut scenes = Vec::new();
    // Input volume 27 measured 330-650 RMS speech over a 160-200 floor; at
    // 85 both are about three times louder.
    for (condition, gain) in [("quiet", 1.0f32), ("loud", 3.0)] {
        for cmd in &corpus.command {
            let mut speech = Vec::new();
            let mut phrases = Vec::new();
            let mut longest = 0;
            for (i, part) in cmd.parts.iter().enumerate() {
                let audio = say(&cache, &part.voice, &part.say);
                phrases.push((LEAD + speech.len(), LEAD + speech.len() + audio.len()));
                speech.extend(audio);
                if i + 1 < cmd.parts.len() {
                    let pause = match (part.pause_ms, part.pause) {
                        (Some(ms), _) => ms as usize,
                        (None, true) => rng.range(400.0, 1200.0) as usize,
                        (None, false) => rng.range(50.0, 110.0) as usize,
                    };
                    longest = longest.max(pause);
                    speech.extend(vec![0.0; pause * MS]);
                }
            }
            let level = rng.range(350.0, 650.0) * gain;
            let r = active_rms(&speech);
            speech.iter_mut().for_each(|s| *s *= level / r);
            let total = LEAD + speech.len() + TAIL;
            let floor = rng.range(160.0, 200.0) * gain;
            let mut x = noise_bed(&mut rng, total, floor);
            for (o, s) in x[LEAD..].iter_mut().zip(&speech) {
                *o += s;
            }
            let id = format!("{}@{condition}", cmd.id);
            std::fs::write(scenes_dir.join(format!("{id}.wav")), wav_bytes(&to_i16(&x))).unwrap();
            scenes.push(Scene {
                id,
                condition: condition.into(),
                samples: total,
                items: vec![Item {
                    kind: "command".into(),
                    id: cmd.id.clone(),
                    lang: cmd.lang.clone(),
                    start: phrases[0].0,
                    end: phrases.last().unwrap().1,
                    phrases,
                    reference: cmd.reference.clone(),
                    wake: cmd.wake,
                    terms: cmd.terms.clone(),
                    pause_ms: longest,
                }],
            });
        }
        for (name, sounds) in [
            ("sounds", negatives(&mut rng, &cache)),
            ("claps3", vec![("3 claps".to_string(), triple_clap(&mut rng))]),
        ] {
            let floor = rng.range(160.0, 200.0) * gain;
            let mut x = noise_bed(&mut rng, LEAD, floor);
            let mut items = Vec::new();
            for (kind, sound) in sounds {
                let start = x.len();
                let floor = rng.range(160.0, 200.0) * gain;
                let mut bed = noise_bed(&mut rng, sound.len() + 3000 * MS, floor);
                for (o, s) in bed.iter_mut().zip(&sound) {
                    *o += s * gain;
                }
                x.extend(bed);
                items.push(Item {
                    kind,
                    id: format!("{name}-{}", items.len()),
                    lang: String::new(),
                    start,
                    end: start + sound.len(),
                    phrases: vec![(start, start + sound.len())],
                    reference: String::new(),
                    wake: false,
                    terms: vec![],
                    pause_ms: 0,
                });
            }
            x.extend(noise_bed(&mut rng, TAIL, 180.0 * gain));
            let id = format!("{name}@{condition}");
            std::fs::write(scenes_dir.join(format!("{id}.wav")), wav_bytes(&to_i16(&x))).unwrap();
            scenes.push(Scene {
                id,
                condition: condition.into(),
                samples: x.len(),
                items,
            });
        }
    }
    let manifest = Manifest {
        wake_words: corpus.wake_words,
        aliases: corpus.aliases,
        scenes,
    };
    std::fs::write(out.join("scenes.json"), serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    let seconds: usize = manifest.scenes.iter().map(|s| s.samples).sum::<usize>() / RATE;
    println!("{} scenes, {seconds} s of audio in {}", manifest.scenes.len(), scenes_dir.display());
}

fn load(out: &Path) -> Manifest {
    serde_json::from_slice(&std::fs::read(out.join("scenes.json")).expect("run `corpus` first")).unwrap()
}

fn scene_pcm(out: &Path, scene: &Scene) -> Vec<i16> {
    read_wav(&out.join("scenes").join(format!("{}.wav", scene.id)))
}

// ---------------------------------------------------------------- scoring

struct Normalizer {
    /// (alias, canonical token), longest alias first.
    aliases: Vec<(String, String)>,
}

impl Normalizer {
    fn new(aliases: &BTreeMap<String, Vec<String>>) -> Self {
        let mut list: Vec<(String, String)> = aliases
            .iter()
            .flat_map(|(canon, alts)| {
                let token = canon.replace(' ', "_");
                std::iter::once((canon.clone(), token.clone()))
                    .chain(alts.iter().map(move |a| (a.to_lowercase(), token.clone())))
            })
            .collect();
        list.sort_by_key(|(a, _)| std::cmp::Reverse(a.chars().count()));
        Self { aliases: list }
    }

    fn tokens(&self, text: &str) -> Vec<String> {
        let mut t: String = text
            .to_lowercase()
            .chars()
            .filter(|c| !('\u{0591}'..='\u{05C7}').contains(c) || *c == '\u{05BE}')
            .map(|c| if c == '\u{05BE}' { ' ' } else { c })
            .collect();
        t = t.replace(['״', '"', '“', '”'], " ").replace(['׳', '’'], "'");
        for (alias, token) in &self.aliases {
            if alias.is_ascii() {
                // Whole words only for Latin aliases.
                let mut out = String::new();
                let mut rest = t.as_str();
                while let Some(i) = rest.find(alias.as_str()) {
                    let before = rest[..i].chars().next_back();
                    let after = rest[i + alias.len()..].chars().next();
                    let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
                    out.push_str(&rest[..i]);
                    if boundary(before) && boundary(after) {
                        out.push(' ');
                        out.push_str(token);
                        out.push(' ');
                    } else {
                        out.push_str(alias);
                    }
                    rest = &rest[i + alias.len()..];
                }
                out.push_str(rest);
                t = out;
            } else {
                t = t.replace(alias.as_str(), &format!(" {token} "));
            }
        }
        let chars: Vec<char> = t.chars().collect();
        let mut clean = String::new();
        for (i, &c) in chars.iter().enumerate() {
            let keep = c.is_alphanumeric()
                || c == '_'
                || c == '\''
                || (c == '.'
                    && i > 0
                    && i + 1 < chars.len()
                    && chars[i - 1].is_alphanumeric()
                    && chars[i + 1].is_alphanumeric());
            clean.push(if keep { c } else { ' ' });
        }
        let hebrew = |c: char| ('\u{05D0}'..='\u{05EA}').contains(&c);
        clean
            .split_whitespace()
            .flat_map(|w| {
                // A Hebrew prefix glued to a Latin word: "בslack" -> "ב", "slack".
                let split = w.char_indices().find(|&(_, c)| !hebrew(c)).map(|(i, _)| i);
                match split {
                    Some(i) if i > 0 && i <= 4 && w[i..].starts_with(|c: char| c.is_ascii_alphanumeric()) => {
                        vec![w[..i].to_string(), w[i..].trim_matches('\'').to_string()]
                    }
                    _ => vec![w.trim_matches('\'').to_string()],
                }
            })
            .filter(|w| !w.is_empty())
            .collect()
    }
}

/// Length of the longest common subsequence of two word lists.
fn common_subsequence(a: &[String], b: &[String]) -> usize {
    let mut row = vec![0usize; b.len() + 1];
    for x in a {
        let mut diagonal = 0;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if x == y { diagonal + 1 } else { row[j + 1].max(row[j]) };
            diagonal = above;
        }
    }
    row[b.len()]
}

fn edit_distance(a: &[String], b: &[String]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(x != y)).min(row[j] + 1).min(row[j + 1] + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// The wake-word matcher before this change, copied from dialogue.rs.
fn addressed_before<'a>(words: &[String], text: &'a str) -> Option<&'a str> {
    let text = text.trim_start();
    let separator = |c: char| c.is_whitespace() || ",:，：!！.。?？".contains(c);
    words
        .iter()
        .map(|w| w.trim())
        .filter(|w| !w.is_empty())
        .filter_map(|word| {
            let exact = text.get(..word.len()).and_then(|prefix| {
                let rest = &text[word.len()..];
                (prefix.eq_ignore_ascii_case(word)
                    && (!word.is_ascii() || rest.starts_with(separator) || rest.is_empty()))
                .then(|| rest.trim_start_matches(separator))
            });
            exact.or_else(|| {
                let other = |c: char| !c.is_alphanumeric();
                let mut tokens = word.split(other).filter(|t| !t.is_empty()).peekable();
                tokens.peek()?;
                let mut rest = text;
                for token in tokens {
                    rest = rest.trim_start_matches(other);
                    let end = rest.find(other).unwrap_or(rest.len());
                    if rest[..end].to_lowercase() != token.to_lowercase() {
                        return None;
                    }
                    rest = &rest[end..];
                }
                Some(rest.trim_start_matches(other))
            })
        })
        .min_by_key(|s| s.len())
}

fn addressed_now<'a>(words: &[String], text: &'a str) -> Option<&'a str> {
    let config = ControlConfig {
        wake_enabled: true,
        wake_words: words.to_vec(),
        ..Default::default()
    };
    deskdive::control::wake::addressed(&config, text)
}

// ---------------------------------------------------------------- live pipeline

#[derive(Clone, Debug, Default)]
struct Record {
    message: String,
    fields: BTreeMap<String, String>,
}

static CAPTURED: Mutex<Vec<Record>> = Mutex::new(Vec::new());

struct Capture;

struct Visit<'a>(&'a mut Record);

impl tracing::field::Visit for Visit<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let text = format!("{value:?}");
        if field.name() == "message" {
            self.0.message = text;
        } else {
            self.0.fields.insert(field.name().into(), text.trim_matches('"').into());
        }
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.0.message = value.into();
        } else {
            self.0.fields.insert(field.name().into(), value.into());
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if !event.metadata().target().starts_with("deskdive::models::speech") {
            return;
        }
        let mut record = Record::default();
        event.record(&mut Visit(&mut record));
        if std::env::var_os("VOICE_EVAL_LOG").is_some() {
            eprintln!("  [log] {} {:?}", record.message, record.fields);
        }
        CAPTURED.lock().unwrap().push(record);
    }
}

#[derive(Default)]
struct Proxy {
    inflight: AtomicUsize,
    requests: AtomicUsize,
    /// Each request's start and end, for the recognizer's load.
    spans: Mutex<Vec<(Instant, Instant)>>,
}

fn multipart_field(boundary: &str, name: &str, value: &str) -> Vec<u8> {
    format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").into_bytes()
}

async fn proxy(
    listener: TcpListener,
    target: String,
    language: Option<String>,
    prompt: Option<String>,
    state: Arc<Proxy>,
) {
    let client = reqwest::Client::new();
    loop {
        let Ok((socket, _)) = listener.accept().await else { return };
        let (client, target, language, prompt, state) =
            (client.clone(), target.clone(), language.clone(), prompt.clone(), state.clone());
        tokio::spawn(async move {
            let mut socket = BufReader::new(socket);
            let mut header = String::new();
            while !header.ends_with("\r\n\r\n") {
                if socket.read_line(&mut header).await.unwrap_or(0) == 0 {
                    return;
                }
            }
            let find = |name: &str| {
                header.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                })
            };
            let size: usize = find("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
            let content_type = find("content-type").unwrap_or_default();
            let mut body = vec![0; size];
            if socket.read_exact(&mut body).await.is_err() {
                return;
            }
            state.inflight.fetch_add(1, Ordering::SeqCst);
            state.requests.fetch_add(1, Ordering::SeqCst);
            let began = Instant::now();
            let boundary = content_type.split("boundary=").nth(1).unwrap_or("").to_string();
            let closing = format!("--{boundary}--");
            if let Some(at) = body.windows(closing.len()).rposition(|w| w == closing.as_bytes()) {
                let mut extra = Vec::new();
                if let Some(l) = &language {
                    extra.extend(multipart_field(&boundary, "language", l));
                }
                if let Some(p) = &prompt {
                    extra.extend(multipart_field(&boundary, "prompt", p));
                }
                body.splice(at..at, extra);
            }
            let reply = client
                .post(format!("{target}/audio/transcriptions"))
                .header("content-type", content_type)
                .body(body)
                .send()
                .await;
            let json = match reply {
                Ok(r) => r.text().await.unwrap_or_default(),
                Err(e) => format!("{{\"error\":\"{e}\"}}"),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                json.len()
            );
            let _ = socket.get_mut().write_all(response.as_bytes()).await;
            state.spans.lock().unwrap().push((began, Instant::now()));
            state.inflight.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

fn context() -> Ctx {
    Ctx {
        budget: None,
        execution_mode: Default::default(),
        command_origin: None,
        memory: Default::default(),
        session_id: "voice-eval".into(),
        generation_id: 1,
        deadline: tokio::time::Instant::now() + Duration::from_secs(3600),
        cancellation_token: Default::default(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Utterance {
    start: usize,
    end: usize,
    speech_ms: usize,
    text: Option<String>,
    dropped: Option<String>,
    /// When the final transcript arrived, in samples of the scene.
    #[serde(default)]
    final_at: Option<usize>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct SceneRun {
    utterances: Vec<Utterance>,
    /// Segments the detector opened and discarded before any upload.
    discarded: Vec<(usize, usize, String)>,
    stops: usize,
    partials: Vec<String>,
    #[serde(default)]
    extended: Vec<String>,
    /// Non-empty interim transcripts with the time they arrived, in samples
    /// of the scene (playback position).
    #[serde(default)]
    interims: Vec<(usize, String)>,
    /// Recognizer requests: start and end, in samples of the scene.
    #[serde(default)]
    requests: Vec<(usize, usize)>,
}

async fn run_scene(
    pcm: Vec<i16>,
    cfg: &ControlConfig,
    endpoint: &str,
    state: &Proxy,
    speed: f64,
) -> SceneRun {
    CAPTURED.lock().unwrap().clear();
    let profile = ProfileConfig {
        adapter: "openai-stt".into(),
        model: Some("whisper".into()),
        endpoint: Some(endpoint.into()),
        api_key_env: None,
        thinking: None,
        reasoning_effort: None,
        cache: None,
        timeout_secs: Some(30),
        vision_max_edge: None,
    };
    let stt = speech::build(&profile, None).unwrap();
    let (mic, rx) = futures::channel::mpsc::unbounded::<Vec<i16>>();
    let mut events = speech::open_controlled(stt.as_ref(), context(), rx.boxed(), cfg);
    let period = Duration::from_secs_f64(0.02 / speed);
    state.spans.lock().unwrap().clear();
    let fed = Instant::now();
    let position = move |at: Instant| (at.saturating_duration_since(fed).as_secs_f64() * speed * RATE as f64) as usize;
    let feeder = tokio::spawn(async move {
        let mut tick = tokio::time::interval(period);
        for chunk in pcm.chunks(320) {
            tick.tick().await;
            if mic.unbounded_send(chunk.to_vec()).is_err() {
                break;
            }
        }
        mic
    });
    let mut run = SceneRun::default();
    let mut finals = Vec::new();
    let mut finals_at = Vec::new();
    let mut idle_since = Instant::now();
    loop {
        tokio::select! {
            event = events.next() => {
                idle_since = Instant::now();
                match event {
                    Some(Ok(SpeechEvent::Final(text))) => {
                        finals.push(text);
                        finals_at.push(position(Instant::now()));
                    }
                    Some(Ok(SpeechEvent::Partial(text))) => if !text.is_empty() {
                        run.interims.push((position(Instant::now()), text.clone()));
                        run.partials.push(text)
                    },
                    Some(Ok(SpeechEvent::EmergencyStop)) => run.stops += 1,
                    Some(Ok(_)) => {}
                    Some(Err(e)) => { eprintln!("  speech error: {e}"); break; }
                    None => break,
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        if feeder.is_finished()
            && state.inflight.load(Ordering::SeqCst) == 0
            && idle_since.elapsed() > Duration::from_millis(1500)
        {
            break;
        }
    }
    drop(events);
    run.requests = state.spans.lock().unwrap().iter().map(|&(a, b)| (position(a), position(b))).collect();
    // The feeder's result holds the microphone open until here, so the
    // pipeline never sees an end of stream (which would retract).
    drop(feeder);
    // Pair committed segments with transcripts or drops, both in order.
    let records = std::mem::take(&mut *CAPTURED.lock().unwrap());
    let num = |r: &Record, k: &str| r.fields.get(k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    let mut outcomes = Vec::new();
    for r in &records {
        match (r.message.as_str(), r.fields.get("outcome").map(String::as_str)) {
            ("Speech segment", Some("committed")) => run.utterances.push(Utterance {
                start: (num(r, "start_ms") as usize) * MS,
                end: (num(r, "end_ms") as usize) * MS,
                speech_ms: num(r, "speech_ms") as usize,
                text: None,
                dropped: None,
                final_at: None,
            }),
            ("Speech segment", Some(other)) if other != "rolled" => run.discarded.push((
                (num(r, "start_ms") as usize) * MS,
                (num(r, "end_ms") as usize) * MS,
                format!("{other}: {}", r.fields.get("reason").cloned().unwrap_or_default()),
            )),
            ("Transcript dropped", _) => outcomes.push(Err(format!(
                "{} ({})",
                r.fields.get("heard").cloned().unwrap_or_default(),
                r.fields.get("reason").cloned().unwrap_or_default()
            ))),
            ("Transcript", _) => outcomes.push(Ok(())),
            ("Pause extended", _) => run.extended.push(r.fields.get("interim").cloned().unwrap_or_default()),
            _ => {}
        }
    }
    let mut finals = finals.into_iter().zip(finals_at);
    let mut outcomes = outcomes.into_iter();
    for u in &mut run.utterances {
        match outcomes.next() {
            Some(Err(reason)) => u.dropped = Some(reason),
            _ => (u.text, u.final_at) = finals.next().map_or((None, None), |(t, at)| (Some(t), Some(at))),
        }
    }
    run
}

#[derive(Default, Serialize)]
struct Tally {
    commands: usize,
    missed: usize,
    clipped: usize,
    cut: usize,
    wake_before: usize,
    wake_now: usize,
    executed_ok: usize,
    wer_errors: usize,
    wer_words: usize,
    terms: usize,
    terms_ok: usize,
    end_delay_ms: Vec<usize>,
    false_wake_before: usize,
    false_wake_now: usize,
    negatives: usize,
    false_triggers: usize,
    phantoms: Vec<String>,
    stops: usize,
    stops_expected: usize,
    discarded: usize,
    extended: usize,
}

/// What the dialogue would act on: the transcripts after a wake word, or
/// after a lone wake word within 8 s.
fn executed(utts: &[&Utterance], matcher: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut armed_until = None;
    let mut out = Vec::new();
    for u in utts {
        let Some(text) = &u.text else { continue };
        match matcher(text) {
            Some(rest) if rest.trim().is_empty() => armed_until = Some(u.end + 8 * RATE),
            Some(rest) => out.push(rest),
            None if armed_until.is_some_and(|t| u.start <= t) => {
                armed_until = None;
                out.push(text.trim().to_string());
            }
            None => {}
        }
    }
    out
}

fn score(manifest: &Manifest, runs: &[(Scene, SceneRun)]) -> (Tally, Vec<String>) {
    let norm = Normalizer::new(&manifest.aliases);
    let words = &manifest.wake_words;
    let before = |t: &str| addressed_before(words, t).map(str::to_string);
    let now = |t: &str| addressed_now(words, t).map(str::to_string);
    let mut tally = Tally::default();
    let mut lines = Vec::new();
    for (scene, run) in runs {
        tally.discarded += run.discarded.len();
        tally.extended += run.extended.len();
        for item in &scene.items {
            let overlaps = |u: &Utterance| {
                item.phrases
                    .iter()
                    .map(|&(a, b)| b.min(u.end).saturating_sub(a.max(u.start)))
                    .sum::<usize>()
            };
            let mine: Vec<&Utterance> = run.utterances.iter().filter(|u| overlaps(u) > 0).collect();
            if item.kind != "command" {
                tally.negatives += 1;
                if item.kind == "3 claps" {
                    tally.stops_expected += 1;
                }
                if !mine.is_empty() {
                    tally.false_triggers += 1;
                }
                for u in &mine {
                    if let Some(t) = u.text.as_deref().filter(|t| !t.trim().is_empty()) {
                        tally.phantoms.push(format!("{}: {:?}", item.kind, t.trim()));
                    }
                }
                lines.push(format!(
                    "| {} | {} | {} | {} |",
                    scene.id,
                    item.kind,
                    if mine.is_empty() { "-".to_string() } else { format!("{} segment(s)", mine.len()) },
                    mine.iter()
                        .map(|u| u.text.clone().or(u.dropped.clone().map(|d| format!("dropped {d}"))).unwrap_or_default())
                        .collect::<Vec<_>>()
                        .join(" / ")
                ));
                continue;
            }
            let speech: usize = item.phrases.iter().map(|&(a, b)| b - a).sum();
            let covered: usize = item
                .phrases
                .iter()
                .map(|&(a, b)| {
                    (a..b).step_by(160).filter(|&s| mine.iter().any(|u| u.start <= s && s < u.end)).count() * 160
                })
                .sum();
            let missed = mine.is_empty() || covered * 2 < speech;
            let onset = mine.first().map(|u| u.start as i64 - item.start as i64);
            let clipped = !missed && onset.is_some_and(|o| o > 10 * MS as i64);
            // The command continued in another utterance or lost its end.
            let split = mine.len() > 1 && item.pause_ms < 1500;
            let lost_tail = mine.last().is_some_and(|u| u.end + 10 * MS < item.end);
            let cut = !missed && (split || lost_tail);
            let all: Vec<&Utterance> = run.utterances.iter().collect();
            let run_before = executed(&all, &before);
            let run_now = executed(&all, &now);
            let reference = norm.tokens(&item.reference);
            let heard = mine.iter().filter_map(|u| u.text.clone()).collect::<Vec<_>>().join(" ");
            if item.wake {
                tally.commands += 1;
                tally.missed += usize::from(missed);
                tally.clipped += usize::from(clipped);
                tally.cut += usize::from(cut);
                tally.wake_before += usize::from(!run_before.is_empty());
                tally.wake_now += usize::from(!run_now.is_empty());
                let got = norm.tokens(&run_now.join(" "));
                let errors = edit_distance(&reference, &got);
                tally.wer_errors += errors;
                tally.wer_words += reference.len();
                tally.executed_ok += usize::from(errors * 5 <= reference.len());
                for term in &item.terms {
                    tally.terms += 1;
                    let token = term.replace(' ', "_");
                    tally.terms_ok += usize::from(got.contains(&token));
                }
                if let Some(u) = mine.last() {
                    tally.end_delay_ms.push(u.end.saturating_sub(item.end) / MS);
                }
            } else {
                tally.false_wake_before += usize::from(!run_before.is_empty());
                tally.false_wake_now += usize::from(!run_now.is_empty());
            }
            lines.push(format!(
                "| {} | {}{}{}{} | onset {} ms, {} utt | {:?} -> {:?} |",
                scene.id,
                if missed { "MISSED " } else { "" },
                if clipped { "CLIPPED " } else { "" },
                if cut { "CUT " } else { "" },
                if item.wake && run_now.is_empty() { "NO-WAKE" } else if !item.wake && !run_now.is_empty() { "FALSE-WAKE" } else { "ok" },
                onset.map_or("-".into(), |o| (o / MS as i64).to_string()),
                mine.len(),
                heard,
                run_now.join(" | "),
            ));
        }
        tally.stops += run.stops;
        if run.stops > 0 && !scene.id.starts_with("claps3") {
            lines.push(format!("| {} | EMERGENCY STOP x{} | | |", scene.id, run.stops));
        }
    }
    (tally, lines)
}

/// Interim transcripts against the end of each command's speech: when the
/// first one, the first addressed one and the first one an early start
/// could act on arrived, when the final did, how settled the words were and
/// how busy the recognizer was while the user spoke.
fn early(manifest: &Manifest, runs: &[(Scene, SceneRun)]) -> (String, Vec<String>) {
    use deskdive::models::speech::agreed_words;
    let words = &manifest.wake_words;
    let count = |t: &str| agreed_words(t, t);
    // The words after the wake word, which whisper spells "Claude" or "קלוד"
    // from one interim to the next.
    let rest = |t: &'_ str| -> String { addressed_now(words, t).unwrap_or(t).to_string() };
    let ms = |samples: i64| samples / MS as i64;
    let median = |mut v: Vec<i64>| {
        v.sort_unstable();
        v.get(v.len() / 2).map_or("-".to_string(), |m| format!("{m:+}"))
    };
    let (mut first, mut addressed, mut command, mut finals, mut saved) = (vec![], vec![], vec![], vec![], vec![]);
    let (mut next_kept, mut next_words, mut settled_kept, mut settled) = (0, 0, 0, 0);
    let (mut requests, mut busy, mut speaking, mut commands) = (0, 0, 0, 0);
    let (mut waits, mut waited) = (Vec::new(), 0);
    let mut lines = Vec::new();
    for (scene, run) in runs {
        for item in scene.items.iter().filter(|i| i.kind == "command" && i.wake) {
            commands += 1;
            let overlaps = |u: &Utterance| item.phrases.iter().any(|&(a, b)| a < u.end && u.start < b);
            let last = run.utterances.iter().rfind(|u| overlaps(u));
            let final_at = last.and_then(|u| u.final_at);
            let until = final_at.unwrap_or(item.end + 3 * RATE);
            let heard: Vec<&(usize, String)> =
                run.interims.iter().filter(|(at, _)| *at >= item.start && *at <= until).collect();
            let since_end = |at: usize| ms(at as i64 - item.end as i64);
            let at_first = heard.first().map(|(at, _)| since_end(*at));
            let at_addressed = heard.iter().find(|(_, t)| addressed_now(words, t).is_some()).map(|(at, _)| since_end(*at));
            // Addressed, and two words of command as in the interim before.
            let at_command = heard.windows(2).find_map(|pair| {
                let (_, previous) = pair[0];
                let (at, text) = pair[1];
                addressed_now(words, text)?;
                (agreed_words(&rest(previous), &rest(text)) >= 2).then(|| since_end(*at))
            });
            let at_final = final_at.map(since_end);
            first.extend(at_first);
            addressed.extend(at_addressed);
            command.extend(at_command);
            finals.extend(at_final);
            if let (Some(c), Some(f)) = (at_command, at_final) {
                saved.push(f - c);
            }
            let text = last.and_then(|u| u.text.as_deref()).unwrap_or_default();
            for pair in heard.windows(2) {
                let (previous, current, text) = (rest(&pair[0].1), rest(&pair[1].1), rest(text));
                let agreed = agreed_words(&previous, &current);
                next_kept += agreed;
                next_words += count(&previous);
                settled += agreed;
                settled_kept += agreed.min(agreed_words(&current, &text));
            }
            // Recognizer time while the user spoke, overlapping requests once.
            let (from, to) = (item.start, item.end);
            let mut spans: Vec<(usize, usize)> =
                run.requests.iter().map(|&(a, b)| (a.max(from), b.min(to))).filter(|(a, b)| a < b).collect();
            spans.sort_unstable();
            let mut covered = 0;
            let mut reach = from;
            for (a, b) in spans {
                covered += b.saturating_sub(a.max(reach));
                reach = reach.max(b);
            }
            busy += covered;
            speaking += to - from;
            let sent = run.requests.iter().filter(|&&(a, _)| a >= from && a <= until).count();
            requests += sent;
            // Time the requests sent after the speech (the pause's, the
            // final's) spent behind earlier ones the server was still on.
            let mut sorted = run.requests.clone();
            sorted.sort_unstable();
            let mut wait = 0;
            for (i, &(a, b)) in sorted.iter().enumerate().filter(|(_, (a, _))| *a > to && *a <= until) {
                let busy_until = sorted[..i].iter().map(|&(_, e)| e).max().unwrap_or(0);
                wait += busy_until.min(b).saturating_sub(a);
            }
            waited += usize::from(wait > 0);
            waits.push(ms(wait as i64));
            let show = |v: Option<i64>| v.map_or("-".to_string(), |v| format!("{v:+}"));
            lines.push(format!(
                "| {} | {} | {} | {} | {} | {} | {} | {}% |",
                scene.id,
                show(at_first),
                show(at_addressed),
                show(at_command),
                show(at_final),
                heard.len(),
                sent,
                100 * covered / (to - from).max(1),
            ));
        }
    }
    let pct = |a: usize, b: usize| if b == 0 { 0.0 } else { 100.0 * a as f64 / b as f64 };
    let summary = format!(
        "early start, ms from the end of speech (median): first interim {} ({} of {commands}) | first addressed {} ({}) | \
         two command words agreed twice {} ({}) | final {} ({}) | final minus that {} | command words kept by the next interim \
         {next_kept}/{next_words} ({:.0}%) | words two interims agreed on that the final kept {settled_kept}/{settled} \
         ({:.0}%) | requests per command {:.1} | recognizer busy while speaking {:.0}% | after the speech, requests \
         waited behind earlier ones {} ms median, {} ms worst ({waited} of {commands} commands waited)",
        median(first.clone()),
        first.len(),
        median(addressed.clone()),
        addressed.len(),
        median(command.clone()),
        command.len(),
        median(finals.clone()),
        finals.len(),
        median(saved),
        pct(next_kept, next_words),
        pct(settled_kept, settled),
        requests as f64 / commands.max(1) as f64,
        pct(busy, speaking),
        median(waits.clone()),
        waits.iter().max().map_or("-".to_string(), |m| format!("{m:+}")),
    );
    (summary, lines)
}

fn report(label: &str, tally: &Tally) -> String {
    let pct = |a: usize, b: usize| if b == 0 { 0.0 } else { 100.0 * a as f64 / b as f64 };
    let mut delays = tally.end_delay_ms.clone();
    delays.sort_unstable();
    let median = delays.get(delays.len() / 2).copied().unwrap_or(0);
    format!(
        "{label}: commands {} | missed {} | first word clipped {} | cut mid-sentence {} | wake hit before/now {}/{} | executed ok {} | WER {:.1}% | names {}/{} | median end {} ms | false wake before/now {}/{} | non-speech triggers {}/{} | phantom transcripts {} | stops {} (expected {}) | pauses extended {}",
        tally.commands,
        tally.missed,
        tally.clipped,
        tally.cut,
        tally.wake_before,
        tally.wake_now,
        tally.executed_ok,
        pct(tally.wer_errors, tally.wer_words),
        tally.terms_ok,
        tally.terms,
        median,
        tally.false_wake_before,
        tally.false_wake_now,
        tally.false_triggers,
        tally.negatives,
        tally.phantoms.len(),
        tally.stops,
        tally.stops_expected,
        tally.extended,
    )
}

// ---------------------------------------------------------------- asr / interim

async fn transcribe(
    client: &reqwest::Client,
    server: &str,
    pcm: &[i16],
    language: Option<&str>,
    prompt: Option<&str>,
) -> (String, Duration) {
    let boundary = "voiceevalboundary7d1c";
    let mut body = multipart_field(boundary, "model", "whisper");
    body.extend(multipart_field(boundary, "response_format", "json"));
    if let Some(l) = language {
        body.extend(multipart_field(boundary, "language", l));
    }
    if let Some(p) = prompt {
        body.extend(multipart_field(boundary, "prompt", p));
    }
    body.extend(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n")
            .bytes(),
    );
    body.extend(wav_bytes(pcm));
    body.extend(format!("\r\n--{boundary}--\r\n").bytes());
    let started = Instant::now();
    let reply = client
        .post(format!("{server}/audio/transcriptions"))
        .header("content-type", format!("multipart/form-data; boundary={boundary}"))
        .body(body)
        .send()
        .await
        .expect("whisper server");
    let json: serde_json::Value = reply.json().await.unwrap_or_default();
    (json["text"].as_str().unwrap_or_default().trim().to_string(), started.elapsed())
}

async fn asr(out: &Path, server: &str, name: &str, language: Option<&str>, prompt: Option<&str>, condition: &str) {
    let manifest = load(out);
    let norm = Normalizer::new(&manifest.aliases);
    let client = reqwest::Client::new();
    let words = &manifest.wake_words;
    /// Per group: tallies of the ASR scoring, in the order they are printed.
    type Counts = (usize, usize, usize, usize, usize, usize, usize);
    let mut groups: BTreeMap<String, Counts> = BTreeMap::new();
    let mut lines = Vec::new();
    let mut phantoms = Vec::new();
    let mut latency = Vec::new();
    for scene in manifest.scenes.iter().filter(|s| s.condition == condition) {
        let pcm = scene_pcm(out, scene);
        for item in &scene.items {
            let from = item.start.saturating_sub(300 * MS);
            let to = (item.end + 300 * MS).min(pcm.len());
            let (text, took) = transcribe(&client, server, &pcm[from..to], language, prompt).await;
            latency.push(took.as_millis() as usize);
            if item.kind != "command" {
                if !text.is_empty() {
                    phantoms.push(format!("{}: {text:?}", item.kind));
                }
                continue;
            }
            let wake_before = addressed_before(words, &text).is_some();
            let rest = addressed_now(words, &text);
            let got = norm.tokens(rest.unwrap_or(&text));
            let reference = norm.tokens(&item.reference);
            let errors = edit_distance(&reference, &got);
            let terms_ok = item.terms.iter().filter(|t| got.contains(&t.replace(' ', "_"))).count();
            let group = if item.wake { item.lang.clone() } else { "no-wake".into() };
            let g = groups.entry(group).or_default();
            g.0 += 1;
            g.1 += errors;
            g.2 += reference.len();
            g.3 += usize::from(if item.wake { wake_before } else { !wake_before });
            g.4 += usize::from(if item.wake { rest.is_some() } else { rest.is_none() });
            g.5 += terms_ok;
            g.6 += item.terms.len();
            lines.push(format!("| {} | {errors}/{} | {text} |", item.id, reference.len()));
        }
    }
    latency.sort_unstable();
    println!("## ASR {name} (language {:?}, prompt {:?}, {condition})", language.unwrap_or("server"), prompt.unwrap_or("server"));
    println!("| group | clips | WER | wake ok before | wake ok now | names |");
    println!("|---|---|---|---|---|---|");
    let mut total = (0, 0, 0, 0, 0, 0, 0);
    for (g, v) in &groups {
        println!(
            "| {g} | {} | {:.1}% | {}/{} | {}/{} | {}/{} |",
            v.0, 100.0 * v.1 as f64 / v.2.max(1) as f64, v.3, v.0, v.4, v.0, v.5, v.6
        );
        if g != "no-wake" {
            total.0 += v.0;
            total.1 += v.1;
            total.2 += v.2;
            total.3 += v.3;
            total.4 += v.4;
            total.5 += v.5;
            total.6 += v.6;
        }
    }
    println!(
        "| commands | {} | {:.1}% | {}/{} | {}/{} | {}/{} |",
        total.0, 100.0 * total.1 as f64 / total.2.max(1) as f64, total.3, total.0, total.4, total.0, total.5, total.6
    );
    println!("non-speech clips transcribed as text: {} {:?}", phantoms.len(), phantoms);
    println!("median request {} ms", latency.get(latency.len() / 2).copied().unwrap_or(0));
    for l in lines {
        println!("{l}");
    }
}

async fn interim(out: &Path, server: &str, language: Option<&str>, prompt: Option<&str>) {
    let manifest = load(out);
    let norm = Normalizer::new(&manifest.aliases);
    let client = reqwest::Client::new();
    // Latency for 2, 4 and 8 s of speech: commands joined end to end.
    let mut speech = Vec::new();
    for scene in manifest.scenes.iter().filter(|s| s.condition == "quiet" && s.id.starts_with("mx-")) {
        let pcm = scene_pcm(out, scene);
        let item = &scene.items[0];
        speech.extend_from_slice(&pcm[item.start..item.end]);
    }
    for seconds in [2usize, 4, 8] {
        let clip = &speech[..seconds * RATE];
        let _ = transcribe(&client, server, clip, language, prompt).await;
        let mut times = Vec::new();
        for _ in 0..5 {
            times.push(transcribe(&client, server, clip, language, prompt).await.1.as_millis());
        }
        times.sort_unstable();
        println!("{seconds} s of speech: median {} ms (min {}, max {}) over 5 runs", times[2], times[0], times[4]);
    }
    // Stability: transcribe each command cut at every pause of 300 ms or more
    // (as the early path would) and compare consecutive interim transcripts.
    let (mut kept, mut compared, mut pairs) = (0usize, 0usize, 0usize);
    let (mut in_order, mut whole) = (0usize, 0usize);
    for scene in manifest.scenes.iter().filter(|s| s.condition == "quiet") {
        let pcm = scene_pcm(out, scene);
        let item = &scene.items[0];
        if item.kind != "command" || item.phrases.len() < 2 {
            continue;
        }
        let mut previous: Option<Vec<String>> = None;
        for (i, &(_, end)) in item.phrases.iter().enumerate() {
            let next = item.phrases.get(i + 1).map_or(usize::MAX, |p| p.0);
            if next != usize::MAX && next - end < 300 * MS {
                continue;
            }
            let from = item.start.saturating_sub(400 * MS);
            let (text, _) = transcribe(&client, server, &pcm[from..(end + 300 * MS).min(pcm.len())], language, prompt).await;
            let words = norm.tokens(&text);
            if let Some(prev) = &previous {
                let same = prev.iter().zip(&words).take_while(|(a, b)| a == b).count();
                kept += same;
                compared += prev.len();
                pairs += 1;
                whole += usize::from(same == prev.len());
                let common = common_subsequence(prev, &words);
                in_order += common;
                println!(
                    "| {} | {:?} -> {:?} | {same}/{} kept as a prefix, {common} in order |",
                    item.id,
                    prev.join(" "),
                    words.join(" "),
                    prev.len()
                );
            }
            previous = Some(words);
        }
    }
    println!(
        "Earlier words unchanged between consecutive interim transcripts: {kept}/{compared} ({:.0}%) as an unchanged \
         prefix, {in_order}/{compared} ({:.0}%) found again in order; {whole} of {pairs} pairs kept the whole earlier \
         transcript as a prefix",
        100.0 * kept as f64 / compared.max(1) as f64,
        100.0 * in_order as f64 / compared.max(1) as f64
    );
}

fn frames(out: &Path) {
    let manifest = load(out);
    let mut result = serde_json::Map::new();
    for scene in &manifest.scenes {
        let pcm = scene_pcm(out, scene);
        let n = pcm.len() / earshot::FRAME_SIZE;
        let mut labels = vec![0u8; n];
        for item in &scene.items {
            for &(a, b) in &item.phrases {
                let speech = item.kind == "command";
                for l in &mut labels[a / 256..(b / 256).min(n)] {
                    *l = if speech { 1 } else { 2 };
                }
            }
        }
        let mut scores = serde_json::Map::new();
        for (name, gain) in [("earshot", 1.0f32), ("earshot x4", 4.0), ("earshot x0.33", 0.33)] {
            let mut detector = earshot::Detector::default();
            let p: Vec<f32> = pcm
                .chunks_exact(earshot::FRAME_SIZE)
                .map(|f| {
                    let f: Vec<i16> = f.iter().map(|&s| (f32::from(s) * gain).clamp(-32768.0, 32767.0) as i16).collect();
                    detector.predict(f.as_slice()).as_f32()
                })
                .collect();
            scores.insert(name.into(), serde_json::json!(p));
        }
        result.insert(
            scene.id.clone(),
            serde_json::json!({"labels": labels, "scores": scores, "file": format!("scenes/{}.wav", scene.id)}),
        );
    }
    std::fs::write(out.join("frames.json"), serde_json::to_vec(&result).unwrap()).unwrap();
    println!("wrote {}", out.join("frames.json").display());
}

fn write_report(out: &Path, manifest: &Manifest, label: &str, runs: &[(Scene, SceneRun)]) {
    let (tally, lines) = score(manifest, runs);
    let mut summary = report(label, &tally);
    for condition in ["quiet", "loud"] {
        let subset: Vec<(Scene, SceneRun)> =
            runs.iter().filter(|(s, _)| s.condition == condition).cloned().collect();
        if !subset.is_empty() {
            summary.push_str(&format!("\n  {}", report(condition, &score(manifest, &subset).0)));
        }
    }
    let mut text = format!("# {}\n\n", summary.replace("\n  ", "\n\n- "));
    text.push_str("| scene | result | detail | heard -> acted on |\n|---|---|---|---|\n");
    for l in &lines {
        text.push_str(l);
        text.push('\n');
    }
    text.push_str(&format!("\nphantoms: {:?}\n", tally.phantoms));
    let (timing, rows) = early(manifest, runs);
    text.push_str(&format!("\n## {timing}\n\n| scene | first interim | first addressed | command agreed | final | interims | requests | busy while speaking |\n|---|---|---|---|---|---|---|---|\n"));
    for row in &rows {
        text.push_str(row);
        text.push('\n');
    }
    summary.push_str(&format!("\n  {timing}"));
    let reports = out.join("reports");
    std::fs::create_dir_all(&reports).unwrap();
    std::fs::write(reports.join(format!("{label}.md")), &text).unwrap();
    std::fs::write(
        reports.join(format!("{label}.json")),
        serde_json::to_vec_pretty(&runs.iter().map(|(s, r)| (s.id.clone(), r)).collect::<Vec<_>>()).unwrap(),
    )
    .unwrap();
    println!("{summary}");
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    std::fs::create_dir_all(&cli.out).unwrap();
    match cli.cmd {
        Cmd::Corpus { corpus } => build_corpus(&cli.out, &corpus),
        Cmd::Frames => frames(&cli.out),
        Cmd::Asr { server, name, language, prompt, condition } => {
            asr(&cli.out, &server, &name, language.as_deref(), prompt.as_deref(), &condition).await
        }
        Cmd::Rescore { label } => {
            let manifest = load(&cli.out);
            let saved: Vec<(String, SceneRun)> =
                serde_json::from_slice(&std::fs::read(cli.out.join("reports").join(format!("{label}.json"))).unwrap())
                    .unwrap();
            let runs: Vec<(Scene, SceneRun)> = saved
                .into_iter()
                .filter_map(|(id, run)| Some((manifest.scenes.iter().find(|s| s.id == id)?.clone(), run)))
                .collect();
            write_report(&cli.out, &manifest, &label, &runs);
        }
        Cmd::Interim { server, language, prompt } => {
            interim(&cli.out, &server, language.as_deref(), prompt.as_deref()).await
        }
        Cmd::Gate { mode, server, silence, early, min_speech, speed, language, prompt, only, label, interim } => {
            tracing::subscriber::set_global_default(
                tracing_subscriber::registry()
                    .with(tracing_subscriber::filter::LevelFilter::DEBUG)
                    .with(Capture),
            )
            .unwrap();
            let manifest = load(&cli.out);
            let sensitivity = match mode.as_str() {
                "standard" => SpeechSensitivity::Standard,
                "high" => SpeechSensitivity::High,
                "neural" => SpeechSensitivity::Neural,
                other => panic!("unknown mode {other}"),
            };
            let cfg = ControlConfig {
                wake_enabled: true,
                wake_words: manifest.wake_words.clone(),
                early_asr_ms: early,
                min_silence_ms: silence,
                min_speech_ms: min_speech,
                speech_sensitivity: sensitivity,
                interim_ms: interim,
                ..Default::default()
            };
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
            let state = Arc::new(Proxy::default());
            tokio::spawn(proxy(listener, server.clone(), language.clone(), prompt.clone(), state.clone()));
            let mut runs = Vec::new();
            let label = label.unwrap_or_else(|| match interim {
                0 => format!("{mode}-s{silence}-e{early}"),
                n => format!("{mode}-s{silence}-e{early}-i{n}"),
            });
            for scene in manifest.scenes.iter().filter(|s| only.as_deref().is_none_or(|o| s.id.contains(o))) {
                let started = Instant::now();
                let run = run_scene(scene_pcm(&cli.out, scene), &cfg, &endpoint, &state, speed).await;
                eprintln!(
                    "{:<20} {} utterance(s), {} extended pause(s) {:?} in {:.1}s",
                    scene.id,
                    run.utterances.len(),
                    run.extended.len(),
                    run.utterances.iter().map(|u| u.text.clone().or(u.dropped.clone()).unwrap_or_default()).collect::<Vec<_>>(),
                    started.elapsed().as_secs_f32()
                );
                runs.push((scene.clone(), run));
            }
            write_report(&cli.out, &manifest, &label, &runs);
        }
    }
}
