//! Offline renders of cards for visual review: every component at 1x and 2x
//! in English, Hebrew and mixed text; arrangements around the real Pill and
//! quick panel and around a stand-in for the Jupie orb; frame strips and
//! short films of the motion. The HUD material is approximated (blur and
//! darken what is behind), as in the HUD's own gallery. Run with
//! `DESKDIVE_CARDS_GALLERY=<dir> cargo test --lib overlay::cards::gallery -- --ignored`.
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use cosmic_text::{Align, Color, FontSystem, SwashCache, Weight};
use image::{Rgba, RgbaImage};
use tiny_skia::{FillRule, FilterQuality, Mask, Pixmap, PixmapPaint, Transform};

use super::{
    Anchor, Attach, CardKind, CardSpec, CloseReason, Content, Indicator, Placement,
    deck::CardFrame,
    layout::Bx,
    render::{Laid, Look},
    runtime::{CardInput, Msg},
    tests::{Rig, center, geometry, screen},
};
use crate::desktop::Rect;
use crate::overlay::render::{self as hud, PillLook, Renderer, squircle};

const W_PT: u32 = 1512;
const H_PT: u32 = 982;
const FFMPEG: &str = "/opt/homebrew/bin/ffmpeg";

fn out_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("DESKDIVE_CARDS_GALLERY")?);
    std::fs::create_dir_all(&dir).unwrap();
    Some(dir)
}

fn rect(x: f32, y: f32, w: f32, h: f32, s: f32) -> Rect {
    Rect {
        x: (x * s).round() as i32,
        y: (y * s).round() as i32,
        width: (w * s).round() as u32,
        height: (h * s).round() as u32,
    }
}

fn fill_round(p: &mut Pixmap, r: Rect, radius: f32, color: Color) {
    if let Some(path) = squircle(r, radius) {
        hud::fill(p, &path, color);
    }
}

/// A desktop to put cards on: wallpaper, a dark editor, a light document
/// window with a button, the menu bar and the Dock. `soft` is the same
/// desktop blurred and darkened like the HUD material.
struct Desk {
    scale: f32,
    sharp: Pixmap,
    soft: Pixmap,
}

impl Desk {
    fn new(scale: f32) -> Self {
        let s = scale;
        let (w, h) = ((W_PT as f32 * s) as u32, (H_PT as f32 * s) as u32);
        // Smooth wallpaper, computed small and scaled up.
        let (sw, sh) = (W_PT / 4, H_PT / 4);
        let mut small = Pixmap::new(sw, sh).unwrap();
        let blobs = [
            (0.16, 0.80, 0.34, [36., 178., 168.]),
            (0.86, 0.18, 0.30, [244., 140., 84.]),
            (0.52, 0.46, 0.38, [118., 82., 204.]),
        ];
        for (i, px) in small.data_mut().chunks_mut(4).enumerate() {
            let u = (i as u32 % sw) as f32 / sw as f32;
            let v = (i as u32 / sw) as f32 / sh as f32;
            let mut c = [28. + 40. * u, 36. + 34. * v, 92. + 64. * (1. - v)];
            for (bx, by, r, col) in blobs {
                let d2 = ((u - bx) * (u - bx) * 2.2 + (v - by) * (v - by)) / (r * r);
                let k = (-d2).exp() * 0.8;
                for j in 0..3 {
                    c[j] += (col[j] - c[j]) * k;
                }
            }
            px.copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, 255]);
        }
        let mut sharp = Pixmap::new(w, h).unwrap();
        sharp.draw_pixmap(
            0,
            0,
            small.as_ref(),
            &PixmapPaint {
                quality: FilterQuality::Bicubic,
                ..Default::default()
            },
            Transform::from_scale(w as f32 / sw as f32, h as f32 / sh as f32),
            None,
        );
        Self::windows(&mut sharp, s);
        let soft = material(&sharp, s);
        Self { scale, sharp, soft }
    }

    fn windows(p: &mut Pixmap, s: f32) {
        // A dark code editor, lower left.
        let (ex, ey, ew, eh) = (60., 430., 700., 470.);
        fill_round(p, rect(ex, ey, ew, eh, s), 10. * s, Color::rgb(30, 31, 36));
        fill_round(p, rect(ex, ey, ew, 28., s), 10. * s, Color::rgb(46, 47, 53));
        p.fill_rect(
            tiny_skia::Rect::from_xywh(ex * s, (ey + 18.) * s, ew * s, 10. * s).unwrap(),
            &paint(Color::rgb(46, 47, 53)),
            Transform::identity(),
            None,
        );
        lights(p, ex + 14., ey + 14., s);
        let palette = [
            Color::rgb(255, 122, 162),
            Color::rgb(120, 180, 255),
            Color::rgb(150, 220, 140),
            Color::rgb(150, 150, 160),
        ];
        for row in 0..24 {
            let y = ey + 44. + row as f32 * 17.;
            let indent = [0., 20., 40., 20., 40., 60.][row % 6];
            let mut x = ex + 50. + indent;
            for k in 0..3 {
                let len = 30. + ((row * 37 + k * 53) % 120) as f32;
                let r = rect(x, y, len, 6., s);
                fill_round(p, r, 3. * s, palette[(row + k) % 4]);
                x += len + 10.;
            }
        }
        // A light document window, right.
        let (lx, ly, lw, lh) = (790., 260., 680., 600.);
        fill_round(
            p,
            rect(lx, ly, lw, lh, s),
            10. * s,
            Color::rgb(250, 250, 251),
        );
        fill_round(
            p,
            rect(lx, ly, 170., lh, s),
            10. * s,
            Color::rgb(236, 236, 240),
        );
        p.fill_rect(
            tiny_skia::Rect::from_xywh((lx + 150.) * s, ly * s, 20. * s, lh * s).unwrap(),
            &paint(Color::rgb(236, 236, 240)),
            Transform::identity(),
            None,
        );
        lights(p, lx + 14., ly + 16., s);
        for row in 0..12 {
            let r = rect(lx + 18., ly + 52. + row as f32 * 26., 120., 8., s);
            fill_round(p, r, 4. * s, Color::rgb(150, 150, 158));
        }
        fill_round(
            p,
            rect(lx + 200., ly + 40., 300., 16., s),
            4. * s,
            Color::rgb(40, 40, 46),
        );
        for row in 0..14 {
            let len = [440., 420., 450., 300., 430., 380.][row % 6];
            let r = rect(lx + 200., ly + 80. + row as f32 * 22., len, 7., s);
            fill_round(p, r, 3.5 * s, Color::rgb(90, 90, 98));
        }
        // The button a card points at in the placed scene.
        fill_round(
            p,
            rect(1300., 800., 120., 32., s),
            8. * s,
            Color::rgb(10, 122, 255),
        );
        fill_round(
            p,
            rect(1330., 813., 60., 6., s),
            3. * s,
            Color::rgb(255, 255, 255),
        );
        // Menu bar.
        p.fill_rect(
            tiny_skia::Rect::from_xywh(0., 0., W_PT as f32 * s, 24. * s).unwrap(),
            &paint(Color::rgba(18, 18, 24, 110)),
            Transform::identity(),
            None,
        );
        let mut x = 16.;
        for len in [12., 46., 30., 30., 36., 40., 44.] {
            fill_round(
                p,
                rect(x, 8., len, 8., s),
                3. * s,
                Color::rgba(255, 255, 255, 210),
            );
            x += len + 18.;
        }
        let mut x = W_PT as f32 - 16.;
        for len in [70., 16., 16., 16., 22.] {
            x -= len;
            fill_round(
                p,
                rect(x, 8., len, 8., s),
                3. * s,
                Color::rgba(255, 255, 255, 210),
            );
            x -= 14.;
        }
        // Dock.
        let dock_w = 760.;
        let dx = (W_PT as f32 - dock_w) / 2.;
        let dy = H_PT as f32 - 70. + 3.;
        fill_round(
            p,
            rect(dx, dy, dock_w, 64., s),
            18. * s,
            Color::rgba(255, 255, 255, 64),
        );
        let icons = [
            (64, 140, 255),
            (52, 199, 89),
            (255, 149, 0),
            (255, 59, 48),
            (175, 82, 222),
            (90, 200, 250),
            (255, 204, 0),
            (142, 142, 147),
            (255, 45, 85),
            (48, 176, 199),
            (88, 86, 214),
            (162, 132, 94),
            (52, 120, 246),
        ];
        for (i, (r, g, b)) in icons.into_iter().enumerate() {
            let x = dx + 14. + i as f32 * 56.;
            fill_round(
                p,
                rect(x, dy + 8., 48., 48., s),
                11. * s,
                Color::rgb(r, g, b),
            );
        }
    }
}

fn lights(p: &mut Pixmap, x: f32, y: f32, s: f32) {
    for (i, c) in [(255, 95, 87), (254, 188, 46), (40, 200, 64)]
        .into_iter()
        .enumerate()
    {
        let r = rect(x + i as f32 * 20. - 6., y - 6., 12., 12., s);
        fill_round(p, r, 6. * s, Color::rgb(c.0, c.1, c.2));
    }
}

fn paint(color: Color) -> tiny_skia::Paint<'static> {
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(color.r(), color.g(), color.b(), color.a());
    paint
}

/// The dark HUD material, approximated: blur at half size, darken, scale up.
fn material(sharp: &Pixmap, s: f32) -> Pixmap {
    let (w, h) = (sharp.width() / 2, sharp.height() / 2);
    let mut half = Pixmap::new(w, h).unwrap();
    half.draw_pixmap(
        0,
        0,
        sharp.as_ref(),
        &PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..Default::default()
        },
        Transform::from_scale(0.5, 0.5),
        None,
    );
    let mut blurred = blur(&half, (10. * s / 2.).max(2.) as usize);
    for px in blurred.data_mut().chunks_mut(4) {
        for c in &mut px[..3] {
            *c = (*c as f32 * 0.42 + 30. * 0.58) as u8;
        }
    }
    let mut soft = Pixmap::new(sharp.width(), sharp.height()).unwrap();
    soft.draw_pixmap(
        0,
        0,
        blurred.as_ref(),
        &PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..Default::default()
        },
        Transform::from_scale(2., 2.),
        None,
    );
    soft
}

/// Three sliding box passes: a Gaussian-like blur at any radius in linear time.
fn blur(p: &Pixmap, radius: usize) -> Pixmap {
    let (w, h) = (p.width() as usize, p.height() as usize);
    let mut buf: Vec<[u32; 3]> = p
        .pixels()
        .iter()
        .map(|c| [c.red() as u32, c.green() as u32, c.blue() as u32])
        .collect();
    let mut tmp = buf.clone();
    let n = (2 * radius + 1) as u32;
    for _ in 0..3 {
        for (stride, len, lines, step) in [(1, w, h, w), (w, h, w, 1)] {
            for line in 0..lines {
                let base = line * step;
                let at = |i: isize| base + (i.clamp(0, len as isize - 1) as usize) * stride;
                let mut sum = [0u32; 3];
                for i in -(radius as isize)..=radius as isize {
                    let c = buf[at(i)];
                    for k in 0..3 {
                        sum[k] += c[k];
                    }
                }
                for i in 0..len as isize {
                    tmp[base + i as usize * stride] = [sum[0] / n, sum[1] / n, sum[2] / n];
                    let (add, sub) = (
                        buf[at(i + radius as isize + 1)],
                        buf[at(i - radius as isize)],
                    );
                    for k in 0..3 {
                        sum[k] = sum[k] + add[k] - sub[k];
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

/// One glass window: its material clipped to the surface (the material mask
/// keeps its corner radius while the window scales, as the native cap insets
/// do), the content scaled into the frame, a soft shadow, and the window's
/// opacity over all of it.
struct Glass<'a> {
    pixels: &'a Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    opacity: f32,
}

fn draw_glass(out: &mut Pixmap, desk: &Desk, crop: Bx, g: Glass) {
    if g.opacity <= 0.002 || g.w < 2. || g.h < 2. {
        return;
    }
    let s = desk.scale;
    let pad = (16. * s) as i32;
    let (lx, ly) = (g.x - crop.l as f32, g.y - crop.t as f32);
    let (ox, oy) = (lx.floor() as i32 - pad, ly.floor() as i32 - pad);
    let (dx, dy) = (lx - ox as f32, ly - oy as f32);
    let lw = (g.w + dx).ceil() as u32 + pad as u32;
    let lh = (g.h + dy).ceil() as u32 + pad as u32;
    let Some(mut layer) = Pixmap::new(lw, lh) else {
        return;
    };
    let body = Rect {
        x: dx.round() as i32,
        y: dy.round() as i32,
        width: g.w.round() as u32,
        height: g.h.round() as u32,
    };
    // Shadow: a few widening, faint copies of the surface, a little low.
    for i in (1..=7).rev() {
        let grow = i as f32 * 1.6 * s;
        let r = Rect {
            x: body.x - grow as i32,
            y: body.y - grow as i32 + (2. * s) as i32,
            width: body.width + 2 * grow as u32,
            height: body.height + 2 * grow as u32,
        };
        fill_round(&mut layer, r, g.radius + grow, Color::rgba(0, 0, 0, 9));
    }
    // Clear the shadow under the surface: the material is translucent.
    let mut cut = Mask::new(lw, lh).unwrap();
    if let Some(path) = squircle(body, g.radius) {
        cut.fill_path(&path, FillRule::Winding, true, Transform::identity());
    }
    let mut under = Pixmap::new(lw, lh).unwrap();
    under.draw_pixmap(
        -(crop.l + ox),
        -(crop.t + oy),
        desk.soft.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        Some(&cut),
    );
    let mut keep = Mask::from_pixmap(under.as_ref(), tiny_skia::MaskType::Alpha);
    keep.invert();
    layer.apply_mask(&keep);
    layer.draw_pixmap(
        0,
        0,
        under.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    let (pw, ph) = (g.pixels.width() as f32, g.pixels.height() as f32);
    layer.draw_pixmap(
        0,
        0,
        g.pixels.as_ref(),
        &PixmapPaint {
            quality: if (g.w - pw).abs() < 0.5 {
                FilterQuality::Nearest
            } else {
                FilterQuality::Bicubic
            },
            ..Default::default()
        },
        Transform::from_row(g.w / pw, 0., 0., g.h / ph, dx, dy),
        None,
    );
    out.draw_pixmap(
        ox,
        oy,
        layer.as_ref(),
        &PixmapPaint {
            opacity: g.opacity.clamp(0., 1.),
            ..Default::default()
        },
        Transform::identity(),
        None,
    );
}

/// Something of the HUD drawn under the cards.
enum Prop {
    Glass {
        pixels: Pixmap,
        at: Rect,
        radius: f32,
    },
    Orb(Rect),
    Ring(i32, i32),
}

fn orb_pixmap(size: u32) -> Pixmap {
    let mut p = Pixmap::new(size, size).unwrap();
    let r = size as f32 / 2.;
    let shader = tiny_skia::RadialGradient::new(
        tiny_skia::Point::from_xy(r * 0.7, r * 0.6),
        0.,
        tiny_skia::Point::from_xy(r, r),
        r,
        vec![
            tiny_skia::GradientStop::new(0., tiny_skia::Color::from_rgba8(196, 226, 255, 255)),
            tiny_skia::GradientStop::new(0.45, tiny_skia::Color::from_rgba8(110, 120, 255, 255)),
            tiny_skia::GradientStop::new(1., tiny_skia::Color::from_rgba8(70, 40, 160, 255)),
        ],
        tiny_skia::SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    let mut paint = tiny_skia::Paint {
        shader,
        anti_alias: true,
        ..Default::default()
    };
    let circle = tiny_skia::PathBuilder::from_circle(r, r, r - 1.).unwrap();
    p.fill_path(
        &circle,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    paint.set_color_rgba8(255, 255, 255, 70);
    let glint = tiny_skia::PathBuilder::from_circle(r * 0.72, r * 0.6, r * 0.22).unwrap();
    p.fill_path(
        &glint,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    p
}

fn draw_props(out: &mut Pixmap, desk: &Desk, crop: Bx, props: &[Prop]) {
    let s = desk.scale;
    for prop in props {
        match prop {
            Prop::Glass { pixels, at, radius } => draw_glass(
                out,
                desk,
                crop,
                Glass {
                    pixels,
                    x: at.x as f32,
                    y: at.y as f32,
                    w: at.width as f32,
                    h: at.height as f32,
                    radius: *radius,
                    opacity: 1.,
                },
            ),
            Prop::Orb(at) => {
                // A soft halo, then the orb.
                for i in (1..=5).rev() {
                    let grow = i as f32 * 2. * s;
                    let r = Rect {
                        x: at.x - crop.l - grow as i32,
                        y: at.y - crop.t - grow as i32 + (2. * s) as i32,
                        width: at.width + 2 * grow as u32,
                        height: at.height + 2 * grow as u32,
                    };
                    fill_round(out, r, r.width as f32 / 2., Color::rgba(0, 0, 0, 12));
                }
                out.draw_pixmap(
                    at.x - crop.l,
                    at.y - crop.t,
                    orb_pixmap(at.width).as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            Prop::Ring(x, y) => {
                let r = 7. * s;
                let path = tiny_skia::PathBuilder::from_circle(
                    (x - crop.l) as f32,
                    (y - crop.t) as f32,
                    r,
                )
                .unwrap();
                hud::stroke(out, &path, Color::rgb(255, 59, 48), 2.5 * s);
            }
        }
    }
}

/// The desktop under `crop`, then the HUD props, then the cards.
fn compose(desk: &Desk, crop: Bx, props: &[Prop], frames: &[CardFrame]) -> Pixmap {
    let mut out = Pixmap::new(crop.w(), crop.h()).unwrap();
    out.draw_pixmap(
        -crop.l,
        -crop.t,
        desk.sharp.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    draw_props(&mut out, desk, crop, props);
    for f in frames {
        draw_glass(
            &mut out,
            desk,
            crop,
            Glass {
                pixels: &f.pixels,
                x: f.x,
                y: f.y,
                w: f.w,
                h: f.h,
                radius: f.radius_px as f32,
                opacity: f.opacity,
            },
        );
    }
    out
}

fn save(p: &Pixmap, path: &Path) {
    let mut img = RgbaImage::new(p.width(), p.height());
    for (pixel, c) in img.pixels_mut().zip(p.pixels()) {
        let c = c.demultiply();
        *pixel = Rgba([c.red(), c.green(), c.blue(), c.alpha()]);
    }
    img.save(path).unwrap();
}

/// Images in rows of `cols`, on the gallery's dark ground.
fn grid(items: &[Pixmap], cols: usize, gap: u32) -> Pixmap {
    let rows: Vec<&[Pixmap]> = items.chunks(cols).collect();
    let col_w: Vec<u32> = (0..cols)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.get(c))
                .map(Pixmap::width)
                .max()
                .unwrap_or(0)
        })
        .collect();
    let row_h: Vec<u32> = rows
        .iter()
        .map(|r| r.iter().map(Pixmap::height).max().unwrap_or(0))
        .collect();
    let width = col_w.iter().sum::<u32>() + gap * (cols as u32 + 1);
    let height = row_h.iter().sum::<u32>() + gap * (rows.len() as u32 + 1);
    let mut out = Pixmap::new(width, height).unwrap();
    out.fill(tiny_skia::Color::from_rgba8(24, 24, 28, 255));
    let mut y = gap;
    for (r, row) in rows.iter().enumerate() {
        let mut x = gap;
        for (c, item) in row.iter().enumerate() {
            out.draw_pixmap(
                x as i32,
                y as i32,
                item.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            x += col_w[c] + gap;
        }
        y += row_h[r] + gap;
    }
    out
}

fn label(p: &mut Pixmap, fonts: &mut FontSystem, cache: &mut SwashCache, text: &str, s: f32) {
    let band = Rect {
        x: 0,
        y: 0,
        width: p.width(),
        height: (22. * s) as u32,
    };
    p.fill_rect(
        tiny_skia::Rect::from_xywh(0., 0., band.width as f32, band.height as f32).unwrap(),
        &paint(Color::rgba(0, 0, 0, 150)),
        Transform::identity(),
        None,
    );
    let inner = Rect {
        x: (8. * s) as i32,
        width: band.width - (16. * s) as u32,
        ..band
    };
    hud::draw_text(
        (fonts, cache),
        p,
        inner,
        text,
        Color::rgb(245, 245, 247),
        (12. * s, Weight::MEDIUM, Align::Left),
        false,
    );
}

fn half(p: &Pixmap) -> Pixmap {
    let mut out = Pixmap::new(p.width() / 2, p.height() / 2).unwrap();
    out.draw_pixmap(
        0,
        0,
        p.as_ref(),
        &PixmapPaint {
            quality: FilterQuality::Bicubic,
            ..Default::default()
        },
        Transform::from_scale(0.5, 0.5),
        None,
    );
    out
}

fn even(b: Bx) -> Bx {
    Bx {
        r: b.l + (b.w() as i32 & !1),
        b: b.t + (b.h() as i32 & !1),
        ..b
    }
}

// ---------------------------------------------------------------------------
// Components

fn message(body: &str, title: Option<&str>, kind: CardKind) -> Content {
    Content::Message {
        title: title.map(Into::into),
        body: body.into(),
        kind,
    }
}

fn prompt(question: &str, options: &[&str]) -> Content {
    Content::Prompt {
        question: question.into(),
        options: options.iter().map(|o| o.to_string()).collect(),
    }
}

fn components() -> Vec<(Content, Look)> {
    let rest = Look {
        material: true,
        ..Default::default()
    };
    let models = prompt(
        "Which model should I use for the refactor?",
        &["Opus 5.5", "Sonnet 5.5", "Haiku 5.5"],
    );
    vec![
        (
            message("Saved the report to Downloads.", None, CardKind::Info),
            rest,
        ),
        (
            message(
                "Sent the invoice to Dana and archived the thread.",
                Some("Done"),
                CardKind::Success,
            ),
            rest,
        ),
        (
            message(
                "Chrome wants camera access. I left it off.",
                Some("Needs you"),
                CardKind::Warning,
            ),
            rest,
        ),
        (models.clone(), rest),
        (
            models.clone(),
            Look {
                hover: Some(1),
                ..rest
            },
        ),
        (
            models.clone(),
            Look {
                hover: Some(1),
                pressed: Some(1),
                ..rest
            },
        ),
        (
            models,
            Look {
                selected: Some(1),
                ..rest
            },
        ),
        (
            message("שמרתי את הדוח בתיקיית ההורדות.", None, CardKind::Info),
            rest,
        ),
        (
            message(
                "שלחתי את החשבונית לדנה והעברתי את השרשור לארכיון.",
                Some("סיימתי"),
                CardKind::Success,
            ),
            rest,
        ),
        (
            prompt(
                "באיזה דפדפן לפתוח את הקישור?",
                &["כרום", "ספארי", "פיירפוקס"],
            ),
            rest,
        ),
        (
            message(
                "פתחתי את Google Sheets והעתקתי את הסיכום של Q3 לטיוטה חדשה.",
                None,
                CardKind::Info,
            ),
            rest,
        ),
        (
            prompt(
                "באיזה מודל להשתמש?",
                &["Opus 5.5", "Sonnet 5.5", "Haiku 5.5"],
            ),
            Look {
                selected: Some(0),
                ..rest
            },
        ),
        (
            message(
                "Booked a table at מסעדת הים for 8 pm, under your name.",
                Some("Reserved"),
                CardKind::Success,
            ),
            rest,
        ),
        (
            prompt(
                "Where should the slides go?",
                &[
                    "The shared Drive folder for the quarterly review",
                    "Desktop",
                    "Email them to the team",
                    "Keep them open in Keynote and do nothing else for now, I will decide later",
                ],
            ),
            rest,
        ),
        (
            // A detailed answer the user asked for: a wider reading card.
            message(
                "The backup runs every night at 2:00 and copies only the files \
                 that changed since the last run to the external disk named \
                 Archive. It keeps one copy per day for a week, then one per \
                 week for three months, so older versions thin out instead of \
                 filling the disk.\nIf the disk is not connected at 2:00, the \
                 backup waits and starts within ten minutes of plugging it in. \
                 Nothing is deleted from your Mac.",
                Some("A title that is also far too long to fit on one line of the card"),
                CardKind::Info,
            ),
            rest,
        ),
        (
            message(
                "הגיבוי רץ כל לילה בשתיים ומעתיק לדיסק החיצוני רק קבצים שהשתנו \
                 מאז הפעם הקודמת. הוא שומר עותק לכל יום במשך שבוע, ואחר כך עותק \
                 לכל שבוע במשך שלושה חודשים, כך שגרסאות ישנות מתמעטות ולא ממלאות \
                 את הדיסק. אם הדיסק לא מחובר בשתיים, הגיבוי מחכה ומתחיל תוך עשר \
                 דקות מהחיבור. שום דבר לא נמחק מהמחשב שלך.",
                None,
                CardKind::Info,
            ),
            rest,
        ),
    ]
}

fn render_components(dir: &Path, fonts: &mut FontSystem, cache: &mut SwashCache) {
    for scale in [1f32, 2.] {
        let desk = Desk::new(scale);
        let s = scale;
        let spots = [(80., 60.), (900., 330.), (120., 470.), (1060., 120.)];
        let mut cells = Vec::new();
        for (i, (content, look)) in components().iter().enumerate() {
            let mut laid = Laid::new(content, fonts, scale);
            let view = laid.paint(fonts, cache, *look);
            let pad = (20. * s) as i32;
            let (sx, sy) = spots[i % spots.len()];
            let crop = even(Bx::new(
                (sx * s) as i32,
                (sy * s) as i32,
                view.pixels.width() + 2 * pad as u32,
                view.pixels.height() + 2 * pad as u32,
            ));
            let mut cell = Pixmap::new(crop.w(), crop.h()).unwrap();
            cell.draw_pixmap(
                -crop.l,
                -crop.t,
                desk.sharp.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            draw_glass(
                &mut cell,
                &desk,
                crop,
                Glass {
                    pixels: &view.pixels,
                    x: (crop.l + pad) as f32,
                    y: (crop.t + pad) as f32,
                    w: view.pixels.width() as f32,
                    h: view.pixels.height() as f32,
                    radius: laid.radius as f32,
                    opacity: 1.,
                },
            );
            cells.push(cell);
        }
        let tag = if scale == 1. { "1x" } else { "2x" };
        save(
            &grid(&cells, 3, (16. * s) as u32),
            &dir.join(format!("components@{tag}.png")),
        );
    }
}

// ---------------------------------------------------------------------------
// Arrangements

struct Hud {
    props: Vec<Prop>,
    indicator: Option<Indicator>,
}

fn pill_hud(scale: f32, panel: bool) -> Hud {
    use crate::overlay::{HudOptions, HudPhase, HudPresentation, PillLayout, PillState, Scene};
    let host = Rect {
        x: 0,
        y: 0,
        width: (W_PT as f32 * scale) as u32,
        height: (H_PT as f32 * scale) as u32,
    };
    let mut renderer = Renderer::new();
    let state = PillState::Running;
    let scene = Scene {
        revision: 1,
        bounds: host,
        shapes: vec![],
        pill: state.clone(),
    };
    let options = HudOptions {
        scale: Some(scale),
        ..Default::default()
    };
    let layout = PillLayout::live_with_fonts(
        &scene,
        host,
        options,
        &HudPresentation::None,
        &mut renderer.fonts,
    );
    let look = PillLook {
        material: true,
        ..Default::default()
    };
    let pill = renderer
        .pill_with(&state, &layout, "", Some(HudPhase::Thinking), None, look)
        .unwrap();
    let mut props = vec![Prop::Glass {
        pixels: pill,
        at: layout.bounds,
        radius: layout.radius() as f32,
    }];
    let mut occupied = Vec::new();
    if panel {
        let model = crate::overlay::panel::QuickPanel {
            active_route: Some("claude/claude-opus-5-5".into()),
            session_state: Some(crate::control::SessionState::Running),
            ..Default::default()
        };
        let mut popover = crate::overlay::panel::Popover::default();
        popover.material = true;
        let view = popover
            .render(
                &model,
                crate::config::HudStyle::Pill,
                layout.bounds,
                host,
                scale,
                &mut renderer.fonts,
            )
            .unwrap();
        occupied.push(view.bounds);
        props.push(Prop::Glass {
            at: view.bounds,
            radius: view.radius_px as f32,
            pixels: view.pixels,
        });
    }
    Hud {
        props,
        indicator: Some(Indicator {
            body: layout.bounds,
            occupied,
            attach: Attach::Below,
        }),
    }
}

/// The Jupie stand-in: an orb, maybe a caption pill to its left, maybe an
/// open panel above or below it.
fn orb_hud(
    scale: f32,
    fonts: &mut FontSystem,
    cache: &mut SwashCache,
    at: (f32, f32),
    caption: Option<&str>,
    panel: Option<bool>,
) -> Hud {
    let s = scale;
    let size = 60.;
    let body = rect(at.0, at.1, size, size, s);
    let mut props = Vec::new();
    let mut occupied = Vec::new();
    if let Some(text) = caption {
        let (w, h) = (250., 34.);
        let r = rect(at.0 - w + size / 2., at.1 + (size - h) / 2., w, h, s);
        let mut pixels = Pixmap::new(r.width, r.height).unwrap();
        let radius = r.height / 2;
        hud::surface(&mut pixels, radius, true);
        let inner = Rect {
            x: (14. * s) as i32,
            y: 0,
            width: r.width - ((size / 2. + 26.) * s) as u32,
            height: r.height,
        };
        hud::draw_text(
            (fonts, cache),
            &mut pixels,
            inner,
            text,
            Color::rgb(245, 245, 247),
            (14. * s, Weight::NORMAL, Align::Left),
            false,
        );
        occupied.push(r);
        props.push(Prop::Glass {
            pixels,
            at: r,
            radius: radius as f32,
        });
    }
    if let Some(below) = panel {
        let (w, h) = (300., 260.);
        let x = (at.0 + size / 2. - w / 2.).min(W_PT as f32 - 12. - w);
        let y = if below {
            at.1 + size + 8.
        } else {
            at.1 - 8. - h
        };
        let r = rect(x, y, w, h, s);
        let mut pixels = Pixmap::new(r.width, r.height).unwrap();
        let radius = (18. * s) as u32;
        hud::surface(&mut pixels, radius, true);
        for row in 0..6 {
            let line = rect(
                18.,
                22. + row as f32 * 38.,
                [180., 120., 210., 150., 190., 100.][row],
                9.,
                s,
            );
            fill_round(&mut pixels, line, 4.5 * s, Color::rgba(235, 235, 245, 150));
        }
        occupied.push(r);
        props.push(Prop::Glass {
            pixels,
            at: r,
            radius: radius as f32,
        });
    }
    props.push(Prop::Orb(body));
    Hud {
        props,
        indicator: Some(Indicator {
            body,
            occupied,
            attach: Attach::Below,
        }),
    }
}

fn settle(scale: f32, hud: &Hud, specs: Vec<CardSpec>) -> Rig {
    let mut rig = Rig::glass(geometry(screen(W_PT, H_PT, scale), hud.indicator.clone()));
    for spec in specs {
        rig.show(spec);
    }
    let end = rig.now + 2000;
    rig.run_to(end);
    rig
}

/// The region around everything drawn, plus a margin, kept on screen.
fn around(frames: &[CardFrame], hud: &Hud, s: f32, margin_pt: f32) -> Bx {
    let mut boxes: Vec<Bx> = frames
        .iter()
        .map(|f| Bx::new(f.x as i32, f.y as i32, f.w as u32, f.h as u32))
        .collect();
    if let Some(i) = &hud.indicator {
        boxes.push(Bx::from_rect(i.body));
        boxes.extend(i.occupied.iter().copied().map(Bx::from_rect));
    }
    let m = (margin_pt * s) as i32;
    let screen = Bx::new(0, 0, (W_PT as f32 * s) as u32, (H_PT as f32 * s) as u32);
    let l = boxes.iter().map(|b| b.l).min().unwrap_or(0) - m;
    let t = boxes.iter().map(|b| b.t).min().unwrap_or(0) - m;
    let r = boxes.iter().map(|b| b.r).max().unwrap_or(0) + m;
    let b = boxes.iter().map(|b| b.b).max().unwrap_or(0) + m;
    even(Bx {
        l: l.max(screen.l),
        t: t.max(screen.t),
        r: r.min(screen.r),
        b: b.min(screen.b),
    })
}

fn invoices() -> Vec<CardSpec> {
    vec![
        CardSpec::message("Found three invoices from March.").kind(CardKind::Info),
        CardSpec::prompt(
            "Which one should I send?",
            [
                "INV-0312, Acme, $1,200",
                "INV-0318, Globex, $860",
                "INV-0321, Initech, $2,450",
            ],
        ),
    ]
}

fn train_he() -> Vec<CardSpec> {
    vec![
        CardSpec::message("הזמנתי את הרכבת של 9:40 לחיפה.")
            .title("הוזמן")
            .kind(CardKind::Success),
        CardSpec::message("הכרטיס נשלח ל-Gmail שלך."),
        CardSpec::prompt(
            "להוסיף ליומן?",
            ["כן, ליומן העבודה", "כן, ליומן האישי", "לא"],
        ),
    ]
}

fn render_arrangements(dir: &Path, fonts: &mut FontSystem, cache: &mut SwashCache) {
    for scale in [1f32, 2.] {
        let tag = if scale == 1. { "1x" } else { "2x" };
        let s = scale;
        let desk = Desk::new(scale);
        let scenes: Vec<(&str, Hud, Vec<CardSpec>)> = vec![
            (
                "stack-pill-panel",
                pill_hud(scale, true),
                vec![
                    CardSpec::message("Sent the invoice to Dana.").kind(CardKind::Success),
                    CardSpec::message("Two more drafts are waiting in Mail."),
                    CardSpec::prompt(
                        "Archive the thread too?",
                        ["Yes, archive it", "No, keep it"],
                    ),
                ],
            ),
            (
                "stack-orb-top-right",
                orb_hud(
                    scale,
                    fonts,
                    cache,
                    (W_PT as f32 - 12. - 60. - 10., 24. + 10.),
                    Some("Looking for the invoice"),
                    None,
                ),
                invoices(),
            ),
            (
                "stack-orb-bottom-up",
                orb_hud(
                    scale,
                    fonts,
                    cache,
                    (W_PT as f32 - 12. - 60. - 60., H_PT as f32 - 70. - 12. - 60.),
                    None,
                    None,
                ),
                train_he(),
            ),
            (
                "stack-orb-panel-above",
                orb_hud(
                    scale,
                    fonts,
                    cache,
                    (380., H_PT as f32 - 70. - 12. - 60.),
                    None,
                    Some(false),
                ),
                vec![
                    CardSpec::message("Muted until the call ends."),
                    CardSpec::message("Your 3 pm moved to 3:30.").kind(CardKind::Warning),
                ],
            ),
            (
                "stack-orb-panel-below",
                orb_hud(scale, fonts, cache, (180., 24. + 10.), None, Some(true)),
                vec![
                    CardSpec::message("Copied 14 rows into the sheet."),
                    CardSpec::prompt(
                        "Sort them by date?",
                        ["Newest first", "Oldest first", "Leave as is"],
                    ),
                ],
            ),
        ];
        for (name, hud, specs) in scenes {
            let rig = settle(scale, &hud, specs);
            let frames = rig.last();
            let crop = around(&frames, &hud, s, 40.);
            save(
                &compose(&desk, crop, &hud.props, &frames),
                &dir.join(format!("{name}@{tag}.png")),
            );
        }
        // Everything at once on the whole screen: the stack under the Pill,
        // named spots, and a card beside a point it must not cover.
        let hud = pill_hud(scale, false);
        let target = ((1360. * s) as i32, (816. * s) as i32);
        let placed = settle(
            scale,
            &hud,
            vec![
                CardSpec::message("Filling in the form."),
                CardSpec::message("Recording the screen.")
                    .kind(CardKind::Warning)
                    .at(Placement::Anchor(Anchor::TopRight)),
                CardSpec::message("Three downloads finished.")
                    .kind(CardKind::Success)
                    .at(Placement::Anchor(Anchor::BottomLeft)),
                CardSpec::message("Click Submit when you have checked the total.").at(
                    Placement::Near {
                        x: target.0,
                        y: target.1,
                    },
                ),
                CardSpec::prompt(
                    "Use the saved card?",
                    ["Visa ending 4242", "Add a new card"],
                )
                .at(Placement::Anchor(Anchor::Center)),
            ],
        );
        let frames = placed.last();
        let mut props = hud.props;
        props.push(Prop::Ring(target.0, target.1));
        let full = Bx::new(0, 0, (W_PT as f32 * s) as u32, (H_PT as f32 * s) as u32);
        save(
            &compose(&desk, full, &props, &frames),
            &dir.join(format!("placed@{tag}.png")),
        );
    }
}

// ---------------------------------------------------------------------------
// Motion

/// A recorded animation: every 16 ms tick's frames.
struct Film {
    ticks: Vec<(u64, Vec<CardFrame>)>,
}

impl Film {
    fn new() -> Self {
        Self { ticks: Vec::new() }
    }

    fn roll(&mut self, rig: &mut Rig, until: u64) {
        while rig.now < until {
            let next = rig.now + 16;
            rig.run_to(next);
            self.ticks.push((rig.now, rig.last()));
        }
    }

    fn mark(&mut self, rig: &Rig) {
        self.ticks.push((rig.now, rig.last()));
    }

    fn crop(&self, hud: &Hud, s: f32) -> Bx {
        let all: Vec<CardFrame> = self
            .ticks
            .iter()
            .flat_map(|(_, f)| f.iter().filter(|f| f.opacity > 0.01).cloned())
            .collect();
        around(&all, hud, s, 28.)
    }

    /// Encode at the tick rate and write a strip of the given moments.
    fn write(
        &self,
        dir: &Path,
        name: &str,
        desk: &Desk,
        hud: &Hud,
        strip: &[(u64, &str)],
        (fonts, cache): (&mut FontSystem, &mut SwashCache),
    ) {
        let s = desk.scale;
        let crop = self.crop(hud, s);
        let t0 = self.ticks.first().map_or(0, |t| t.0);
        // Hold the first and last frames a moment.
        let hold = 15;
        let mut order: Vec<usize> = std::iter::repeat_n(0, hold).collect();
        order.extend(0..self.ticks.len());
        order.extend(std::iter::repeat_n(self.ticks.len() - 1, hold * 2));
        if std::path::Path::new(FFMPEG).exists() {
            let out = dir.join(format!("{name}.mp4"));
            let mut child = Command::new(FFMPEG)
                .args([
                    "-y",
                    "-loglevel",
                    "error",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgba",
                    "-s",
                ])
                .arg(format!("{}x{}", crop.w(), crop.h()))
                .args([
                    "-framerate",
                    "125/2",
                    "-i",
                    "-",
                    "-c:v",
                    "libx264",
                    "-pix_fmt",
                    "yuv420p",
                    "-crf",
                    "16",
                    "-movflags",
                    "+faststart",
                ])
                .arg(&out)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let mut last: Option<(usize, Pixmap)> = None;
            for i in order {
                if last.as_ref().is_none_or(|(j, _)| *j != i) {
                    last = Some((i, compose(desk, crop, &hud.props, &self.ticks[i].1)));
                }
                stdin.write_all(last.as_ref().unwrap().1.data()).unwrap();
            }
            drop(stdin);
            assert!(child.wait().unwrap().success(), "ffmpeg failed for {name}");
        }
        let mut shots = Vec::new();
        for &(at, text) in strip {
            let i = self
                .ticks
                .iter()
                .position(|(t, _)| *t >= t0 + at)
                .unwrap_or(self.ticks.len() - 1);
            let mut shot = compose(desk, crop, &hud.props, &self.ticks[i].1);
            if s > 1. {
                shot = half(&shot);
            }
            let caption = format!("{} ms  {text}", self.ticks[i].0 - t0);
            label(&mut shot, fonts, cache, caption.trim(), 1.);
            shots.push(shot);
        }
        let cols = if crop.w() > crop.h() { 2 } else { 4 };
        save(
            &grid(&shots, cols, 10),
            &dir.join(format!("strip-{name}.png")),
        );
    }
}

fn top_right_orb(scale: f32, fonts: &mut FontSystem, cache: &mut SwashCache) -> Hud {
    orb_hud(
        scale,
        fonts,
        cache,
        (W_PT as f32 - 12. - 60. - 10., 24. + 10.),
        None,
        None,
    )
}

fn render_motion(dir: &Path, fonts: &mut FontSystem, cache: &mut SwashCache) {
    let scale = 2.;
    let desk = Desk::new(scale);
    let hud = top_right_orb(scale, fonts, cache);
    let fresh = || Rig::glass(geometry(screen(W_PT, H_PT, scale), hud.indicator.clone()));

    // Pop-in: three cards arrive a beat apart under the orb.
    let mut rig = fresh();
    let mut film = Film::new();
    film.mark(&rig);
    film.roll(&mut rig, 160);
    rig.show(CardSpec::message("Opening Mail."));
    film.roll(&mut rig, 460);
    rig.show(CardSpec::message("Found the thread from Dana.").kind(CardKind::Success));
    film.roll(&mut rig, 760);
    rig.show(CardSpec::prompt("Reply now?", ["Yes", "Later"]));
    film.roll(&mut rig, 1500);
    film.write(
        dir,
        "anim-pop-in",
        &desk,
        &hud,
        &[
            (160, "first"),
            (192, ""),
            (224, ""),
            (272, ""),
            (336, ""),
            (460, "second"),
            (560, ""),
            (760, "prompt"),
            (840, ""),
            (1500, "settled"),
        ],
        (fonts, cache),
    );

    // Reflow: a card placed beside a point lands between two stacked cards;
    // the lower cards make room on one shared curve, then it pops in.
    let mut rig = fresh();
    rig.show(CardSpec::message("Downloading the slides."));
    rig.show(CardSpec::message("Converting them to PDF."));
    rig.show(CardSpec::message("Then I will attach them to the email."));
    rig.run_to(1200);
    let first = rig.last()[0].clone();
    let point = (
        (first.x - 14. * scale) as i32,
        (first.y + first.h + 30. * scale) as i32,
    );
    let mut film = Film::new();
    film.mark(&rig);
    film.roll(&mut rig, 1360);
    rig.show(
        CardSpec::message("The second file needs a password.")
            .kind(CardKind::Warning)
            .at(Placement::Near {
                x: point.0,
                y: point.1,
            }),
    );
    film.roll(&mut rig, 2600);
    let mut hud_point = Hud {
        props: top_right_orb(scale, fonts, cache).props,
        indicator: hud.indicator.clone(),
    };
    hud_point.props.push(Prop::Ring(point.0, point.1));
    film.write(
        dir,
        "anim-reflow",
        &desk,
        &hud_point,
        &[
            (0, "before"),
            (160, "added"),
            (200, ""),
            (260, ""),
            (330, ""),
            (420, ""),
            (560, ""),
            (1400, "settled"),
        ],
        (fonts, cache),
    );

    // Clear: the next command fades every card, newest first.
    let mut rig = fresh();
    rig.show(CardSpec::message("Saved the draft."));
    rig.show(CardSpec::message("Attached the PDF."));
    rig.show(CardSpec::message("Dana is copied.").kind(CardKind::Success));
    rig.show(CardSpec::prompt(
        "Send it now?",
        ["Send", "Schedule for 9 am", "Not yet"],
    ));
    rig.run_to(1200);
    let mut film = Film::new();
    film.mark(&rig);
    film.roll(&mut rig, 1300);
    rig.send(Msg::Clear(CloseReason::CommandStarted));
    film.roll(&mut rig, 1800);
    film.write(
        dir,
        "anim-clear",
        &desk,
        &hud,
        &[
            (0, "before"),
            (100, "command"),
            (148, ""),
            (196, ""),
            (244, ""),
            (292, ""),
            (340, ""),
            (500, "gone"),
        ],
        (fonts, cache),
    );

    // Select: hover, press and release B; it holds, then the card leaves and
    // the card under it closes up.
    let mut rig = fresh();
    rig.show(
        CardSpec::prompt(
            "Which model should I use?",
            ["Opus 5.5", "Sonnet 5.5", "Haiku 5.5"],
        )
        .id("model"),
    );
    rig.show(CardSpec::message("Your last run used Opus 5.5."));
    rig.run_to(1200);
    let rows = rig.option_rows("model");
    let b = center(rows[1]);
    let mut film = Film::new();
    film.mark(&rig);
    film.roll(&mut rig, 1300);
    rig.pointer(Some(b));
    film.roll(&mut rig, 1520);
    rig.send(Msg::Input(CardInput::Press(b.0, b.1)));
    film.roll(&mut rig, 1640);
    rig.send(Msg::Input(CardInput::Release(b.0, b.1)));
    rig.pointer(Some((b.0, b.1 + (400. * scale) as i32)));
    film.roll(&mut rig, 3000);
    film.write(
        dir,
        "anim-select",
        &desk,
        &hud,
        &[
            (0, "armed"),
            (200, "hover B"),
            (420, "pressed"),
            (560, "chosen"),
            (1000, "held"),
            (1240, "leaving"),
            (1360, ""),
            (1800, "closed up"),
        ],
        (fonts, cache),
    );
}

#[test]
#[ignore = "writes PNG and MP4 files for visual review"]
fn render_cards_gallery() {
    let Some(dir) = out_dir() else {
        return;
    };
    let mut fonts = hud::font_system();
    let mut cache = SwashCache::new();
    let only = std::env::var("DESKDIVE_CARDS_ONLY").unwrap_or_default();
    if only.is_empty() || only.contains("components") {
        render_components(&dir, &mut fonts, &mut cache);
    }
    if only.is_empty() || only.contains("arrangements") {
        render_arrangements(&dir, &mut fonts, &mut cache);
    }
    if only.is_empty() || only.contains("motion") {
        render_motion(&dir, &mut fonts, &mut cache);
    }
}
