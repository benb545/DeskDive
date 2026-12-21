//! Offline gallery of every pill state and the quick panel, written as PNG
//! files for visual review. Run with
//! `DESKDIVE_HUD_GALLERY=<dir> cargo test --lib overlay::gallery -- --ignored`.
use super::render::Renderer;
use super::*;
use crate::control::SessionState;
use image::{Rgba, RgbaImage};
use tiny_skia::{Pixmap, PixmapPaint, Transform};

const HOST: Rect = Rect {
    x: 0,
    y: 0,
    width: 1512,
    height: 982,
};

struct Case {
    name: &'static str,
    pill: PillState,
    text: &'static str,
    phase: Option<HudPhase>,
    muted: bool,
    expand: bool,
}

fn case(name: &'static str, pill: PillState) -> Case {
    Case {
        name,
        pill,
        text: "",
        phase: None,
        muted: false,
        expand: false,
    }
}

fn cases() -> Vec<Case> {
    let review = PillState::Reviewing(ReviewPrompt {
        review_id: 1,
        presentation_id: 2,
        details: ReviewDetails::from_summary("Send the draft to Dana"),
        deadline: Instant::now() + std::time::Duration::from_secs(29),
    });
    vec![
        case("ready", PillState::Ready),
        case("listening", PillState::Listening),
        Case {
            muted: true,
            ..case("listening-muted", PillState::Listening)
        },
        Case {
            text: "open Chrome and search for flights to",
            expand: true,
            ..case("heard-partial", PillState::Listening)
        },
        Case {
            text: "Claude, open the quarterly report in Google Sheets and copy the totals \
                   from the summary tab into a new email to the finance team",
            expand: true,
            ..case("heard-long", PillState::Listening)
        },
        case("running", PillState::Running),
        Case {
            phase: Some(HudPhase::Thinking),
            ..case("thinking", PillState::Running)
        },
        Case {
            phase: Some(HudPhase::Clicking),
            ..case("clicking", PillState::Running)
        },
        Case {
            phase: Some(HudPhase::Scrolling),
            ..case("scrolling", PillState::Running)
        },
        case("paused", PillState::Paused),
        case("stopped", PillState::Terminated),
        case("editing", PillState::Editing),
        Case {
            text: "summarize this page",
            ..case("editing-text", PillState::Editing)
        },
        case("review", review),
    ]
}

/// A desktop-like backdrop: a soft wallpaper gradient with a light window.
fn backdrop(width: u32, height: u32, scale: f32) -> Pixmap {
    let mut p = Pixmap::new(width, height).unwrap();
    for y in 0..height {
        for x in 0..width {
            let u = x as f32 / width as f32;
            let v = y as f32 / height as f32;
            let r = (60. + 150. * u + 20. * v) as u8;
            let g = (90. + 60. * (1. - u) + 70. * v) as u8;
            let b = (170. + 60. * (1. - v)) as u8;
            let i = (y * width + x) as usize * 4;
            p.data_mut()[i..i + 4].copy_from_slice(&[r, g, b, 255]);
        }
    }
    // A bright "window" behind half the HUD, to judge contrast on light content.
    let win = tiny_skia::Rect::from_xywh(
        width as f32 * 0.5,
        8. * scale,
        width as f32 * 0.5,
        height as f32,
    )
    .unwrap();
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(246, 246, 248, 255);
    p.fill_rect(win, &paint, Transform::identity(), None);
    paint.set_color_rgba8(40, 40, 46, 255);
    for row in 0..12 {
        let line = tiny_skia::Rect::from_xywh(
            width as f32 * 0.55,
            (20 + row * 14) as f32 * scale,
            width as f32 * 0.35 * if row % 3 == 2 { 0.6 } else { 1. },
            4. * scale,
        )
        .unwrap();
        p.fill_rect(line, &paint, Transform::identity(), None);
    }
    p
}

fn save(p: &Pixmap, path: &std::path::Path) {
    let mut img = RgbaImage::new(p.width(), p.height());
    for (pixel, c) in img.pixels_mut().zip(p.pixels()) {
        let c = c.demultiply();
        *pixel = Rgba([c.red(), c.green(), c.blue(), c.alpha()]);
    }
    img.save(path).unwrap();
}

fn composite(surface: &Pixmap, scale: f32) -> Pixmap {
    let pad = (24. * scale) as u32;
    let mut bg = backdrop(surface.width() + 2 * pad, surface.height() + 2 * pad, scale);
    bg.draw_pixmap(
        pad as i32,
        pad as i32,
        surface.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    bg
}

fn sheet(frames: &[Pixmap], scale: f32) -> Pixmap {
    let gap = (12. * scale) as u32;
    let width = frames.iter().map(Pixmap::width).max().unwrap_or(1);
    let height = frames.iter().map(|f| f.height() + gap).sum::<u32>() + gap;
    let mut out = Pixmap::new(width + 2 * gap, height).unwrap();
    out.fill(tiny_skia::Color::from_rgba8(30, 30, 34, 255));
    let mut y = gap as i32;
    for f in frames {
        out.draw_pixmap(
            gap as i32,
            y,
            f.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        y += (f.height() + gap) as i32;
    }
    out
}

#[test]
#[ignore = "writes PNG files for visual review"]
fn render_gallery() {
    let Some(dir) = std::env::var_os("DESKDIVE_HUD_GALLERY") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut renderer = Renderer::new();
    for scale in [1f32, 2.] {
        let tag = if scale == 1. { "1x" } else { "2x" };
        let host = Rect {
            width: (HOST.width as f32 * scale) as u32,
            height: (HOST.height as f32 * scale) as u32,
            ..HOST
        };
        let mut frames = Vec::new();
        for c in cases() {
            let scene = Scene {
                revision: 1,
                bounds: host,
                shapes: vec![],
                pill: c.pill.clone(),
            };
            let options = HudOptions {
                scale: Some(scale),
                ..Default::default()
            };
            let mut layout = PillLayout::live_with_fonts(
                &scene,
                host,
                options,
                &HudPresentation::None,
                &mut renderer.fonts,
            );
            layout.muted = c.muted;
            if c.expand {
                layout.speech_width(1.);
            }
            let pill = renderer.pill(&c.pill, &layout, c.text, c.phase).unwrap();
            let framed = composite(&pill, scale);
            save(&framed, &dir.join(format!("pill-{}@{tag}.png", c.name)));
            frames.push(framed);
        }
        save(&sheet(&frames, scale), &dir.join(format!("sheet-pill@{tag}.png")));
        let mut panels = Vec::new();
        for (name, state, muted) in [
            ("listening", SessionState::Listening, false),
            ("paused", SessionState::Paused, false),
            ("muted", SessionState::Ready, true),
            ("stopped", SessionState::Terminated, false),
        ] {
            let mut model = panel::QuickPanel {
                active_route: Some("claude-sonnet/claude-sonnet-5-5".into()),
                session_state: Some(state),
                ..Default::default()
            };
            model.settings.muted = muted;
            let anchor = Rect {
                x: host.x + (host.width / 2) as i32 - (120. * scale) as i32,
                y: host.y + (18. * scale) as i32,
                width: (240. * scale) as u32,
                height: (44. * scale) as u32,
            };
            let view = panel::render(
                &model,
                crate::i18n::Locale::En,
                anchor,
                host,
                scale,
                &mut renderer.fonts,
            )
            .unwrap();
            let framed = composite(&view.pixels, scale);
            save(&framed, &dir.join(format!("panel-{name}@{tag}.png")));
            panels.push(framed);
        }
        save(&sheet(&panels, scale), &dir.join(format!("sheet-panel@{tag}.png")));
    }
}
