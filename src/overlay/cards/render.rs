//! Painting cards in the HUD's own language: the same squircle surface and
//! tint as the Pill and the Quick Panel (over the same native material on
//! macOS), SF Pro through cosmic-text, no outlines, quiet hover and pressed
//! fills. Every component lays out once per content and scale and repaints
//! cheaply for hover, press and selection.
//!
//! A component is a variant of [`Content`] plus a layout and a paint
//! function here. The deck, the layout pass, motion and the platform host
//! never look inside a card, so a new component touches only this file and
//! its variant.
use cosmic_text::{Align, Color, FontSystem, SwashCache, Weight};
use tiny_skia::{PathBuilder, Pixmap};

use super::text::{self, Direction, Paragraph, Style};
use super::{CardKind, Content};
use crate::desktop::Rect;
use crate::overlay::render::{
    ButtonState, SYSTEM_BLUE, SYSTEM_GREEN, SYSTEM_ORANGE, TEXT, TEXT_2, Tone, button_shape,
    draw_text, fill, glyph, squircle, stroke, surface,
};

// Layout units are points; `s` turns them into device pixels.
pub const RADIUS: f32 = 16.;
const PAD_X: f32 = 14.;
const PAD_Y: f32 = 12.;
const MIN_W: f32 = 180.;
const PROMPT_MIN_W: f32 = 240.;
pub const MAX_W: f32 = 340.;
const BADGE: f32 = 18.;
const BADGE_GAP: f32 = 10.;
const TITLE: (f32, f32) = (13., 17.);
const BODY: (f32, f32) = (13., 18.);
const TITLE_GAP: f32 = 2.;
const ROW_INSET: f32 = 6.;
const ROW_PAD_Y: f32 = 6.;
const ROW_MIN_H: f32 = 30.;
const ROW_GAP: f32 = 2.;
const KEY: f32 = 20.;
const KEY_INSET: f32 = 8.;
const LABEL_INSET: f32 = KEY_INSET + KEY + 10.;
const QUESTION_GAP: f32 = 8.;

/// Hard limits, in grapheme clusters and lines. The skill asks for far less;
/// these keep a runaway reply from filling the screen.
pub const TITLE_MAX: usize = 60;
pub const BODY_MAX: usize = 280;
pub const QUESTION_MAX: usize = 160;
pub const OPTION_MAX: usize = 80;
const TITLE_LINES: usize = 1;
const BODY_LINES: usize = 6;
const QUESTION_LINES: usize = 3;
const OPTION_LINES: usize = 2;
/// A body longer than a glance (`BODY_MAX`) is a detailed answer the user
/// asked for: it gets a reading card, wider and taller, instead of being
/// cut. The owner splits longer text into several of these
/// ([`super::api::READING_CHUNK`] each), so these caps are only a backstop.
const READING_W: f32 = 440.;
pub const READING_MAX: usize = 900;
const READING_LINES: usize = 14;

/// Interaction state that changes pixels but not layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    pub selected: Option<usize>,
    /// A native material blurs the desktop behind the card.
    pub material: bool,
}

/// A laid-out card: its size and what goes where, in device pixels.
pub struct Laid {
    pub w: u32,
    pub h: u32,
    pub radius: u32,
    pub direction: Direction,
    scale: f32,
    body: Body,
}

enum Body {
    Message {
        badge: Option<(CardKind, (f32, f32))>,
        title: Option<(Paragraph, (i32, i32))>,
        text: (Paragraph, (i32, i32)),
    },
    Prompt {
        badge: (f32, f32),
        question: (Paragraph, (i32, i32)),
        rows: Vec<Row>,
    },
}

struct Row {
    bounds: Rect,
    key: (f32, f32),
    label: (Paragraph, (i32, i32)),
}

/// Pixels and click targets of one card, local to its top-left corner.
pub struct View {
    pub pixels: Pixmap,
    /// Option rows, by option index.
    pub hits: Vec<(Rect, usize)>,
}

fn px(v: f32, s: f32) -> i32 {
    (v * s).round() as i32
}

fn style((size, line): (f32, f32), weight: Weight, s: f32) -> Style {
    Style {
        size: size * s,
        line: (line * s).round(),
        weight,
    }
}

/// The letters options are known by.
pub const LETTERS: [char; 6] = ['A', 'B', 'C', 'D', 'E', 'F'];

impl Laid {
    pub fn new(content: &Content, fonts: &mut FontSystem, scale: f32) -> Self {
        let s = if scale.is_finite() {
            scale.clamp(0.5, 4.)
        } else {
            1.
        };
        match content {
            Content::Message { title, body, kind } => {
                message(fonts, s, title.as_deref(), body, *kind)
            }
            Content::Prompt { question, options } => prompt(fonts, s, question, options),
        }
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn paint(&mut self, fonts: &mut FontSystem, cache: &mut SwashCache, look: Look) -> View {
        let s = self.scale;
        let mut pixels = Pixmap::new(self.w.max(1), self.h.max(1)).expect("card pixmap");
        surface(&mut pixels, self.radius, look.material);
        let rtl = self.direction == Direction::Rtl;
        let mut hits = Vec::new();
        match &mut self.body {
            Body::Message { badge, title, text } => {
                if let Some((kind, at)) = badge {
                    kind_badge(&mut pixels, fonts, cache, *kind, *at, s);
                }
                if let Some((p, at)) = title {
                    paragraph(&mut pixels, fonts, cache, p, *at, TEXT);
                }
                paragraph(&mut pixels, fonts, cache, &mut text.0, text.1, TEXT);
            }
            Body::Prompt {
                badge,
                question,
                rows,
            } => {
                kind_badge(&mut pixels, fonts, cache, CardKind::Question, *badge, s);
                paragraph(&mut pixels, fonts, cache, &mut question.0, question.1, TEXT);
                for (i, row) in rows.iter_mut().enumerate() {
                    let chosen = look.selected == Some(i);
                    let dim = if look.selected.is_some() && !chosen {
                        0.35
                    } else {
                        1.
                    };
                    let state = ButtonState {
                        hover: look.selected.is_none() && look.hover == Some(i),
                        pressed: look.selected.is_none() && look.pressed == Some(i),
                    };
                    if chosen {
                        if let Some(path) = squircle(row.bounds, 9. * s) {
                            fill(&mut pixels, &path, SYSTEM_BLUE);
                        }
                    } else if (state.hover || state.pressed)
                        && let Some(path) = squircle(row.bounds, 9. * s)
                    {
                        let a = if state.pressed { 46 } else { 28 };
                        fill(&mut pixels, &path, Color::rgba(255, 255, 255, a));
                    }
                    let key = Rect {
                        x: (row.key.0 - KEY / 2. * s).round() as i32,
                        y: (row.key.1 - KEY / 2. * s).round() as i32,
                        width: px(KEY, s) as u32,
                        height: px(KEY, s) as u32,
                    };
                    if chosen {
                        if let Some(path) = squircle(key, 6. * s) {
                            fill(&mut pixels, &path, Color::rgba(255, 255, 255, 64));
                        }
                        check(&mut pixels, row.key, s * 0.9, TEXT);
                    } else {
                        let tone_state = ButtonState {
                            hover: state.hover,
                            pressed: state.pressed,
                        };
                        button_shape(&mut pixels, key, Tone::Neutral, tone_state, dim, 6. * s);
                        draw_text(
                            (fonts, cache),
                            &mut pixels,
                            key,
                            &LETTERS[i].to_string(),
                            fade(TEXT, dim),
                            (12. * s, Weight::SEMIBOLD, Align::Center),
                            false,
                        );
                    }
                    let color = if chosen { TEXT } else { fade(TEXT, dim) };
                    paragraph(
                        &mut pixels,
                        fonts,
                        cache,
                        &mut row.label.0,
                        row.label.1,
                        color,
                    );
                    hits.push((row.bounds, i));
                }
                let _ = rtl;
            }
        }
        View { pixels, hits }
    }
}

fn fade(c: Color, opacity: f32) -> Color {
    Color::rgba(c.r(), c.g(), c.b(), (c.a() as f32 * opacity).round() as u8)
}

fn paragraph(
    pixels: &mut Pixmap,
    fonts: &mut FontSystem,
    cache: &mut SwashCache,
    p: &mut Paragraph,
    (x, y): (i32, i32),
    color: Color,
) {
    // A little room past the line box for overhanging glyphs.
    let slack = (p.buffer.metrics().line_height * 0.3).ceil() as u32;
    let clip = (p.width + slack, p.height + slack);
    let (pw, ph) = (pixels.width() as i32, pixels.height() as i32);
    let dst = pixels.data_mut();
    for run in p.buffer.layout_runs() {
        let shift = hanging(&run);
        for g in run.glyphs {
            let glyph = g.physical((shift, run.line_y), 1.);
            let tint = g.color_opt.unwrap_or(color);
            cache.with_pixels(fonts, glyph.cache_key, tint, |gx, gy, c| {
                let (lx, ly) = (glyph.x + gx, glyph.y + gy);
                let (dx, dy) = (x + lx, y + ly);
                if lx < 0
                    || ly < 0
                    || lx >= clip.0 as i32
                    || ly >= clip.1 as i32
                    || !(0..pw).contains(&dx)
                    || !(0..ph).contains(&dy)
                {
                    return;
                }
                let i = 4 * (dy as usize * pw as usize + dx as usize);
                // cosmic-text hands over glyph coverage as the alpha.
                let alpha = u32::from(c.a()) * u32::from(tint.a()) / 255;
                for (d, s) in dst[i..i + 4].iter_mut().zip([c.r(), c.g(), c.b(), 255]) {
                    *d = ((u32::from(s) * alpha + u32::from(*d) * (255 - alpha) + 127) / 255) as u8;
                }
            });
        }
    }
}

/// How far to move a wrapped line so the spaces the wrap pushed to its
/// logical start hang outside the box instead of indenting it: left for a
/// line that starts on the left, right for one that starts on the right.
fn hanging(run: &cosmic_text::LayoutRun) -> f32 {
    let mut order: Vec<&cosmic_text::LayoutGlyph> = run.glyphs.iter().collect();
    order.sort_by_key(|g| g.start);
    let lead: Vec<_> = order
        .into_iter()
        .take_while(|g| {
            run.text[g.start..g.end]
                .chars()
                .all(|c| c.is_whitespace() || matches!(c, '\u{200E}' | '\u{200F}'))
        })
        .collect();
    let width: f32 = lead.iter().map(|g| g.w).sum();
    if width <= 0. {
        return 0.;
    }
    let left = run.glyphs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min);
    let at_left = lead.iter().any(|g| g.w > 0. && (g.x - left).abs() < 0.5);
    if at_left { -width } else { width }
}

/// The leading x of a block of `width` pixels inside a card of `card_w`,
/// mirrored for right-to-left cards.
fn lead(direction: Direction, card_w: u32, inset: i32, width: u32) -> i32 {
    match direction {
        Direction::Ltr => inset,
        Direction::Rtl => card_w as i32 - inset - width as i32,
    }
}

fn message(
    fonts: &mut FontSystem,
    s: f32,
    title: Option<&str>,
    body: &str,
    kind: CardKind,
) -> Laid {
    let title = title
        .map(|t| text::clean(t, TITLE_MAX, false))
        .filter(|t| !t.is_empty());
    let body = text::clean(body, READING_MAX, true);
    let reading = text::cap(&body, BODY_MAX) != body;
    let (max_w, body_lines) = if reading {
        (READING_W, READING_LINES)
    } else {
        (MAX_W, BODY_LINES)
    };
    let direction = text::direction(&format!("{} {body}", title.as_deref().unwrap_or("")));
    // A plain reply needs no badge; a kind that means something gets one.
    let badge = !matches!(kind, CardKind::Info);
    let indent = if badge { BADGE + BADGE_GAP } else { 0. };
    let max_text = px(max_w - 2. * PAD_X - indent, s) as u32;
    let mut title_p = title.as_deref().map(|t| {
        Paragraph::new(
            fonts,
            t,
            style(TITLE, Weight::SEMIBOLD, s),
            max_text,
            TITLE_LINES,
            direction,
        )
    });
    let mut body_p = Paragraph::new(
        fonts,
        &body,
        style(BODY, Weight::NORMAL, s),
        max_text,
        body_lines,
        direction,
    );
    let natural = title_p.as_ref().map_or(0, |p| p.width).max(body_p.width);
    let w = (natural as i32 + px(2. * PAD_X + indent, s)).clamp(px(MIN_W, s), px(max_w, s)) as u32;
    let text_w = (w as i32 - px(2. * PAD_X + indent, s)).max(1) as u32;
    let text_x = lead(direction, w, px(PAD_X + indent, s), text_w);
    let mut y = px(PAD_Y, s);
    let title = title_p.take().map(|mut p| {
        p.set_width(fonts, text_w);
        let at = (text_x, y);
        y += p.height as i32 + px(TITLE_GAP, s);
        (p, at)
    });
    body_p.set_width(fonts, text_w);
    let body_at = (text_x, y);
    y += body_p.height as i32 + px(PAD_Y, s);
    let first_line = title.as_ref().map_or(BODY.1, |_| TITLE.1);
    let badge_x = match direction {
        Direction::Ltr => (PAD_X + BADGE / 2.) * s,
        Direction::Rtl => w as f32 - (PAD_X + BADGE / 2.) * s,
    };
    let badge = badge.then_some((kind, (badge_x, (PAD_Y + first_line / 2.) * s)));
    let h = y as u32;
    Laid {
        w,
        h,
        radius: px(RADIUS, s).min((w.min(h) / 2) as i32) as u32,
        direction,
        scale: s,
        body: Body::Message {
            badge,
            title,
            text: (body_p, body_at),
        },
    }
}

fn prompt(fonts: &mut FontSystem, s: f32, question: &str, options: &[String]) -> Laid {
    let question = text::clean(question, QUESTION_MAX, false);
    let options: Vec<String> = options
        .iter()
        .take(LETTERS.len())
        .map(|o| text::clean(o, OPTION_MAX, false))
        .collect();
    let direction = text::direction(&format!("{question} {}", options.join(" ")));
    let indent = BADGE + BADGE_GAP;
    let max_question = px(MAX_W - 2. * PAD_X - indent, s) as u32;
    let max_label = px(MAX_W - 2. * ROW_INSET - LABEL_INSET - 10., s) as u32;
    let mut question_p = Paragraph::new(
        fonts,
        &question,
        style(BODY, Weight::SEMIBOLD, s),
        max_question,
        QUESTION_LINES,
        direction,
    );
    let mut labels: Vec<Paragraph> = options
        .iter()
        .map(|o| {
            Paragraph::new(
                fonts,
                o,
                style(BODY, Weight::NORMAL, s),
                max_label,
                OPTION_LINES,
                direction,
            )
        })
        .collect();
    let natural = (question_p.width as i32 + px(2. * PAD_X + indent, s)).max(
        labels
            .iter()
            .map(|l| l.width as i32 + px(2. * ROW_INSET + LABEL_INSET + 10., s))
            .max()
            .unwrap_or(0),
    );
    let w = natural.clamp(px(PROMPT_MIN_W, s), px(MAX_W, s)) as u32;
    let question_w = (w as i32 - px(2. * PAD_X + indent, s)).max(1) as u32;
    question_p.set_width(fonts, question_w);
    let question_at = (
        lead(direction, w, px(PAD_X + indent, s), question_w),
        px(PAD_Y, s),
    );
    let badge_x = match direction {
        Direction::Ltr => (PAD_X + BADGE / 2.) * s,
        Direction::Rtl => w as f32 - (PAD_X + BADGE / 2.) * s,
    };
    let badge = (badge_x, (PAD_Y + BODY.1 / 2.) * s);
    let mut y = question_at.1 + question_p.height as i32 + px(QUESTION_GAP, s);
    let row_x = px(ROW_INSET, s);
    let row_w = w - 2 * row_x as u32;
    let label_w = (row_w as i32 - px(LABEL_INSET + 10., s)).max(1) as u32;
    let mut rows = Vec::new();
    for mut label in labels.drain(..) {
        label.set_width(fonts, label_w);
        let row_h = (label.height as i32 + px(2. * ROW_PAD_Y, s)).max(px(ROW_MIN_H, s));
        let bounds = Rect {
            x: row_x,
            y,
            width: row_w,
            height: row_h as u32,
        };
        let key_x = match direction {
            Direction::Ltr => (ROW_INSET + KEY_INSET + KEY / 2.) * s,
            Direction::Rtl => w as f32 - (ROW_INSET + KEY_INSET + KEY / 2.) * s,
        };
        // The key sits on the first line; the label's first line centres on it.
        let first = px(ROW_PAD_Y, s) + label.buffer.metrics().line_height as i32 / 2;
        let label_y = if label.lines <= 1 {
            y + (row_h - label.height as i32) / 2
        } else {
            y + px(ROW_PAD_Y, s)
        };
        let key_y = if label.lines <= 1 {
            y as f32 + row_h as f32 / 2.
        } else {
            (y + first) as f32
        };
        let label_x = lead(direction, w, row_x + px(LABEL_INSET, s), label_w);
        rows.push(Row {
            bounds,
            key: (key_x, key_y),
            label: (label, (label_x, label_y)),
        });
        y += row_h + px(ROW_GAP, s);
    }
    let h = (y - px(ROW_GAP, s) + px(ROW_INSET, s)) as u32;
    Laid {
        w,
        h,
        radius: px(RADIUS, s).min((w.min(h) / 2) as i32) as u32,
        direction,
        scale: s,
        body: Body::Prompt {
            badge,
            question: (question_p, question_at),
            rows,
        },
    }
}

/// A filled circle with a white mark, like the Pill's error glyph.
fn kind_badge(
    p: &mut Pixmap,
    fonts: &mut FontSystem,
    cache: &mut SwashCache,
    kind: CardKind,
    (x, y): (f32, f32),
    s: f32,
) {
    let r = BADGE / 2. * s;
    match kind {
        CardKind::Warning => glyph::alert(p, (x, y), s * BADGE / 15., SYSTEM_ORANGE),
        CardKind::Success => {
            if let Some(dot) = PathBuilder::from_circle(x, y, r) {
                fill(p, &dot, SYSTEM_GREEN);
            }
            check(p, (x, y), s, TEXT);
        }
        CardKind::Question | CardKind::Info => {
            if let Some(dot) = PathBuilder::from_circle(x, y, r) {
                fill(p, &dot, SYSTEM_BLUE);
            }
            let mark = if kind == CardKind::Question { "?" } else { "i" };
            let b = Rect {
                x: (x - r).round() as i32,
                y: (y - r).round() as i32,
                width: (2. * r).round() as u32,
                height: (2. * r).round() as u32,
            };
            draw_text(
                (fonts, cache),
                p,
                b,
                mark,
                TEXT,
                (12. * s, Weight::BOLD, Align::Center),
                false,
            );
        }
    }
}

fn check(p: &mut Pixmap, (x, y): (f32, f32), s: f32, color: Color) {
    let mut path = PathBuilder::new();
    path.move_to(x - 4. * s, y + 0.2 * s);
    path.line_to(x - 1.2 * s, y + 3. * s);
    path.line_to(x + 4.2 * s, y - 3. * s);
    if let Some(path) = path.finish() {
        stroke(p, &path, color, 2. * s);
    }
}

/// Text colour for secondary lines, kept here so components agree.
#[allow(dead_code)]
pub const SECONDARY: Color = TEXT_2;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::render::font_system;

    fn msg(body: &str) -> Content {
        Content::Message {
            title: None,
            body: body.into(),
            kind: CardKind::Info,
        }
    }

    #[test]
    fn a_space_the_wrap_pushes_to_a_line_start_hangs_outside_the_box() {
        let mut fonts = font_system();
        let cases = [
            (
                Direction::Ltr,
                "Keep them open in Keynote and do nothing else for now, I will decide later",
            ),
            (
                Direction::Rtl,
                "השאר אותן פתוחות ב-Keynote ואל תעשה שום דבר אחר כרגע, אני אחליט אחר כך",
            ),
        ];
        let style = Style {
            size: 28.,
            line: 36.,
            weight: Weight::NORMAL,
        };
        for (direction, text) in cases {
            for w in [300, 420, 500, 560] {
                let p = Paragraph::new(&mut fonts, text, style, w, 4, direction);
                assert!(p.lines > 1);
                for run in p.buffer.layout_runs() {
                    let shift = hanging(&run);
                    let ink: Vec<_> = run
                        .glyphs
                        .iter()
                        .filter(|g| g.w > 0. && !run.text[g.start..g.end].trim().is_empty())
                        .collect();
                    let l = ink
                        .iter()
                        .map(|g| g.x + shift)
                        .fold(f32::INFINITY, f32::min);
                    let r = ink.iter().map(|g| g.x + g.w + shift).fold(0., f32::max);
                    match direction {
                        Direction::Ltr => assert!(l.abs() < 0.5, "{w}: starts at {l}"),
                        Direction::Rtl => {
                            assert!(
                                (r - p.width as f32).abs() < 1.5,
                                "{w}: ends at {r} of {}",
                                p.width
                            )
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cards_hug_short_text_and_cap_their_width() {
        let mut fonts = font_system();
        for s in [1f32, 2.] {
            let short = Laid::new(&msg("Done."), &mut fonts, s);
            assert_eq!(
                short.w,
                px(MIN_W, s) as u32,
                "a short reply keeps the minimum width"
            );
            let long = Laid::new(&msg(&"word ".repeat(40)), &mut fonts, s);
            // Wrapped text hugs its longest line, never past the cap.
            assert!(
                long.w <= px(MAX_W, s) as u32 && long.w >= px(MAX_W - 40., s) as u32,
                "{}",
                long.w
            );
            assert!(long.h > short.h);
        }
    }

    #[test]
    fn over_long_text_stops_at_the_reading_cap() {
        let mut fonts = font_system();
        let s = 2.;
        let huge = "This reply ignores the word limit entirely and keeps going. ".repeat(30);
        let laid = Laid::new(&msg(&huge), &mut fonts, s);
        let Body::Message { text, .. } = &laid.body else {
            unreachable!()
        };
        assert!(text.0.lines <= READING_LINES, "{} lines", text.0.lines);
        let max_h = px(PAD_Y * 2. + BODY.1 * READING_LINES as f32, s) as u32 + 2;
        assert!(laid.h <= max_h, "{} > {max_h}", laid.h);
        assert!(laid.w <= px(READING_W, s) as u32);
        // Both caps hold for Hebrew too.
        let hebrew = "התשובה הזו ארוכה מדי ולכן היא נחתכת בסוף. ".repeat(30);
        let laid = Laid::new(&msg(&hebrew), &mut fonts, s);
        assert_eq!(laid.direction, Direction::Rtl);
        assert!(laid.h <= max_h);
    }

    #[test]
    fn a_detailed_answer_gets_a_reading_card_that_holds_a_whole_chunk() {
        let mut fonts = font_system();
        let s = 2.;
        let glance = Laid::new(&msg(&"word ".repeat(50)), &mut fonts, s);
        assert!(glance.w <= px(MAX_W, s) as u32, "a glance stays narrow");
        // A chunk the owner sends, in English and Hebrew, at its longest:
        // wider than a glance and never cut.
        for sentence in [
            "The invoice from March is the one Acme disputed, so I left it as a draft. ",
            "החשבונית ממרץ היא זו שאקמה ערערה עליה, לכן השארתי אותה כטיוטה במערכת. ",
        ] {
            let mut chunk = String::new();
            while chunk.chars().count() + sentence.chars().count() <= super::super::api::READING_CHUNK {
                chunk.push_str(sentence);
            }
            let laid = Laid::new(&msg(&chunk), &mut fonts, s);
            let Body::Message { text, .. } = &laid.body else {
                unreachable!()
            };
            assert!(laid.w > px(MAX_W, s) as u32, "{}", laid.w);
            assert!(
                text.0.lines < READING_LINES,
                "{} lines leave no room: the chunk would be cut",
                text.0.lines
            );
            assert!(!text::clean(&chunk, READING_MAX, true).ends_with('…'));
        }
    }

    #[test]
    fn prompt_rows_are_targets_in_order_and_mirror_for_hebrew() {
        let mut fonts = font_system();
        for (question, options, rtl) in [
            ("Which account?", vec!["Work", "Personal"], false),
            ("באיזה חשבון?", vec!["עבודה", "אישי", "שניהם"], true),
        ] {
            let content = Content::Prompt {
                question: question.into(),
                options: options.iter().map(|o| o.to_string()).collect(),
            };
            let mut laid = Laid::new(&content, &mut fonts, 2.);
            assert_eq!(laid.direction == Direction::Rtl, rtl);
            let mut cache = SwashCache::new();
            let view = laid.paint(&mut fonts, &mut cache, Look::default());
            assert_eq!(view.hits.len(), options.len());
            for pair in view.hits.windows(2) {
                assert!(pair[1].0.y >= pair[0].0.y + pair[0].0.height as i32);
            }
            for (rect, _) in &view.hits {
                assert!(rect.x >= 0 && rect.x as u32 + rect.width <= laid.w);
                assert!(rect.y >= 0 && rect.y as u32 + rect.height <= laid.h);
            }
            let Body::Prompt { rows, .. } = &laid.body else {
                unreachable!()
            };
            let key_left = rows[0].key.0 < laid.w as f32 / 2.;
            assert_eq!(key_left, !rtl, "letter keys lead the row");
        }
    }
}
