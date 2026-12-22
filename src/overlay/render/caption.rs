//! Painting the live caption: each word is shaped and rasterized once, then
//! composited every frame with its scale and opacity under a soft edge mask.
//! The wake indicator is drawn around the leading icon.

use super::*;
use crate::overlay::caption::{CaptionFrame, Metrics as RowMetrics, ripple_pulse};
use tiny_skia::{FilterQuality, Mask, PixmapPaint};

/// A word shaped and rasterized once.
pub(in crate::overlay) struct WordRaster {
    pixmap: Pixmap,
    /// The baseline, in raster pixels from the top.
    baseline: f32,
    advance: f32,
}

/// Transparent margin around a word raster, for overhanging glyphs.
const PAD: u32 = 3;
/// Soft edges just outside the text area, in layout units: old words fade
/// out there, and a word too wide for the area fades into its start.
const EDGE: f32 = 6.;
const WORD_WEIGHT: Weight = Weight::MEDIUM;
/// Text opacity, tentative and confirmed: neutral, then addressed.
const NEUTRAL: (f32, f32) = (0.42, 0.64);
const LIT: (f32, f32) = (0.66, 1.);
/// Rasters kept between frames.
const CACHE: usize = 96;

/// Whether a character belongs to a script.
type Script = fn(char) -> bool;

/// The macOS faces for scripts the system UI face does not cover. Without
/// them Hebrew falls back to Lucida Grande, which does not match SF Pro.
pub(in crate::overlay) const SCRIPT_FAMILIES: [(Script, &str); 2] = [
    (
        |c| matches!(c as u32, 0x0590..=0x05FF | 0xFB1D..=0xFB4F),
        ".SF Hebrew",
    ),
    (
        |c| matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF),
        ".SF Arabic",
    ),
];

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0., 1.)
}

pub(super) fn mix_color(a: Color, b: Color, t: f32) -> Color {
    let c = |x: u8, y: u8| mix(x as f32, y as f32, t).round() as u8;
    Color::rgba(
        c(a.r(), b.r()),
        c(a.g(), b.g()),
        c(a.b(), b.b()),
        c(a.a(), b.a()),
    )
}

impl Renderer {
    fn script_family(&mut self, text: &str) -> Option<&'static str> {
        let (_, family) = SCRIPT_FAMILIES
            .iter()
            .find(|(script, _)| text.chars().any(script))?;
        let fonts = &self.fonts;
        let present = *self.families.entry(family).or_insert_with(|| {
            fonts
                .db()
                .faces()
                .any(|f| f.families.iter().any(|(name, _)| name == family))
        });
        present.then_some(*family)
    }

    fn caption_buffer(&mut self, text: &str, size: f32, height: f32) -> Buffer {
        let family = self.script_family(text);
        let mut attrs = Attrs::new().weight(WORD_WEIGHT);
        if let Some(name) = family {
            attrs = attrs.family(cosmic_text::Family::Name(name));
        }
        let mut buffer = Buffer::new_empty(Metrics::new(size, height));
        buffer.set_size(None, Some(height));
        buffer.set_wrap(Wrap::None);
        buffer.set_text(text, &attrs, Shaping::Advanced, Some(Align::Left));
        buffer.shape_until_scroll(&mut self.fonts, false);
        buffer
    }

    /// The advance of one caption word, in device pixels.
    pub(in crate::overlay) fn caption_width(&mut self, text: &str, scale: f32) -> f32 {
        let size = LABEL_PT * scale;
        self.caption_buffer(text, size, size * 2.)
            .layout_runs()
            .next()
            .map_or(0., |run| run.line_w)
    }

    /// Row metrics for the caption at this layout's scale and full width.
    pub(in crate::overlay) fn caption_metrics(&mut self, layout: &PillLayout) -> RowMetrics {
        let scale = layout.scale;
        let gap = match self.caption_gap {
            Some((s, gap)) if s == scale => gap,
            _ => {
                let gap = self.caption_width("x x", scale) - self.caption_width("xx", scale);
                self.caption_gap = Some((scale, gap));
                gap
            }
        };
        let full = layout.speech_cap() as f32;
        if let Some(j) = &layout.jupie {
            // Jupie's caption pill has its own widest text area.
            return RowMetrics {
                area: j.text_max as f32,
                gap,
                scale,
            };
        }
        RowMetrics {
            area: layout.status.width as f32 + full - layout.bounds.width as f32,
            gap,
            scale,
        }
    }

    fn word_raster(&mut self, text: &str, scale: f32, height: u32) -> Option<&WordRaster> {
        let key = (text.to_owned(), scale.to_bits(), height);
        if !self.words.contains_key(&key) {
            if self.words.len() >= CACHE {
                self.words.clear();
            }
            let mut buffer = self.caption_buffer(text, LABEL_PT * scale, height as f32);
            let (advance, baseline) = buffer
                .layout_runs()
                .next()
                .map_or((0., 0.), |run| (run.line_w, run.line_y));
            let mut pixmap = Pixmap::new(advance.ceil() as u32 + 2 * PAD, height.max(1))?;
            let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
            let data = pixmap.data_mut();
            buffer.draw(&mut self.fonts, &mut self.cache, TEXT, |x, y, w, h, c| {
                // Glyph coverage in the text colour, premultiplied.
                let a = u32::from(c.a());
                for py in y.max(0)..(y + h as i32).min(ph) {
                    for px in (x + PAD as i32).max(0)..(x + PAD as i32 + w as i32).min(pw) {
                        let i = 4 * (py as usize * pw as usize + px as usize);
                        for (d, s) in data[i..i + 4].iter_mut().zip([c.r(), c.g(), c.b(), 255]) {
                            *d = ((u32::from(s) * a + u32::from(*d) * (255 - a) + 127) / 255) as u8;
                        }
                    }
                }
            });
            self.words.insert(
                key.clone(),
                WordRaster {
                    pixmap,
                    baseline,
                    advance,
                },
            );
        }
        self.words.get(&key)
    }

    /// Draw one word with its left edge at `left`, scaled about the middle
    /// of its baseline so the line never wobbles.
    #[allow(clippy::too_many_arguments)]
    fn blit_word(
        &mut self,
        p: &mut Pixmap,
        text: &str,
        (scale, status): (f32, Rect),
        left: f32,
        width: f32,
        zoom: f32,
        opacity: f32,
        mask: &Mask,
    ) {
        if opacity < 0.004 || zoom <= 0. {
            return;
        }
        let Some(raster) = self.word_raster(text, scale, status.height) else {
            return;
        };
        let (ax, ay) = (PAD as f32 + raster.advance / 2., raster.baseline);
        let (cx, cy) = (left + width / 2., status.y as f32 + raster.baseline);
        let (tx, ty) = (cx - zoom * ax, cy - zoom * ay);
        let still = zoom == 1. && tx.fract() == 0. && ty.fract() == 0.;
        let paint = PixmapPaint {
            opacity: opacity.min(1.),
            quality: if still {
                FilterQuality::Nearest
            } else {
                FilterQuality::Bilinear
            },
            ..Default::default()
        };
        p.draw_pixmap(
            0,
            0,
            raster.pixmap.as_ref(),
            &paint,
            Transform::from_row(zoom, 0., 0., zoom, tx, ty),
            Some(mask),
        );
    }

    /// The caption words over the text area of the Pill.
    pub(in crate::overlay) fn caption(
        &mut self,
        p: &mut Pixmap,
        layout: &PillLayout,
        frame: &CaptionFrame,
    ) {
        let s = layout.scale;
        let status = layout.status;
        let Some(mask) = edge_mask(p.width(), p.height(), status, s) else {
            return;
        };
        // The row hangs from its start edge, which stays put while the Pill
        // widens: the left for left-to-right text, else the right.
        let origin = if frame.rtl {
            (status.x + status.width as i32) as f32 - frame.area
        } else {
            status.x as f32
        };
        let opacity = |ink: f32| {
            mix(
                mix(NEUTRAL.0, NEUTRAL.1, ink),
                mix(LIT.0, LIT.1, ink),
                frame.tint,
            ) * frame.dim
        };
        for w in &frame.words {
            let a = opacity(w.ink);
            if let Some((text, fading)) = &w.previous {
                // Kept at the word's start edge: "to" growing into "tomorrow"
                // keeps its first letters where they were.
                let old = self
                    .word_raster(text, s, status.height)
                    .map_or(0., |r| r.advance);
                let left = if frame.rtl {
                    origin + w.x + w.width - old
                } else {
                    origin + w.x
                };
                self.blit_word(p, text, (s, status), left, old, 1., a * fading, &mask);
            }
            if let Some((x, fading)) = w.ghost {
                self.blit_word(
                    p,
                    &w.text,
                    (s, status),
                    origin + x,
                    w.width,
                    1.,
                    a * fading,
                    &mask,
                );
            }
            self.blit_word(
                p,
                &w.text,
                (s, status),
                origin + w.x,
                w.width,
                w.scale,
                a * w.alpha,
                &mask,
            );
        }
    }

    /// The listening waveform with the wake indicator: lit once addressed,
    /// with a one-shot ripple from the icon when the wake word is heard.
    pub(in crate::overlay) fn wake_icon(
        &mut self,
        p: &mut Pixmap,
        (x, y): (f32, f32),
        s: f32,
        frame: &CaptionFrame,
        dim: f32,
    ) {
        if let Some(r) = frame.ripple {
            ripple(p, (x, y), s, r, frame.reduce_motion);
        }
        let color = mix_color(alpha(TEXT, dim), alpha(SYSTEM_GREEN, dim), frame.tint);
        let pulse = match frame.ripple {
            Some(r) if !frame.reduce_motion => ripple_pulse(r),
            _ => 0.,
        };
        glyph::wave(p, (x, y), s * (1. + 0.14 * pulse), color);
    }
}

/// A ring that leaves the icon and fades, concentric with the end of the
/// capsule and stopping inside it. With reduced motion, a glow that only
/// fades in and out.
fn ripple(p: &mut Pixmap, (x, y): (f32, f32), s: f32, r: f32, reduce_motion: bool) {
    if reduce_motion {
        if let Some(disc) = PathBuilder::from_circle(x, y, 14. * s) {
            fill(
                p,
                &disc,
                alpha(SYSTEM_GREEN, 0.24 * (r * std::f32::consts::PI).sin()),
            );
        }
        return;
    }
    let e = 1. - (1. - r).powi(3);
    let radius = (11. + 8.5 * e) * s;
    // In quickly, out slowly.
    let a = (r / 0.08).min(1.) * (1. - r).powf(1.5);
    if let Some(glow) = PathBuilder::from_circle(x, y, radius) {
        fill(p, &glow, alpha(SYSTEM_GREEN, 0.12 * a));
    }
    if let Some(ring) = PathBuilder::from_circle(x, y, radius) {
        stroke(p, &ring, alpha(SYSTEM_GREEN, 0.9 * a), (1.6 - 0.6 * e) * s);
    }
}

/// Opaque over the text area, fading to clear over `EDGE` on both sides.
fn edge_mask(width: u32, height: u32, area: Rect, s: f32) -> Option<Mask> {
    let mut mask = Mask::new(width, height)?;
    let edge = (EDGE * s).max(1.);
    let (left, right) = (area.x as f32, (area.x + area.width as i32) as f32);
    let row: Vec<u8> = (0..width)
        .map(|x| {
            let c = x as f32 + 0.5;
            let a = ((c - (left - edge)) / edge).min(((right + edge) - c) / edge);
            let a = a.clamp(0., 1.);
            (a * a * (3. - 2. * a) * 255.).round() as u8
        })
        .collect();
    for line in mask.data_mut().chunks_mut(width as usize) {
        line.copy_from_slice(&row);
    }
    Some(mask)
}
