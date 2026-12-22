//! Jupie as the overlay draws it, for visual review: the real worker drives
//! a fake display (1512 x 945 points at 2x) and each case is composited over
//! a desktop-like backdrop. The caption pill, the quick panel and every
//! position are the overlay's own pixels; the glass behind them is
//! approximated (a blur and the HUD material's darkening); the character is
//! the page rendered by headless Chrome. Run
//!
//! ```text
//! DESKDIVE_JUPIE_GALLERY=<dir> cargo test --lib native::character::gallery -- --ignored
//! node assets/jupie/check/orbs.mjs <dir>
//! DESKDIVE_JUPIE_GALLERY=<dir> cargo test --lib native::character::gallery -- --ignored
//! ```
//!
//! The first run writes each case's page and `orbs.json`; `orbs.mjs` renders
//! their characters; the second run composites them. Without them a plain
//! disc stands in for the character.
use super::tests::{DOCK, Fake, WORK, hud, orb, overlay, show, tap};
use super::*;
use crate::config::HudPosition;
use crate::overlay::caption::{CaptionAddress, CaptionUpdate};
use image::{Rgba, RgbaImage};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tiny_skia::{Mask, PixmapPaint, Transform};

struct Case {
    name: &'static str,
    position: Option<HudPosition>,
    state: PillState,
    setup: fn(&mut Hud<Fake>),
    /// Messages for the character page after it settles: one-shot cues.
    after: Vec<Value>,
    /// Seconds the page runs after them.
    hold: f32,
}

fn case(name: &'static str, state: PillState, setup: fn(&mut Hud<Fake>)) -> Case {
    Case {
        name,
        position: None,
        state,
        setup,
        after: vec![],
        hold: 0.,
    }
}

fn at(x: f32, y: f32) -> Option<HudPosition> {
    Some(HudPosition::new("main", x, y))
}

fn cue(hud: &Hud<Fake>, seq: u64, kind: HudCueKind) {
    hud.shared.feedback.lock().unwrap().push(HudCue {
        generation_id: 7,
        seq,
        at: Instant::now(),
        kind,
    });
}

fn say(hud: &Hud<Fake>, seq: u64, text: &str, address: CaptionAddress) {
    cue(
        hud,
        seq,
        HudCueKind::Caption(CaptionUpdate {
            text: text.into(),
            stable_words: text.split(' ').count(),
            address,
            is_final: false,
        }),
    );
}

fn nothing(_: &mut Hud<Fake>) {}

fn cases() -> Vec<Case> {
    vec![
        case("idle", PillState::Listening, nothing),
        case("hearing", PillState::Listening, |h| {
            say(
                h,
                1,
                "what is the weather like",
                CaptionAddress::Unaddressed,
            )
        }),
        Case {
            after: vec![json!({ "cue": "ack" })],
            hold: 0.3,
            ..case("woken", PillState::Listening, |h| {
                say(h, 1, "Claude open my calendar", CaptionAddress::Addressed)
            })
        },
        case("thinking", PillState::Running, |h| {
            cue(h, 1, HudCueKind::Phase(HudPhase::Clicking))
        }),
        Case {
            after: vec![json!({ "reply": 12 })],
            hold: 0.12,
            ..case("speaking", PillState::Listening, |h| {
                overlay(h).card_told(120);
            })
        },
        case("asking", PillState::Listening, |h| {
            overlay(h).card_waiting(true);
        }),
        case("paused-moved", PillState::Paused, |h| {
            cue(
                h,
                1,
                HudCueKind::Notice(
                    "You moved the mouse. Say \u{201c}Claude, continue\u{201d}".into(),
                ),
            )
        }),
        case("paused-clicked", PillState::Paused, |h| {
            cue(h, 1, HudCueKind::Notice("You clicked.".into()))
        }),
        case("stopped", PillState::Terminated, nothing),
        case("muted", PillState::Listening, |h| {
            h.chrome.model.settings.muted = true;
            show(h, PillState::Listening);
        }),
        Case {
            after: vec![json!({ "cue": "unhappy" })],
            hold: 0.5,
            ..case("error", PillState::Paused, |h| {
                h.failed = true;
                show(h, PillState::Paused);
            })
        },
        case("menu-below", PillState::Listening, |h| {
            let o = orb(h);
            tap(h, o);
        }),
        Case {
            position: at(0.5, 1.),
            ..case("menu-above", PillState::Listening, |h| {
                let o = orb(h);
                tap(h, o);
            })
        },
        Case {
            position: at(1., 0.25),
            ..case("menu-right-edge", PillState::Listening, |h| {
                let o = orb(h);
                tap(h, o);
            })
        },
        Case {
            position: at(0., 0.),
            ..case("menu-top-left", PillState::Running, |h| {
                let o = orb(h);
                tap(h, o);
            })
        },
        Case {
            position: at(0.86, 0.6),
            ..case("caption-left", PillState::Listening, |h| {
                say(
                    h,
                    1,
                    "Claude find the invoice from March",
                    CaptionAddress::Addressed,
                )
            })
        },
        Case {
            position: at(0.08, 0.7),
            ..case("caption-right", PillState::Running, |h| {
                cue(h, 1, HudCueKind::Phase(HudPhase::Typing))
            })
        },
    ]
}

/// What one case shows, in global pixels.
struct Shot {
    bounds: Rect,
    pill: Pixmap,
    frame: CharacterFrame,
    panel: Option<(Pixmap, Rect, u32)>,
}

async fn run(c: &Case) -> Shot {
    let mut h = hud(true, c.position.clone());
    show(&mut h, c.state.clone());
    (c.setup)(&mut h);
    // Let words arrive, pills grow and fades end, a frame at a time.
    for _ in 0..90 {
        tokio::time::advance(Duration::from_millis(16)).await;
        h.poll().unwrap();
    }
    let layout = h.layout.clone().unwrap();
    assert!(layout.jupie.is_some(), "{}: Jupie shows", c.name);
    Shot {
        bounds: layout.bounds,
        pill: h.pill.clone().unwrap(),
        frame: h.windows.frames.last().cloned().unwrap(),
        panel: h.chrome.view.as_ref().filter(|_| h.chrome.open).map(|v| {
            (
                v.pixels.clone(),
                v.bounds,
                h.windows.panel_input.map_or(0, |s| s.radius_px),
            )
        }),
    }
}

/// The gallery backdrop over the whole display: a wallpaper gradient, a
/// light window on the right half and a menu bar.
fn backdrop(region: Rect) -> Pixmap {
    let mut p = Pixmap::new(region.width, region.height).unwrap();
    let (w, h) = (DOCK.width as f32, DOCK.height as f32);
    for y in 0..region.height {
        for x in 0..region.width {
            let (gx, gy) = (region.x + x as i32, region.y + y as i32);
            let (u, v) = (gx as f32 / w, gy as f32 / h);
            let mut c = [
                (60. + 150. * u + 20. * v) as u8,
                (90. + 60. * (1. - u) + 70. * v) as u8,
                (170. + 60. * (1. - v)) as u8,
            ];
            let window = gx > DOCK.width as i32 * 11 / 20 && gy > 260 && gy < 1500;
            if window {
                let line = (gy - 300) % 44 < 12 && gx < DOCK.width as i32 * 9 / 10 && gy > 300;
                c = if line { [40, 40, 46] } else { [246, 246, 248] };
            }
            if gy < WORK.y {
                c = c.map(|v| (v as f32 * 0.55 + 235. * 0.45) as u8);
            }
            let i = (y * region.width + x) as usize * 4;
            p.data_mut()[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    p
}

/// Three box passes approximate the glass's blur.
fn blur(p: &Pixmap, radius: usize) -> Pixmap {
    let (w, h) = (p.width() as usize, p.height() as usize);
    let mut buf: Vec<[f32; 3]> = p
        .pixels()
        .iter()
        .map(|c| [c.red() as f32, c.green() as f32, c.blue() as f32])
        .collect();
    let mut tmp = buf.clone();
    for _ in 0..3 {
        for (stride, len, lines, step) in [(1, w, h, w), (w, h, w, 1)] {
            for line in 0..lines {
                let base = line * step;
                // A running sum keeps a wide radius cheap.
                let mut sum = [0f32; 3];
                let window = |i: usize| (i.saturating_sub(radius), (i + radius).min(len - 1));
                let (lo, hi) = window(0);
                for j in lo..=hi {
                    let c = buf[base + j * stride];
                    (0..3).for_each(|k| sum[k] += c[k]);
                }
                for i in 0..len {
                    let (lo, hi) = window(i);
                    let n = (hi - lo + 1) as f32;
                    tmp[base + i * stride] = [sum[0] / n, sum[1] / n, sum[2] / n];
                    let (nlo, nhi) = window(i + 1);
                    if nhi > hi {
                        let c = buf[base + nhi * stride];
                        (0..3).for_each(|k| sum[k] += c[k]);
                    }
                    if nlo > lo {
                        let c = buf[base + lo * stride];
                        (0..3).for_each(|k| sum[k] -= c[k]);
                    }
                }
            }
            std::mem::swap(&mut buf, &mut tmp);
        }
    }
    let mut out = Pixmap::new(p.width(), p.height()).unwrap();
    for (dst, c) in out.data_mut().chunks_mut(4).zip(buf) {
        dst.copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, 255]);
    }
    out
}

/// The HUD glass under `shape` (global), at `opacity`.
fn glass(bg: &mut Pixmap, region: Rect, shape: Rect, radius: u32, opacity: f32) {
    let Some(mask) = crate::overlay::render::surface_mask(shape.width, shape.height, radius) else {
        return;
    };
    let mut tinted = blur(bg, 40);
    for px in tinted.data_mut().chunks_mut(4) {
        for c in &mut px[..3] {
            *c = (*c as f32 * 0.42 + 30. * 0.58) as u8;
        }
    }
    let mut full = Mask::new(bg.width(), bg.height()).unwrap();
    let (ox, oy) = (shape.x - region.x, shape.y - region.y);
    for y in 0..shape.height as i32 {
        for x in 0..shape.width as i32 {
            let (dx, dy) = (ox + x, oy + y);
            if dx < 0 || dy < 0 || dx >= bg.width() as i32 || dy >= bg.height() as i32 {
                continue;
            }
            let a = mask.data()[(y as usize * shape.width as usize + x as usize) * 4 + 3];
            full.data_mut()[dy as usize * bg.width() as usize + dx as usize] =
                (a as f32 * opacity).round() as u8;
        }
    }
    bg.draw_pixmap(
        0,
        0,
        tinted.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        Some(&full),
    );
}

fn load(path: &Path) -> Option<Pixmap> {
    let img = image::open(path).ok()?.to_rgba8();
    let mut p = Pixmap::new(img.width(), img.height())?;
    for (dst, src) in p.pixels_mut().iter_mut().zip(img.pixels()) {
        let [r, g, b, a] = src.0;
        *dst = tiny_skia::ColorU8::from_rgba(r, g, b, a).premultiply();
    }
    Some(p)
}

fn stand_in(size: u32) -> Pixmap {
    let mut p = Pixmap::new(size, size).unwrap();
    let path =
        tiny_skia::PathBuilder::from_circle(size as f32 / 2., size as f32 / 2., size as f32 / 5.2)
            .unwrap();
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(255, 214, 160, 255);
    p.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        Transform::identity(),
        None,
    );
    p
}

fn save(p: &Pixmap, path: &Path) {
    let mut img = RgbaImage::new(p.width(), p.height());
    for (pixel, c) in img.pixels_mut().zip(p.pixels()) {
        let c = c.demultiply();
        *pixel = Rgba([c.red(), c.green(), c.blue(), c.alpha()]);
    }
    img.save(path).unwrap();
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    let r = (a.x + a.width as i32).max(b.x + b.width as i32);
    let btm = (a.y + a.height as i32).max(b.y + b.height as i32);
    Rect {
        x,
        y,
        width: (r - x) as u32,
        height: (btm - y) as u32,
    }
}

fn compose(shot: &Shot, orb: &Pixmap) -> Pixmap {
    let mut area = shot.bounds;
    if let Some((_, b, _)) = &shot.panel {
        area = union(area, *b);
    }
    compose_in(shot, orb, area)
}

/// `shot` over the backdrop around `area`.
fn compose_in(shot: &Shot, orb: &Pixmap, area: Rect) -> Pixmap {
    let pad = 48;
    let x = (area.x - pad).max(DOCK.x);
    let y = (area.y - pad).max(DOCK.y);
    let region = Rect {
        x,
        y,
        width: ((area.x + area.width as i32 + pad).min(DOCK.width as i32) - x) as u32,
        height: ((area.y + area.height as i32 + pad).min(DOCK.height as i32) - y) as u32,
    };
    let mut bg = backdrop(region);
    let place = |r: Rect| (r.x - region.x, r.y - region.y);
    let local = |r: Rect| Rect {
        x: shot.bounds.x + r.x,
        y: shot.bounds.y + r.y,
        ..r
    };
    if let Some((r, opacity)) = shot.frame.capsule {
        let r = local(r);
        glass(&mut bg, region, r, r.height / 2, opacity);
    }
    let (px, py) = place(shot.bounds);
    bg.draw_pixmap(
        px,
        py,
        shot.pill.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    let (ox, oy) = place(local(shot.frame.orb));
    bg.draw_pixmap(
        ox,
        oy,
        orb.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    if let Some((pixels, b, radius)) = &shot.panel {
        glass(&mut bg, region, *b, *radius, 1.);
        let (x, y) = place(*b);
        bg.draw_pixmap(
            x,
            y,
            pixels.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
    }
    bg
}

/// Cases side by side on one sheet, scaled to half size.
fn sheet(tiles: &[Pixmap]) -> Pixmap {
    let half: Vec<Pixmap> = tiles
        .iter()
        .map(|t| {
            let mut p = Pixmap::new(t.width() / 2, t.height() / 2).unwrap();
            p.draw_pixmap(
                0,
                0,
                t.as_ref(),
                &PixmapPaint {
                    quality: tiny_skia::FilterQuality::Bicubic,
                    ..Default::default()
                },
                Transform::from_scale(0.5, 0.5),
                None,
            );
            p
        })
        .collect();
    let gap = 16;
    let cols = 2;
    let cell_w = half.iter().map(Pixmap::width).max().unwrap_or(1);
    let rows: Vec<&[Pixmap]> = half.chunks(cols).collect();
    let height: u32 = rows
        .iter()
        .map(|r| r.iter().map(Pixmap::height).max().unwrap_or(0) + gap)
        .sum::<u32>()
        + gap;
    let mut out = Pixmap::new(cols as u32 * (cell_w + gap) + gap, height).unwrap();
    out.fill(tiny_skia::Color::from_rgba8(30, 30, 34, 255));
    let mut y = gap as i32;
    for row in rows {
        for (i, t) in row.iter().enumerate() {
            let x = (gap + i as u32 * (cell_w + gap)) as i32;
            out.draw_pixmap(
                x,
                y,
                t.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
        y += (row.iter().map(Pixmap::height).max().unwrap_or(0) + gap) as i32;
    }
    out
}

#[tokio::test(start_paused = true)]
#[ignore = "writes PNG files for visual review"]
async fn render_jupie_gallery() {
    let dir = PathBuf::from(
        std::env::var("DESKDIVE_JUPIE_GALLERY").expect("DESKDIVE_JUPIE_GALLERY=<dir>"),
    );
    std::fs::create_dir_all(dir.join("orbs")).unwrap();
    let mut manifest = vec![];
    let mut tiles = vec![];
    for c in cases() {
        let shot = run(&c).await;
        let size = shot.frame.orb.width;
        let html = format!("orbs/{}.html", c.name);
        std::fs::write(
            dir.join(&html),
            page::html(&page::nonce(), &shot.frame.snapshot),
        )
        .unwrap();
        manifest.push(json!({
            "name": c.name, "html": html, "box": size / 2, "dpr": 2,
            "settle": 1.5, "after": c.after, "hold": c.hold,
        }));
        let orb = load(&dir.join(format!("orbs/{}.png", c.name)))
            .filter(|p| p.width() == size)
            .unwrap_or_else(|| stand_in(size));
        let tile = compose(&shot, &orb);
        save(&tile, &dir.join(format!("native-{}.png", c.name)));
        tiles.push(tile);
    }
    std::fs::write(
        dir.join("orbs.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    save(&sheet(&tiles), &dir.join("sheet-native.png"));
}

/// One frame of the clip: what the worker drew and told the page.
struct ClipFrame {
    shot: Shot,
    scripts: Vec<String>,
}

/// A command from start to finish at 30 frames a second: waiting, speech
/// heard, the wake word, work, a reply card, waiting again.
async fn command_clip() -> Vec<ClipFrame> {
    let mut h = hud(true, at(0.3, 0.12));
    show(&mut h, PillState::Listening);
    let mut frames = vec![];
    let mut seq = 0;
    let mut told = h.windows.frames.len();
    for i in 0..300 {
        let t = i as f32 / 30.;
        let mut say_at = |at: f32, text: &str, address| {
            if (t - at).abs() < 0.001 {
                seq += 1;
                say(&h, seq, text, address);
            }
        };
        say_at(1.0, "so what is", CaptionAddress::Unaddressed);
        say_at(1.4, "so what is the", CaptionAddress::Unaddressed);
        say_at(2.6, "Claude", CaptionAddress::Addressed);
        say_at(3.0, "Claude open my", CaptionAddress::Addressed);
        say_at(3.4, "Claude open my calendar", CaptionAddress::Addressed);
        if i == 135 {
            show(&mut h, PillState::Running);
        }
        if i == 150 {
            seq += 1;
            cue(&h, seq, HudCueKind::Phase(HudPhase::Clicking));
        }
        if i == 210 {
            show(&mut h, PillState::Listening);
            overlay(&h).card_told(90);
        }
        // The worker runs at its own pace in between.
        for _ in 0..2 {
            tokio::time::advance(Duration::from_micros(16_667)).await;
            h.poll().unwrap();
        }
        let scripts = h.windows.frames[told..]
            .iter()
            .flat_map(|f| f.scripts.iter().cloned())
            .collect();
        told = h.windows.frames.len();
        let layout = h.layout.clone().unwrap();
        frames.push(ClipFrame {
            shot: Shot {
                bounds: layout.bounds,
                pill: h.pill.clone().unwrap(),
                frame: h.windows.frames.last().cloned().unwrap(),
                panel: None,
            },
            scripts,
        });
    }
    frames
}

/// The clip of a whole command. Like the gallery, in three steps:
///
/// ```text
/// DESKDIVE_JUPIE_CLIP=<dir> cargo test --lib native::character::gallery::record -- --ignored
/// node assets/jupie/check/clip.mjs <dir>
/// DESKDIVE_JUPIE_CLIP=<dir> cargo test --lib native::character::gallery::record -- --ignored
/// ```
///
/// then `ffmpeg -framerate 30 -i <dir>/frames/%04d.png ...`.
#[tokio::test(start_paused = true)]
#[ignore = "writes PNG frames for a clip"]
async fn record_jupie_clip() {
    let dir =
        PathBuf::from(std::env::var("DESKDIVE_JUPIE_CLIP").expect("DESKDIVE_JUPIE_CLIP=<dir>"));
    std::fs::create_dir_all(dir.join("frames")).unwrap();
    std::fs::create_dir_all(dir.join("orbs")).unwrap();
    let frames = command_clip().await;
    let first = &frames[0].shot.frame;
    std::fs::write(
        dir.join("page.html"),
        page::html(&page::nonce(), &first.snapshot),
    )
    .unwrap();
    let timeline: Vec<Value> = frames.iter().map(|f| json!(f.scripts)).collect();
    std::fs::write(
        dir.join("timeline.json"),
        serde_json::to_string(&json!({
            "box": first.orb.width / 2, "dpr": 2, "html": "page.html", "frames": timeline,
        }))
        .unwrap(),
    )
    .unwrap();
    // One region for the whole clip: the surface's widest extent.
    let area = frames.iter().map(|f| f.shot.bounds).reduce(union).unwrap();
    for (i, f) in frames.iter().enumerate() {
        let size = f.shot.frame.orb.width;
        let orb = load(&dir.join(format!("orbs/{i:04}.png")))
            .filter(|p| p.width() == size)
            .unwrap_or_else(|| stand_in(size));
        let shot = Shot {
            bounds: f.shot.bounds,
            pill: f.shot.pill.clone(),
            frame: f.shot.frame.clone(),
            panel: None,
        };
        let full = compose_in(&shot, &orb, area);
        save(&full, &dir.join(format!("frames/{i:04}.png")));
    }
}
