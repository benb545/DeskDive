//! Live caption states, frame strips and 60 fps frame sequences, rendered
//! as the HUD draws them: the same word model, layout and painter on a fake
//! clock. Run with
//! `DESKDIVE_HUD_CAPTIONS=<dir> cargo test --lib overlay::gallery::captions -- --ignored`.
use super::*;
use crate::overlay::caption::{CaptionAddress, CaptionAddress::*, CaptionUpdate, Captions};
use std::time::Duration;

#[derive(Clone)]
enum Event {
    Say(&'static str, usize, CaptionAddress, bool),
    State(PillState),
}
use Event::*;

/// Speech events at milliseconds from the start.
type Script = Vec<(u32, Event)>;

/// The material backdrop for one frame size, blurred once.
struct Stage {
    plain: Pixmap,
    tinted: Pixmap,
    pad: u32,
}

impl Stage {
    fn new(width: u32, height: u32, scale: f32) -> Self {
        let plain = backdrop(width, height, scale);
        let mut tinted = blur(&plain, (10. * scale) as usize);
        for px in tinted.data_mut().chunks_mut(4) {
            for c in &mut px[..3] {
                *c = (*c as f32 * 0.42 + 30. * 0.58) as u8;
            }
        }
        Self {
            plain,
            tinted,
            pad: (24. * scale) as u32,
        }
    }

    /// The Pill on the desktop with its right edge fixed, as on screen.
    fn compose(&self, pill: &Pixmap, radius: u32) -> Pixmap {
        let mut out = self.plain.clone();
        let rect = Rect {
            x: (out.width() - self.pad - pill.width()) as i32,
            y: self.pad as i32,
            width: pill.width(),
            height: pill.height(),
        };
        let mut mask = tiny_skia::Mask::new(out.width(), out.height()).unwrap();
        mask.fill_path(
            &squircle(rect, radius as f32).unwrap(),
            tiny_skia::FillRule::Winding,
            true,
            Transform::identity(),
        );
        out.draw_pixmap(
            0,
            0,
            self.tinted.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            Some(&mask),
        );
        out.draw_pixmap(
            rect.x,
            rect.y,
            pill.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        out
    }
}

/// The HUD's caption path on a fake clock.
struct Sim<'a> {
    renderer: &'a mut Renderer,
    captions: Captions,
    state: PillState,
    scale: f32,
    host: Rect,
    start: Instant,
    script: Script,
    next: usize,
    /// The state cross-fade of material backends: the old frame and when.
    fade: Option<(Pixmap, f32)>,
    last: Option<Pixmap>,
    stage: Stage,
}

impl<'a> Sim<'a> {
    fn new(renderer: &'a mut Renderer, scale: f32, script: Script) -> Self {
        let host = Rect {
            width: (HOST.width as f32 * scale) as u32,
            height: (HOST.height as f32 * scale) as u32,
            ..HOST
        };
        let pad = (24. * scale) as u32;
        let width = (448. * scale) as u32 + 2 * pad;
        let height = (44. * scale) as u32 + 2 * pad;
        Self {
            renderer,
            captions: Captions::default(),
            state: PillState::Listening,
            scale,
            host,
            start: Instant::now(),
            script,
            next: 0,
            fade: None,
            last: None,
            stage: Stage::new(width, height, scale),
        }
    }

    fn at(&self, ms: f32) -> Instant {
        let d = Duration::from_secs_f64(ms.abs() as f64 / 1000.);
        if ms >= 0. {
            self.start + d
        } else {
            self.start - d
        }
    }

    fn layout(&mut self) -> PillLayout {
        let scene = Scene {
            revision: 1,
            bounds: self.host,
            shapes: vec![],
            pill: self.state.clone(),
        };
        let options = HudOptions {
            scale: Some(self.scale),
            ..Default::default()
        };
        let layout = PillLayout::live_with_fonts(
            &scene,
            self.host,
            options,
            &HudPresentation::None,
            &mut self.renderer.fonts,
        );
        let metrics = self.renderer.caption_metrics(&layout);
        self.captions.set_metrics(metrics);
        layout
    }

    fn apply(&mut self, upto: f32) {
        while let Some((ms, event)) = self.script.get(self.next).cloned() {
            if ms as f32 > upto {
                break;
            }
            self.next += 1;
            let now = self.at(ms as f32);
            let _ = self.layout();
            let scale = self.scale;
            let renderer = &mut *self.renderer;
            let mut measure = |t: &str| renderer.caption_width(t, scale);
            match event {
                Say(text, stable_words, address, is_final) => self.captions.update(
                    now,
                    CaptionUpdate {
                        text: text.into(),
                        stable_words,
                        address,
                        is_final,
                    },
                    &mut measure,
                ),
                State(state) => {
                    self.fade = self.last.clone().map(|p| (p, ms as f32));
                    self.state = state;
                }
            }
        }
    }

    /// The Pill alone at `ms`.
    fn pill(&mut self, ms: f32) -> (Pixmap, u32) {
        self.apply(ms);
        let now = self.at(ms);
        let mut layout = self.layout();
        let scale = self.scale;
        let frame = {
            let renderer = &mut *self.renderer;
            self.captions
                .frame(now, &mut |t: &str| renderer.caption_width(t, scale))
        };
        if let Some(f) = &frame {
            let width = layout.caption_width(f.width);
            layout.widen_to(width, 1.);
        }
        let look = PillLook {
            material: true,
            ..Default::default()
        };
        let fresh = self
            .renderer
            .pill_frame(&self.state, &layout, "", None, None, look, frame.as_ref())
            .unwrap();
        let pill = match &self.fade {
            Some((old, t0))
                if ms - t0 < 160.
                    && (old.width(), old.height()) == (fresh.width(), fresh.height()) =>
            {
                let t = (ms - t0) / 160.;
                blend(old, &fresh, 1. - (1. - t).powi(3))
            }
            _ => fresh,
        };
        self.last = Some(pill.clone());
        (pill, layout.radius())
    }

    fn shot(&mut self, ms: f32) -> Pixmap {
        let (pill, radius) = self.pill(ms);
        self.stage.compose(&pill, radius)
    }

    /// Frames at 60 per second from `from` to `to` milliseconds.
    fn frames(&mut self, from: f32, to: f32) -> Vec<Pixmap> {
        let mut out = Vec::new();
        let mut k = 0;
        loop {
            let ms = from + k as f32 * 1000. / 60.;
            if ms > to {
                return out;
            }
            out.push(self.shot(ms));
            k += 1;
        }
    }
}

fn blend(from: &Pixmap, to: &Pixmap, t: f32) -> Pixmap {
    let mut out = to.clone();
    for (o, f) in out.data_mut().iter_mut().zip(from.data()) {
        *o = (*f as f32 + (*o as f32 - *f as f32) * t).round() as u8;
    }
    out
}

/// Words arriving one interim transcript at a time.
fn dictation() -> Script {
    vec![
        (0, Say("Claude", 0, Addressed, false)),
        (420, Say("Claude open", 1, Addressed, false)),
        (640, Say("Claude open the", 2, Addressed, false)),
        (900, Say("Claude open the calendar", 2, Addressed, false)),
        (
            1150,
            Say("Claude open the calendar for", 4, Addressed, false),
        ),
        (
            1400,
            Say("Claude open the calendar for to", 4, Addressed, false),
        ),
        (
            1600,
            Say("Claude open the calendar for tomorrow", 5, Addressed, false),
        ),
        (
            1850,
            Say(
                "Claude open the calendar for tomorrow morning and",
                6,
                Addressed,
                false,
            ),
        ),
        (
            2150,
            Say(
                "Claude open the calendar for tomorrow morning and invite Dana",
                8,
                Addressed,
                false,
            ),
        ),
        (
            2500,
            Say(
                "Claude open the calendar for tomorrow morning and invite Dana",
                10,
                Addressed,
                true,
            ),
        ),
        (2560, State(PillState::Running)),
    ]
}

fn hebrew() -> Script {
    vec![
        (0, Say("Claude", 0, Addressed, false)),
        (400, Say("Claude תפתח", 1, Addressed, false)),
        (650, Say("Claude תפתח את", 2, Addressed, false)),
        (900, Say("Claude תפתח את Google", 3, Addressed, false)),
        (
            1100,
            Say("Claude תפתח את Google Chrome", 3, Addressed, false),
        ),
        (
            1400,
            Say("Claude תפתח את Google Chrome ותחפש", 5, Addressed, false),
        ),
        (
            1700,
            Say(
                "Claude תפתח את Google Chrome ותחפש טיסות לפריז",
                6,
                Addressed,
                false,
            ),
        ),
        (
            2100,
            Say(
                "Claude תפתח את Google Chrome ותחפש טיסות לפריז.",
                8,
                Addressed,
                true,
            ),
        ),
        (2160, State(PillState::Running)),
    ]
}

fn ignored() -> Script {
    vec![
        (0, Say("so", 0, Unaddressed, false)),
        (300, Say("so I told", 1, Unaddressed, false)),
        (600, Say("so I told him the", 3, Unaddressed, false)),
        (
            850,
            Say("so I told him the meeting is", 4, Unaddressed, false),
        ),
        (
            1150,
            Say(
                "so I told him the meeting is at noon",
                6,
                Unaddressed,
                false,
            ),
        ),
        (
            1450,
            Say("so I told him the meeting is at noon", 8, Unaddressed, true),
        ),
    ]
}

fn armed() -> Script {
    vec![
        (0, Say("Claude", 0, Armed, false)),
        (500, Say("Claude", 1, Armed, true)),
        (2200, Say("what's", 0, Armed, false)),
        (2450, Say("what's the weather", 1, Armed, false)),
        (2750, Say("what's the weather in Lisbon", 3, Armed, false)),
        (
            3050,
            Say("what's the weather in Lisbon", 5, Addressed, true),
        ),
        (3110, State(PillState::Running)),
    ]
}

/// One settled caption.
fn still(text: &'static str, stable: usize, address: CaptionAddress, fin: bool) -> Script {
    vec![(0, Say(text, stable, address, fin))]
}

fn strip(sim: &mut Sim<'_>, times: &[f32]) -> Vec<Pixmap> {
    times.iter().map(|&ms| sim.shot(ms)).collect()
}

fn write_frames(dir: &std::path::Path, name: &str, frames: &[Pixmap]) {
    let dir = dir.join("frames").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (i, f) in frames.iter().enumerate() {
        save(f, &dir.join(format!("{i:04}.png")));
    }
}

#[test]
#[ignore = "writes PNG files for visual review"]
fn render_captions() {
    let Some(dir) = std::env::var_os("DESKDIVE_HUD_CAPTIONS") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let only = std::env::var("DESKDIVE_HUD_CAPTIONS_ONLY").unwrap_or_default();
    let wants = |name: &str| only.is_empty() || only.split(',').any(|o| name.starts_with(o));
    let mut renderer = Renderer::new();
    for scale in [1f32, 2.] {
        let tag = if scale == 1. { "1x" } else { "2x" };
        if wants("states") {
            let states: Vec<(&str, Script, f32)> = vec![
                (
                    "neutral",
                    still("so I told him the meeting", 3, Unaddressed, false),
                    1200.,
                ),
                (
                    "addressed",
                    still("Claude open the calendar for", 3, Addressed, false),
                    1200.,
                ),
                ("armed", still("Claude", 1, Armed, true), 1200.),
                (
                    "ignored-fade",
                    still("so I told him the meeting", 5, Unaddressed, true),
                    820.,
                ),
                (
                    "long-words",
                    still(
                        "check internationalization supercalifragilisticexpialidocious",
                        1,
                        Addressed,
                        false,
                    ),
                    1200.,
                ),
                (
                    "hebrew",
                    still("תפתח את היומן של מחר בבוקר", 3, Addressed, false),
                    1200.,
                ),
                (
                    "mixed-rtl",
                    still("תפתח את Google Chrome ותחפש", 3, Addressed, false),
                    1200.,
                ),
                (
                    "mixed-ltr",
                    still("send שלום עולם to Dana", 3, Addressed, false),
                    1200.,
                ),
                (
                    "numbers",
                    still("Call 911, then text 2026-12-22.", 6, Addressed, false),
                    1200.,
                ),
            ];
            let mut frames = Vec::new();
            for (name, script, ms) in states {
                let mut sim = Sim::new(&mut renderer, scale, script);
                let shot = sim.shot(ms);
                save(&shot, &dir.join(format!("state-{name}@{tag}.png")));
                frames.push(shot);
            }
            save(
                &sheet(&frames, scale),
                &dir.join(format!("sheet-states@{tag}.png")),
            );
        }
        let strips: Vec<(&str, Script, Vec<f32>)> = vec![
            (
                "pop",
                vec![
                    (0, Say("open the", 2, Addressed, false)),
                    (1000, Say("open the calendar", 2, Addressed, false)),
                ],
                vec![
                    990., 1017., 1033., 1050., 1067., 1100., 1133., 1167., 1217., 1300., 1450.,
                ],
            ),
            (
                "batch",
                vec![
                    (0, Say("Claude", 1, Addressed, false)),
                    (
                        1000,
                        Say("Claude search for flights to Paris", 1, Addressed, false),
                    ),
                ],
                vec![
                    990., 1033., 1083., 1133., 1183., 1233., 1283., 1333., 1400., 1500., 1700.,
                ],
            ),
            (
                "revision",
                vec![
                    (0, Say("search flights two", 1, Addressed, false)),
                    (1000, Say("search flights to Paris", 2, Addressed, false)),
                ],
                vec![990., 1033., 1067., 1100., 1133., 1167., 1217., 1300., 1450.],
            ),
            (
                "roll",
                vec![
                    (0, Say("one two three four five", 5, Addressed, false)),
                    (
                        1000,
                        Say("one two three four five sixty", 5, Addressed, false),
                    ),
                ],
                vec![
                    990., 1017., 1050., 1083., 1117., 1150., 1200., 1267., 1350., 1500.,
                ],
            ),
            (
                "final-hold",
                vec![
                    (0, Say("Claude open the calendar", 2, Addressed, false)),
                    (900, Say("Claude open the calendar", 4, Addressed, true)),
                    (960, State(PillState::Running)),
                ],
                vec![
                    850., 970., 1010., 1060., 1120., 1500., 2350., 2420., 2480., 2540., 2600.,
                    2700., 2900., 3100.,
                ],
            ),
            (
                "ignored",
                ignored(),
                vec![
                    1300., 1500., 1700., 1900., 2000., 2050., 2100., 2150., 2200., 2400.,
                ],
            ),
            (
                "hebrew",
                vec![
                    (0, Say("תפתח את", 2, Addressed, false)),
                    (1000, Say("תפתח את היומן", 2, Addressed, false)),
                ],
                vec![990., 1033., 1067., 1100., 1167., 1300., 1450.],
            ),
        ];
        for (name, script, times) in strips {
            if !wants(&format!("strip-{name}")) {
                continue;
            }
            let mut sim = Sim::new(&mut renderer, scale, script);
            let frames = strip(&mut sim, &times);
            save(
                &sheet(&frames, scale),
                &dir.join(format!("strip-{name}@{tag}.png")),
            );
        }
        if wants("strip-wake") {
            let mut sim = Sim::new(
                &mut renderer,
                scale,
                vec![
                    (0, Say("hey", 0, Unaddressed, false)),
                    (1000, Say("hey Claude", 1, Addressed, false)),
                    (1600, Say("hey Claude open", 2, Addressed, false)),
                ],
            );
            let frames = strip(
                &mut sim,
                &[
                    990., 1017., 1050., 1100., 1150., 1200., 1300., 1400., 1550., 1800., 2200.,
                ],
            );
            save(
                &sheet(&frames, scale),
                &dir.join(format!("strip-wake@{tag}.png")),
            );
        }
        if wants("strip-reduce") {
            let mut sim = Sim::new(
                &mut renderer,
                scale,
                vec![
                    (0, Say("hey", 0, Unaddressed, false)),
                    (500, Say("hey Claude open the", 2, Addressed, false)),
                    (
                        1500,
                        Say("hey Claude open the calendar now", 2, Addressed, false),
                    ),
                ],
            );
            sim.captions.reduce_motion = true;
            let frames = strip(
                &mut sim,
                &[
                    400., 520., 560., 600., 700., 900., 1520., 1560., 1600., 1650., 1700., 1900.,
                ],
            );
            save(
                &sheet(&frames, scale),
                &dir.join(format!("strip-reduce-motion@{tag}.png")),
            );
        }
    }
    // 60 fps frame sequences at 2x, for ffmpeg.
    let animations: Vec<(&str, Script, f32)> = vec![
        ("dictation", dictation(), 4900.),
        ("hebrew", hebrew(), 4500.),
        ("ignored", ignored(), 2700.),
        ("armed", armed(), 5400.),
    ];
    for (name, script, end) in animations {
        if !wants(&format!("anim-{name}")) {
            continue;
        }
        let mut sim = Sim::new(&mut renderer, 2., script);
        let frames = sim.frames(-200., end);
        write_frames(&dir, name, &frames);
    }
}
