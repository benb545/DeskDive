//! Offline gallery of every pill state and the quick panel, written as PNG
//! files for visual review. Run with
//! `DESKDIVE_HUD_GALLERY=<dir> cargo test --lib overlay::gallery -- --ignored`.
use super::layout::PillPart;
use super::render::{self, PillLook, Renderer, squircle};
use super::*;
use crate::control::SessionState;
use image::{Rgba, RgbaImage};
use tiny_skia::{Pixmap, PixmapPaint, Transform};

mod captions;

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
    notice: Option<&'static str>,
    locale: crate::i18n::Locale,
    muted: bool,
    expand: bool,
    recording: bool,
    look: PillLook,
}

fn case(name: &'static str, pill: PillState) -> Case {
    Case {
        name,
        pill,
        text: "",
        phase: None,
        notice: None,
        locale: crate::i18n::Locale::En,
        muted: false,
        expand: false,
        recording: false,
        look: PillLook::default(),
    }
}

fn hover(part: PillPart) -> PillLook {
    PillLook {
        hover: Some(part),
        ..Default::default()
    }
}

fn pressed(part: PillPart) -> PillLook {
    PillLook {
        hover: Some(part),
        pressed: Some(part),
        ..Default::default()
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
            phase: Some(HudPhase::Scrolling),
            ..case("scrolling", PillState::Running)
        },
        Case {
            phase: Some(HudPhase::Thinking),
            look: PillLook {
                disabled: true,
                ..Default::default()
            },
            ..case("disabled-phase", PillState::Running)
        },
        // A compaction shows as work and dims the Pill; Stop stays live.
        Case {
            phase: Some(HudPhase::Compacting),
            look: PillLook {
                disabled: true,
                ..Default::default()
            },
            ..case("compacting", PillState::Running)
        },
        Case {
            phase: Some(HudPhase::Compacting),
            locale: crate::i18n::Locale::Ru,
            look: PillLook {
                disabled: true,
                ..Default::default()
            },
            ..case("compacting-ru", PillState::Running)
        },
        // Then the start of the summary, after the state label.
        Case {
            notice: Some("Draw a circle on the screen."),
            ..case("notice", PillState::Ready)
        },
        Case {
            notice: Some(
                "Remember the code word PELICAN-42 and click the middle of the screen. The user \
                 asked which code word they gave; it was PELICAN-42…",
            ),
            ..case("notice-long", PillState::Ready)
        },
        Case {
            notice: Some("Opened the quarterly report and copied the totals into a new email."),
            ..case("notice-paused", PillState::Paused)
        },
        case("paused", PillState::Paused),
        Case {
            look: PillLook {
                error: true,
                ..Default::default()
            },
            ..case("error", PillState::Paused)
        },
        case("stopped", PillState::Terminated),
        case("editing", PillState::Editing),
        Case {
            text: "summarize this page",
            ..case("editing-text", PillState::Editing)
        },
        Case {
            look: hover(PillPart::Body),
            ..case("hover-body", PillState::Listening)
        },
        Case {
            look: PillLook {
                lifted: true,
                ..Default::default()
            },
            ..case("dragging", PillState::Listening)
        },
        Case {
            look: hover(PillPart::Edit),
            ..case("hover-edit", PillState::Listening)
        },
        Case {
            look: pressed(PillPart::Edit),
            ..case("pressed-edit", PillState::Listening)
        },
        Case {
            look: hover(PillPart::Stop),
            ..case("hover-stop", PillState::Running)
        },
        Case {
            look: pressed(PillPart::Stop),
            ..case("pressed-stop", PillState::Running)
        },
        Case {
            look: hover(PillPart::Resume),
            ..case("hover-resume", PillState::Paused)
        },
        Case {
            look: hover(PillPart::Resume),
            ..case("hover-start", PillState::Terminated)
        },
        Case {
            look: pressed(PillPart::Resume),
            ..case("pressed-start", PillState::Terminated)
        },
        Case {
            recording: true,
            ..case("recording", PillState::Listening)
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

/// Three box passes approximate a Gaussian blur on an opaque pixmap.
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
                for i in 0..len {
                    let lo = i.saturating_sub(radius);
                    let hi = (i + radius).min(len - 1);
                    let mut sum = [0f32; 3];
                    for j in lo..=hi {
                        let c = buf[base + j * stride];
                        sum[0] += c[0];
                        sum[1] += c[1];
                        sum[2] += c[2];
                    }
                    let n = (hi - lo + 1) as f32;
                    tmp[base + i * stride] = [sum[0] / n, sum[1] / n, sum[2] / n];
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

/// Approximate NSVisualEffectView's dark HUD material: blur the backdrop
/// under the surface shape and darken it, then draw the surface.
fn composite(surface: &Pixmap, radius_px: u32, scale: f32, material: bool) -> Pixmap {
    let pad = (24. * scale) as u32;
    let mut bg = backdrop(surface.width() + 2 * pad, surface.height() + 2 * pad, scale);
    let rect = Rect {
        x: pad as i32,
        y: pad as i32,
        width: surface.width(),
        height: surface.height(),
    };
    if material {
        let blurred = blur(&bg, (10. * scale) as usize);
        let mut mask = tiny_skia::Mask::new(bg.width(), bg.height()).unwrap();
        mask.fill_path(
            &squircle(rect, radius_px as f32).unwrap(),
            tiny_skia::FillRule::Winding,
            true,
            Transform::identity(),
        );
        let mut tinted = blurred;
        for px in tinted.data_mut().chunks_mut(4) {
            for c in &mut px[..3] {
                *c = (*c as f32 * 0.42 + 30. * 0.58) as u8;
            }
        }
        bg.draw_pixmap(
            0,
            0,
            tinted.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            Some(&mask),
        );
    }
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
        for material in [true, false] {
            let kind = if material { "" } else { "flat-" };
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
                    locale: c.locale,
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
                if let Some(notice) = c.notice {
                    // As the HUD widens for a notice: only as far as it needs.
                    let key = render::state_label(&c.pill, c.phase, c.look.error, c.muted);
                    let label = crate::i18n::I18nCatalog::new(c.locale).text(key);
                    let want = layout.notice_width(&mut renderer.fonts, label, notice);
                    layout.widen_to(want, 1.);
                } else if c.expand {
                    layout.speech_width(1.);
                }
                if c.recording {
                    layout.update_recording(&crate::recording::RecordingStatus {
                        state: crate::recording::RecordingState::Recording,
                        elapsed_secs: Some(779),
                        ..Default::default()
                    });
                    layout.reserve_recording(&c.pill);
                }
                let look = PillLook { material, ..c.look };
                let pill = renderer
                    .pill_with(&c.pill, &layout, c.text, c.phase, c.notice, look)
                    .unwrap();
                let framed = composite(&pill, layout.radius(), scale, material);
                if material {
                    save(&framed, &dir.join(format!("pill-{}@{tag}.png", c.name)));
                }
                frames.push(framed);
            }
            save(
                &sheet(&frames, scale),
                &dir.join(format!("sheet-{kind}pill@{tag}.png")),
            );
            let mut panels = Vec::new();
            for (name, state, muted, watching, compacting) in [
                ("listening", SessionState::Listening, false, false, false),
                ("paused", SessionState::Paused, false, false, false),
                ("muted", SessionState::Ready, true, false, false),
                ("stopped", SessionState::Terminated, false, false, false),
                ("running", SessionState::Running, false, true, false),
                // The HUD shows a requested compaction as Running.
                ("compacting", SessionState::Running, false, false, true),
            ] {
                let mut model = panel::QuickPanel {
                    active_route: Some("claude/claude-haiku-5-5".into()),
                    session_state: Some(state),
                    compacting,
                    ..Default::default()
                };
                model.settings.muted = muted;
                if watching {
                    model.watch.state = crate::daemon::WatchState::Watching;
                }
                let anchor = Rect {
                    x: host.x + (host.width / 2) as i32 - (120. * scale) as i32,
                    y: host.y + (18. * scale) as i32,
                    width: (240. * scale) as u32,
                    height: (44. * scale) as u32,
                };
                let mut popover = panel::Popover::default();
                popover.material = material;
                let view = popover
                    .render(
                        &model,
                        crate::config::HudStyle::Pill,
                        anchor,
                        host,
                        scale,
                        &mut renderer.fonts,
                    )
                    .unwrap();
                let framed = composite(&view.pixels, view.radius_px, scale, material);
                if material {
                    save(&framed, &dir.join(format!("panel-{name}@{tag}.png")));
                }
                panels.push(framed);
            }
            save(
                &sheet(&panels, scale),
                &dir.join(format!("sheet-{kind}panel@{tag}.png")),
            );
        }
    }
}

/// The reported session: asked to mark the Claude logo, Claude boxed it at
/// 4,104 60x50 in the 1568x1018 screenshot of a 2x 3600x2338 screen. Read
/// as desktop pixels, as it was drawn, the box covers the window buttons
/// (`before`). Read as fractions of that screenshot, the box tools.rs now
/// pins in a test, it frames the logo (`after`). Each PNG is the window's
/// top left corner at full resolution.
#[test]
#[ignore = "writes PNG files for visual review"]
fn render_drawing_on_a_retina_screen() {
    let Some(dir) = std::env::var_os("DESKDIVE_HUD_GALLERY") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let screen = Rect {
        x: 0,
        y: 0,
        width: 3600,
        height: 2338,
    };
    // A stand-in screenshot: a terminal window with its buttons and logo.
    let mut shot = backdrop(screen.width, screen.height, 2.);
    let mut paint = tiny_skia::Paint::default();
    let mut block = |x: f32, y: f32, w: f32, h: f32, rgb: [u8; 3]| {
        paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
        let r = tiny_skia::Rect::from_xywh(x, y, w, h).unwrap();
        shot.fill_rect(r, &paint, Transform::identity(), None);
    };
    block(0., 74., 1800., 1300., [30, 30, 34]);
    block(0., 74., 1800., 80., [52, 52, 58]);
    block(24., 252., 108., 88., [217, 119, 87]);
    for (x, rgb) in [
        (34., [255, 95, 87]),
        (74., [254, 188, 46]),
        (114., [40, 200, 64]),
    ] {
        let dot = tiny_skia::PathBuilder::from_circle(x, 129., 12.).unwrap();
        paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
        let fill = tiny_skia::FillRule::Winding;
        shot.fill_path(&dot, &paint, fill, Transform::identity(), None);
    }
    let mut renderer = Renderer::new();
    renderer.displays = vec![crate::desktop::MonitorInfo {
        id: "retina".into(),
        bounds: screen,
        scale_factor: 2.,
        primary: true,
        work_area: None,
    }];
    let before = Rect {
        x: 4,
        y: 104,
        width: 60,
        height: 50,
    };
    let after = Rect {
        x: 9,
        y: 239,
        width: 138,
        height: 115,
    };
    for (name, bounds) in [("before", before), ("after", after)] {
        let scene = Scene {
            revision: 1,
            bounds: screen,
            shapes: vec![OverlayShape::Box { bounds }],
            pill: PillState::Running,
        };
        let canvas = renderer
            .annotations(&scene, screen, &HudPresentation::None, 2.)
            .unwrap();
        let mut out = shot.clone();
        out.draw_pixmap(
            0,
            0,
            canvas.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        let corner = tiny_skia::IntRect::from_xywh(0, 0, 640, 440).unwrap();
        save(
            &out.clone_rect(corner).unwrap(),
            &dir.join(format!("draw-box-{name}@2x.png")),
        );
    }
}
