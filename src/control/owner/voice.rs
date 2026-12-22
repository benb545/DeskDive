//! Fork: how loud the microphone is, for Jupie's aura and mouth
//! ([`Overlay::set_voice_level`]).
//!
//! Every packet the microphone captures passes the capture stream that
//! `Owner::listen` opens, on its way to the recognizer. This measures it
//! there, on the same samples: no second reader, no copy. The speech code's
//! own measures do not fit: the onset gate's RMS windows run only while no
//! duplex brain takes the audio, and the neural detector, only with
//! `speech_sensitivity = "neural"`, scores how voice-like a frame is, not how
//! loud. While the overlay does not ask for a level (any face but Jupie, or
//! the overlay hidden) a packet costs one call that reads a flag; while the
//! microphone is muted there is no capture stream at all.
//!
//! The mapping to the prototype's `setLevel(0..1)`: the RMS of each 1/15 s
//! of audio, in dBFS, from a floor to [`CEILING_DB`]. The floor is the
//! room's own noise plus [`ABOVE_NOISE_DB`], never below [`FLOOR_DB`]. The
//! noise is the quietest window of the last [`NOISE_SECONDS`]: speech has
//! pauses, a fan or a busy office has none, and it is capped at
//! [`NOISE_MAX_DB`] so a long held sound cannot mute the meter. The result
//! rises at once and falls within about half a second, like a VU meter; the
//! page eases it once more (`lv` follows `level` with a 70 ms lag).

use super::*;
use crate::overlay::Overlay;

/// Samples per level: 15 levels a second at 16 kHz.
const TICK: usize = 16_000 / 15;
/// Quieter than this is silence, however quiet the room.
const FLOOR_DB: f32 = -50.;
/// The room's noise plus this much is silence.
const ABOVE_NOISE_DB: f32 = 10.;
/// This loud and above is the full level: close, raised speech.
const CEILING_DB: f32 = -15.;
/// The noise is the quietest window this far back, between these bounds.
const NOISE_SECONDS: usize = 4;
const NOISE_MIN_DB: f32 = -70.;
const NOISE_MAX_DB: f32 = -38.;
/// The noise assumed for the first second the microphone is open: a quiet
/// room. Someone already speaking when it opens is heard at full range;
/// a noisy room reads as a little voice for that second.
const NOISE_START_DB: f32 = -60.;
/// How much of the way to a louder or quieter level each step goes.
const ATTACK: f32 = 0.7;
const RELEASE: f32 = 0.5;

/// RMS levels of fixed windows of microphone audio, mapped and smoothed.
pub(super) struct Meter {
    energy: u64,
    samples: usize,
    /// Samples of this window that were speaker echo, counted as silence.
    echo: usize,
    /// The last windows' levels in dBFS, for the noise.
    recent: VecDeque<f32>,
    level: f32,
}

impl Default for Meter {
    fn default() -> Self {
        Self {
            energy: 0,
            samples: 0,
            echo: 0,
            recent: VecDeque::new(),
            level: 0.,
        }
    }
}

impl Meter {
    /// `pcm`, or as many silent samples when `pcm` is speaker echo the
    /// recognizer does not get. Calls `level` once per finished window.
    pub(super) fn push(&mut self, pcm: &[i16], echo: bool, mut level: impl FnMut(f32)) {
        for &sample in pcm {
            if echo {
                self.echo += 1;
            } else {
                self.energy += u64::from(sample.unsigned_abs()).pow(2);
            }
            self.samples += 1;
            if self.samples == TICK {
                level(self.step());
            }
        }
    }

    /// Forget the window in progress, keep what was learned of the room.
    pub(super) fn pause(&mut self) {
        (self.energy, self.samples, self.echo, self.level) = (0, 0, 0, 0.);
    }

    /// The room's noise in dBFS.
    fn noise(&self) -> f32 {
        let start = if self.recent.len() < 15 {
            NOISE_START_DB
        } else {
            f32::MAX
        };
        let quietest = self.recent.iter().copied().fold(start, f32::min);
        quietest.clamp(NOISE_MIN_DB, NOISE_MAX_DB)
    }

    fn step(&mut self) -> f32 {
        let rms = (self.energy as f64 / self.samples as f64).sqrt() as f32;
        let db = 20. * (rms.max(1.) / 32_768.).log10();
        // Echo is not the room: a window that was mostly echo says nothing.
        if self.echo * 2 < self.samples {
            if self.recent.len() == NOISE_SECONDS * 15 {
                self.recent.pop_front();
            }
            self.recent.push_back(db);
        }
        (self.energy, self.samples, self.echo) = (0, 0, 0);
        let floor = FLOOR_DB.max(self.noise() + ABOVE_NOISE_DB);
        let target = ((db - floor) / (CEILING_DB - floor)).clamp(0., 1.);
        let pace = if target > self.level { ATTACK } else { RELEASE };
        self.level += pace * (target - self.level);
        if self.level < 0.01 {
            self.level = 0.;
        }
        (self.level * 100.).round() / 100.
    }
}

/// The meter on the microphone stream, telling the overlay.
pub(super) struct VoiceLevel {
    overlay: Arc<dyn Overlay>,
    meter: Meter,
    /// The overlay was told a level above zero.
    told: bool,
}

impl VoiceLevel {
    pub(super) fn new(overlay: Arc<dyn Overlay>) -> Self {
        Self {
            overlay,
            meter: Meter::default(),
            told: false,
        }
    }

    /// A packet the microphone captured; `echo` when the recognizer does
    /// not get it because the speaker is playing.
    pub(super) fn heard(&mut self, pcm: &[i16], echo: bool) {
        if !self.overlay.wants_voice_level() {
            self.quiet();
            return;
        }
        let (overlay, told) = (&self.overlay, &mut self.told);
        self.meter.push(pcm, echo, |level| {
            overlay.set_voice_level(level);
            *told = level > 0.;
        });
    }

    fn quiet(&mut self) {
        if std::mem::take(&mut self.told) {
            self.overlay.set_voice_level(0.);
        }
        self.meter.pause();
    }
}

impl Drop for VoiceLevel {
    /// The microphone closed: muted, stopped or reopened.
    fn drop(&mut self) {
        self.quiet();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One second of a sine wave at `db` dBFS RMS.
    fn tone(db: f32) -> Vec<i16> {
        let amplitude = 32_768. * 10f32.powf(db / 20.) * std::f32::consts::SQRT_2;
        (0..16_000)
            .map(|i| (amplitude * (i as f32 * 0.137).sin()) as i16)
            .collect()
    }

    fn levels(meter: &mut Meter, pcm: &[i16]) -> Vec<f32> {
        let mut out = vec![];
        for packet in pcm.chunks(320) {
            meter.push(packet, false, |l| out.push(l));
        }
        out
    }

    #[test]
    fn fifteen_levels_a_second_from_a_quiet_room_to_speech() {
        let mut m = Meter::default();
        let quiet = levels(&mut m, &tone(-62.));
        assert_eq!(quiet.len(), 15);
        assert!(quiet.iter().all(|&l| l == 0.), "{quiet:?}");
        // Conversational speech near a laptop: about -25 dBFS.
        let speech = levels(&mut m, &tone(-25.));
        assert_eq!(speech.len(), 15);
        assert!(speech[0] >= 0.35, "rises at once: {speech:?}");
        let held = *speech.last().unwrap();
        assert!((0.6..0.75).contains(&held), "{held}");
        // Raised, close speech fills the range.
        assert_eq!(*levels(&mut m, &tone(-12.)).last().unwrap(), 1.);
        // Silence again: gone within half a second.
        let after = levels(&mut m, &tone(-62.));
        // (The first window still holds the end of the loud second.)
        assert!(
            after[1] <= 0.5 && after[3] < 0.15 && after[7] == 0.,
            "{after:?}"
        );
    }

    #[test]
    fn a_noisy_room_is_silence_and_speech_still_rises_above_it() {
        let mut m = Meter::default();
        // A fan or a busy office at -42 dBFS: a little voice for the first
        // second, then silence.
        let first = levels(&mut m, &tone(-42.));
        assert!(first[0] > 0. && first[0] < 0.3, "{first:?}");
        let fan = levels(&mut m, &tone(-42.));
        assert!((m.noise() + 42.).abs() < 0.5, "{}", m.noise());
        assert_eq!(fan[4..], [0.; 11], "{fan:?}");
        let speech = *levels(&mut m, &tone(-22.)).last().unwrap();
        assert!((0.55..0.65).contains(&speech), "{speech}");
        // Sentences with pauses keep the room's noise where it is.
        for _ in 0..4 {
            levels(&mut m, &tone(-22.));
            levels(&mut m, &tone(-42.)[..4_000]);
        }
        assert!((m.noise() + 42.).abs() < 0.5, "{}", m.noise());
        // A sound held for many seconds is capped as noise: still heard.
        for _ in 0..6 {
            levels(&mut m, &tone(-22.));
        }
        assert_eq!(m.noise(), NOISE_MAX_DB);
        assert!(*levels(&mut m, &tone(-22.)).last().unwrap() > 0.4);
    }

    #[test]
    fn speaker_echo_counts_as_silence() {
        let mut m = Meter::default();
        levels(&mut m, &tone(-20.));
        let mut out = vec![];
        for packet in tone(-20.).chunks(320) {
            m.push(packet, true, |l| out.push(l));
        }
        assert_eq!(out.len(), 15);
        assert_eq!(*out.last().unwrap(), 0.);
    }

    #[derive(Default)]
    struct Face {
        wants: std::sync::atomic::AtomicBool,
        told: Mutex<Vec<f32>>,
        presentation: crate::overlay::PresentationSlot,
    }

    impl Overlay for Face {
        fn presentation_slot(&self) -> &crate::overlay::PresentationSlot {
            &self.presentation
        }
        fn present(&self, _: Scene) -> BoxFuture<'_, Result<(), crate::overlay::OverlayError>> {
            Box::pin(async { Ok(()) })
        }
        fn events(&self) -> BoxStream<'static, Result<OverlayEvent, crate::overlay::OverlayError>> {
            Box::pin(futures::stream::pending())
        }
        fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), crate::overlay::OverlayError>> {
            Box::pin(async { Ok(()) })
        }
        fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), crate::overlay::OverlayError>> {
            Box::pin(async { Ok(()) })
        }
        fn wants_voice_level(&self) -> bool {
            self.wants.load(Ordering::Relaxed)
        }
        fn set_voice_level(&self, level: f32) {
            self.told.lock().unwrap().push(level);
        }
    }

    #[test]
    fn only_a_face_that_asks_is_told_and_it_hears_zero_when_the_mic_closes() {
        let face = Arc::new(Face::default());
        let mut voice = VoiceLevel::new(face.clone());
        let speech = tone(-25.);
        for packet in speech.chunks(320) {
            voice.heard(packet, false);
        }
        assert!(face.told.lock().unwrap().is_empty(), "nobody asked");
        face.wants.store(true, Ordering::Relaxed);
        for packet in speech.chunks(320) {
            voice.heard(packet, false);
        }
        assert_eq!(face.told.lock().unwrap().len(), 15);
        // Hidden: told zero once, then nothing.
        face.wants.store(false, Ordering::Relaxed);
        for packet in speech.chunks(320) {
            voice.heard(packet, false);
        }
        assert_eq!(face.told.lock().unwrap().len(), 16);
        assert_eq!(face.told.lock().unwrap().last(), Some(&0.));
        // Shown again and closed while speech was heard.
        face.wants.store(true, Ordering::Relaxed);
        for packet in speech[..8_000].chunks(320) {
            voice.heard(packet, false);
        }
        drop(voice);
        assert_eq!(face.told.lock().unwrap().last(), Some(&0.));
    }
}
