//! Painting the caption pill: the tint, rim and text over the native glass.
//!
//! The pill is the Pill's material (the host puts the system glass behind
//! it), the prototype's shape and rim, and the Pill's own label and caption
//! rendering. Its text is anchored at the end of the text area like the
//! prototype's `justify-content: flex-end` and clipped where the area ends.

use super::Content;
use super::geometry::Capsule;
use crate::desktop::Rect;
use crate::i18n::I18nCatalog;
use crate::overlay::caption::CaptionFrame;
use crate::overlay::layout::PillLayout;
use crate::overlay::render::{
    self, LABEL_PT, NOTICE_GAP, Renderer, SYSTEM_GREEN, TEXT, TEXT_2, draw_text, fill,
    material_tint, squircle, stroke,
};
use cosmic_text::{Align, Color, SwashCache, Weight};
use tiny_skia::{BlendMode, FillRule, Mask, Paint, Pixmap, PixmapPaint, Transform};

/// The prototype's shadow, `0 8px 26px rgba(0,0,0,.32)`, as layered rims.
const SHADOW_OFFSET: f32 = 8.;
const SHADOW_BLUR: f32 = 26.;
const SHADOW_ALPHA: f32 = 0.32;
/// The rim, `1px solid rgba(255,255,255,.1)`; lit green once addressed.
const RIM_ALPHA: f32 = 0.1;
const RIM_LIT_ALPHA: f32 = 0.55;
/// The text fades into the area's start this far when it overflows (`.over`).
const OVER_FADE: f32 = 40.;

/// Glyph rasters kept between frames.
#[derive(Default)]
pub struct Painter {
    cache: Option<SwashCache>,
}

fn with_alpha(c: Color, a: f32) -> Color {
    Color::rgba(
        c.r(),
        c.g(),
        c.b(),
        (c.a() as f32 * a.clamp(0., 1.)).round() as u8,
    )
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0., 1.);
    let c = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::rgba(
        c(a.r(), b.r()),
        c(a.g(), b.g()),
        c(a.b(), b.b()),
        c(a.a(), b.a()),
    )
}

/// The text widths of a content, in pixels: what the text area grows to.
pub(in crate::overlay) fn width(
    renderer: &mut Renderer,
    content: &Content,
    caption: Option<&CaptionFrame>,
    catalog: &I18nCatalog,
    scale: f32,
) -> u32 {
    let fonts = &mut renderer.fonts;
    let label =
        |fonts: &mut _, key| render::label_width(fonts, catalog.text(key), scale, Weight::SEMIBOLD);
    let gap = (NOTICE_GAP * scale).round() as u32;
    match content {
        Content::None => 0,
        Content::Label(key, notice) => {
            let w = label(fonts, *key);
            match notice {
                Some(n) => w + gap + render::label_width(fonts, n, scale, Weight::NORMAL),
                None => w,
            }
        }
        Content::Notice(n) => render::label_width(fonts, n, scale, Weight::NORMAL),
        Content::Words(key) => {
            let words = caption.map_or(0., words_extent).ceil() as u32;
            match caption {
                Some(f) if f.presence >= 1. => words,
                _ => words.max(label(fonts, *key)),
            }
        }
    }
}

/// How far the caption's words reach from the row's start.
fn words_extent(frame: &CaptionFrame) -> f32 {
    let (lo, hi) = frame.words.iter().fold((f32::MAX, 0f32), |(lo, hi), w| {
        (lo.min(w.x), hi.max(w.x + w.width))
    });
    if lo == f32::MAX {
        0.
    } else {
        (hi - lo.min(0.)).min(frame.area)
    }
}

/// A mask over the text area, the prototype's `.cap-clip`: a hard edge at
/// the start (a pixel of room for antialiasing), a linear 40-unit fade when
/// the text overflows (`.over`), room past the end for overhanging glyphs.
fn clip(size: (u32, u32), text: Rect, scale: f32, over: bool) -> Option<Mask> {
    let mut mask = Mask::new(size.0, size.1)?;
    let left = text.x as f32 - if over { 0. } else { 1. };
    let fade = (OVER_FADE * scale).max(1.);
    let right = (text.x + text.width as i32) as f32 + 3. * scale;
    let row: Vec<u8> = (0..size.0)
        .map(|x| {
            let c = x as f32 + 0.5;
            if c < left || c > right {
                0
            } else if over {
                (((c - left) / fade).min(1.) * 255.).round() as u8
            } else {
                255
            }
        })
        .collect();
    for line in mask.data_mut().chunks_mut(size.0 as usize) {
        line.copy_from_slice(&row);
    }
    Some(mask)
}

/// Inflate a rectangle by `d` pixels on every side.
fn grow(r: Rect, d: f32, dy: f32) -> Rect {
    let d = d.round() as i32;
    Rect {
        x: r.x - d,
        y: r.y - d + dy.round() as i32,
        width: (r.width as i32 + 2 * d).max(1) as u32,
        height: (r.height as i32 + 2 * d).max(1) as u32,
    }
}

/// Everything the caption pill needs for one frame.
pub(in crate::overlay) struct Frame<'a> {
    pub layout: &'a PillLayout,
    pub capsule: Capsule,
    pub opacity: f32,
    pub content: &'a Content,
    pub caption: Option<&'a CaptionFrame>,
    pub catalog: &'a I18nCatalog,
    /// The native glass is behind the pill.
    pub material: bool,
    /// The widest the text may grow: a longer label shortens its notice.
    pub text_max: u32,
}

impl Painter {
    /// The Jupie surface: transparent but for the caption pill.
    pub(in crate::overlay) fn paint(&mut self, renderer: &mut Renderer, f: Frame<'_>) -> Pixmap {
        let (w, h) = (f.layout.bounds.width.max(1), f.layout.bounds.height.max(1));
        let mut out = Pixmap::new(w, h).unwrap();
        if f.opacity <= 0.004 || *f.content == Content::None && f.capsule.text.width == 0 {
            return out;
        }
        let s = f.layout.scale;
        let mut layer = Pixmap::new(w, h).unwrap();
        let pill = f.capsule.pill;
        let radius = pill.height as f32 / 2.;
        // The shadow, outside the pill only: the glass shows through inside.
        let steps = 8;
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let spread = SHADOW_BLUR * s * t / 2.;
            if let Some(path) = squircle(
                grow(pill, spread, SHADOW_OFFSET * s * 0.85),
                radius + spread,
            ) {
                fill(
                    &mut layer,
                    &path,
                    with_alpha(
                        Color::rgba(0, 0, 0, 255),
                        SHADOW_ALPHA / steps as f32 * 1.6 * (1. - t * 0.6),
                    ),
                );
            }
        }
        if let Some(path) = squircle(pill, radius) {
            let clear = Paint {
                blend_mode: BlendMode::Clear,
                ..Default::default()
            };
            layer.fill_path(
                &path,
                &clear,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
            fill(&mut layer, &path, material_tint(f.material));
        }
        let tint = f.caption.map_or(0., |c| c.tint);
        if let Some(path) = squircle(grow(pill, -0.5, 0.), radius - 0.5) {
            let rim = mix(
                with_alpha(Color::rgb(255, 255, 255), RIM_ALPHA),
                with_alpha(SYSTEM_GREEN, RIM_LIT_ALPHA),
                tint,
            );
            stroke(&mut layer, &path, rim, s.max(1.));
        }
        self.text(renderer, &mut layer, &f);
        out.draw_pixmap(
            0,
            0,
            layer.as_ref(),
            &PixmapPaint {
                opacity: f.opacity.min(1.),
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
        out
    }

    fn text(&mut self, renderer: &mut Renderer, layer: &mut Pixmap, f: &Frame<'_>) {
        let s = f.layout.scale;
        let text = f.capsule.text;
        let mut ink = Pixmap::new(layer.width(), layer.height()).unwrap();
        let cache = self.cache.get_or_insert_with(SwashCache::new);
        let mut over = false;
        let mut label =
            |renderer: &mut Renderer, ink: &mut Pixmap, key: &str, notice: Option<&str>, a: f32| {
                let need = label(renderer, cache, ink, (text, f.text_max), s, key, notice, a);
                over = need.min(f.text_max) > text.width + 1;
            };
        match f.content {
            Content::None => {}
            Content::Label(key, notice) => label(
                renderer,
                &mut ink,
                f.catalog.text(*key),
                notice.as_deref(),
                1.,
            ),
            // A notice alone reads as primary text.
            Content::Notice(n) => label(renderer, &mut ink, "", Some(n), 1.),
            Content::Words(key) => {
                let presence = f.caption.map_or(0., |c| c.presence);
                if presence < 1. {
                    label(
                        renderer,
                        &mut ink,
                        f.catalog.text(*key),
                        None,
                        1. - presence,
                    );
                }
                if let Some(frame) = f.caption {
                    let extent = words_extent(frame);
                    let used = extent.min(frame.area).ceil() as u32;
                    let end = text.x + text.width as i32;
                    let mut row = f.layout.clone();
                    row.status = if frame.rtl {
                        Rect {
                            x: text.x,
                            width: used.max(1),
                            ..text
                        }
                    } else {
                        Rect {
                            x: end - used as i32,
                            width: used.max(1),
                            ..text
                        }
                    };
                    renderer.caption(&mut ink, &row, frame);
                    over |= used > text.width + 1 || extent >= frame.area;
                }
            }
        }
        let mask = clip((layer.width(), layer.height()), text, s, over);
        layer.draw_pixmap(
            0,
            0,
            ink.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            mask.as_ref(),
        );
    }
}

/// A label and a notice after it, ending at the end of the text area once
/// it is fully grown. An empty label leaves a notice alone, drawn as
/// primary text. What does not fit in the widest text area ends in an
/// ellipsis, the notice first. Returns the width they need untruncated.
#[allow(clippy::too_many_arguments)]
fn label(
    renderer: &mut Renderer,
    cache: &mut SwashCache,
    ink: &mut Pixmap,
    (text, max): (Rect, u32),
    s: f32,
    key_text: &str,
    notice: Option<&str>,
    a: f32,
) -> u32 {
    let fonts = &mut renderer.fonts;
    let size = LABEL_PT * s;
    let lw = if key_text.is_empty() {
        0
    } else {
        render::label_width(fonts, key_text, s, Weight::SEMIBOLD) as i32
    };
    let gap = if lw > 0 && notice.is_some() {
        (NOTICE_GAP * s).round() as i32
    } else {
        0
    };
    let nw = notice.map_or(0, |n| {
        render::label_width(fonts, n, s, Weight::NORMAL) as i32
    });
    let need = lw + gap + nw;
    let room = need.min(max as i32);
    let x = text.x + text.width as i32 - room;
    let lw = lw.min(room);
    let nw = (room - lw - gap).max(0);
    // Room for glyphs that overhang their advance.
    let slack = (3. * s).ceil() as i32;
    if a > 0.004 && lw > 0 {
        let r = Rect {
            x,
            width: (lw + if nw > 0 { slack } else { 0 }) as u32,
            ..text
        };
        draw_text(
            (fonts, cache),
            ink,
            r,
            key_text,
            with_alpha(TEXT, a),
            (size, Weight::SEMIBOLD, Align::Left),
            false,
        );
    }
    if let Some(n) = notice.filter(|_| a > 0.004 && nw > 0) {
        let color = if lw > 0 { TEXT_2 } else { TEXT };
        let truncated = lw + gap + nw < need;
        let r = Rect {
            x: x + lw + gap,
            width: (nw + if truncated { 0 } else { slack }) as u32,
            ..text
        };
        draw_text(
            (fonts, cache),
            ink,
            r,
            n,
            with_alpha(color, a),
            (size, Weight::NORMAL, Align::Left),
            false,
        );
    }
    need as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::caption::WordFrame;

    fn frame(words: &[(f32, f32)], area: f32, presence: f32) -> CaptionFrame {
        CaptionFrame {
            presence,
            width: 1.,
            area,
            rtl: false,
            tint: 0.,
            ripple: None,
            dim: 1.,
            reduce_motion: false,
            words: words
                .iter()
                .enumerate()
                .map(|(i, &(x, width))| WordFrame {
                    id: i as u64,
                    text: "w".into(),
                    x,
                    width,
                    scale: 1.,
                    alpha: 1.,
                    ink: 1.,
                    previous: None,
                    ghost: None,
                })
                .collect(),
        }
    }

    #[test]
    fn caption_width_is_what_the_words_reach() {
        assert_eq!(words_extent(&frame(&[], 400., 1.)), 0.);
        assert_eq!(
            words_extent(&frame(&[(0., 40.), (46., 60.)], 400., 1.)),
            106.
        );
        // Overflowing words are right-aligned past the start: the whole area.
        assert_eq!(
            words_extent(&frame(&[(-80., 200.), (126., 274.)], 400., 1.)),
            400.
        );
    }

    #[test]
    fn clip_cuts_at_the_start_fades_overflow_and_stops_after_the_end() {
        let text = Rect {
            x: 100,
            y: 0,
            width: 200,
            height: 10,
        };
        let m = clip((400, 10), text, 1., false).unwrap();
        let row = &m.data()[..400];
        assert_eq!((row[98], row[99], row[100]), (0, 255, 255));
        assert_eq!(row[302], 255);
        assert_eq!(row[304], 0);
        let over = clip((400, 10), text, 1., true).unwrap();
        let row = &over.data()[..400];
        assert_eq!(row[99], 0);
        assert_eq!(row[120], 131, "overflow fades in linearly over 40 units");
        assert_eq!(row[140], 255);
    }
}
