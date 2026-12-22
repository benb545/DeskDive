//! Card text: base direction, clean-up, hard caps and wrapped paragraphs.
//!
//! Shaping and bidi ordering are cosmic-text's (rustybuzz and unicode-bidi);
//! this file only decides the paragraph direction, the faces and the limits.
//! Hebrew and Arabic runs use the same system faces as the Pill's captions
//! (`render::SCRIPT_FAMILIES`), so both read as SF Pro.
use cosmic_text::{
    Attrs, Buffer, Ellipsize, EllipsizeHeightLimit, Family, FontSystem, Metrics, Shaping, Weight,
    Wrap,
};

use crate::overlay::render::SCRIPT_FAMILIES;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Ltr,
    Rtl,
}

/// The bidi class of a letter, reduced to what decides a paragraph:
/// Hebrew, Arabic, Syriac and Thaana letters are right to left, every other
/// letter left to right. Digits, punctuation and marks decide nothing.
fn strong(c: char) -> Option<Direction> {
    match c as u32 {
        0x05D0..=0x05F4
        | 0xFB1D..=0xFB4F
        | 0x0620..=0x064A
        | 0x066E..=0x06D3
        | 0x06FA..=0x06FF
        | 0x0710..=0x074F
        | 0x0750..=0x077F
        | 0x0780..=0x07A5
        | 0x08A0..=0x08C9
        | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFC => Some(Direction::Rtl),
        _ if c.is_alphabetic() => Some(Direction::Ltr),
        _ => None,
    }
}

/// The direction a reader of this text expects. Most words decide, so a
/// Hebrew sentence that opens with "Chrome" still reads right to left; a tie
/// goes to the first word with a letter, as in Unicode's own rule.
pub fn direction(text: &str) -> Direction {
    let (mut rtl, mut ltr, mut first) = (0usize, 0usize, None);
    for word in text.split_whitespace() {
        if let Some(d) = word.chars().find_map(strong) {
            first.get_or_insert(d);
            match d {
                Direction::Rtl => rtl += 1,
                Direction::Ltr => ltr += 1,
            }
        }
    }
    match rtl.cmp(&ltr) {
        std::cmp::Ordering::Greater => Direction::Rtl,
        std::cmp::Ordering::Less => Direction::Ltr,
        std::cmp::Ordering::Equal => first.unwrap_or(Direction::Ltr),
    }
}

/// One line per paragraph, no control characters, no markdown emphasis,
/// single spaces, and at most `max` grapheme clusters: a backstop for text
/// that ignores the word limit. Over-long text ends in an ellipsis.
pub fn clean(text: &str, max: usize, keep_breaks: bool) -> String {
    let text = text.replace("**", "").replace("__", "").replace('`', "");
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let words: Vec<&str> = line
            .split(|c: char| c.is_whitespace() || (c.is_control() && c != '\n'))
            .filter(|w| !w.is_empty())
            .collect();
        if words.is_empty() {
            continue;
        }
        lines.push(words.join(" "));
    }
    let joined = lines.join(if keep_breaks { "\n" } else { " " });
    cap(&joined, max)
}

/// Keep at most `max` grapheme clusters, ending with "…" when cut.
pub fn cap(text: &str, max: usize) -> String {
    let max = max.max(1);
    if text.graphemes(true).nth(max).is_none() {
        return text.to_owned();
    }
    let kept: String = text.graphemes(true).take(max - 1).collect();
    let trimmed = kept.trim_end_matches(|c: char| c.is_whitespace() || ",;:-–—".contains(c));
    format!("{trimmed}…")
}

/// Count words the way a reader would: runs of letters or digits.
pub fn word_count(text: &str) -> usize {
    text.unicode_words().count()
}

#[derive(Clone, Copy, Debug)]
pub struct Style {
    /// Font size in device pixels.
    pub size: f32,
    /// Line height in device pixels.
    pub line: f32,
    pub weight: Weight,
}

/// Wrapped, direction-marked text ready to draw. Widths and heights are
/// device pixels.
pub struct Paragraph {
    pub buffer: Buffer,
    pub width: u32,
    pub height: u32,
    pub lines: usize,
    pub direction: Direction,
}

/// The system face for a letter the UI face does not cover, if any.
fn script_family(c: char) -> Option<&'static str> {
    SCRIPT_FAMILIES
        .iter()
        .find(|(script, _)| script(c))
        .map(|(_, family)| *family)
}

/// Split text into runs that share a face. Spaces, digits and punctuation
/// stay with the run they sit in, so a word never changes face midway.
fn script_runs(text: &str) -> Vec<(&str, Option<&'static str>)> {
    let mut runs: Vec<(&str, Option<&'static str>)> = Vec::new();
    let mut start = 0;
    let mut current: Option<Option<&'static str>> = None;
    for (i, c) in text.char_indices() {
        if !c.is_alphabetic() {
            continue;
        }
        let family = script_family(c);
        match current {
            None => current = Some(family),
            Some(f) if f != family => {
                // Break at the space before this word, if there is one.
                let cut = text[start..i]
                    .rfind(|c: char| c.is_whitespace())
                    .map_or(i, |at| start + at + 1);
                let cut = if cut <= start { i } else { cut };
                runs.push((&text[start..cut], f));
                start = cut;
                current = Some(family);
            }
            Some(_) => {}
        }
    }
    if start < text.len() {
        runs.push((&text[start..], current.flatten()));
    }
    runs
}

fn has_family(fonts: &FontSystem, name: &str) -> bool {
    use std::{collections::HashMap, sync::Mutex};
    static PRESENT: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);
    let mut present = PRESENT.lock().unwrap();
    *present
        .get_or_insert_with(HashMap::new)
        .entry(name.to_owned())
        .or_insert_with(|| {
            fonts
                .db()
                .faces()
                .any(|f| f.families.iter().any(|(family, _)| family == name))
        })
}

impl Paragraph {
    /// Wrap `text` to at most `max_width`, ending the last of `max_lines`
    /// with an ellipsis. `direction` forces the paragraph direction, so a
    /// mixed sentence keeps the card's reading order.
    pub fn new(
        fonts: &mut FontSystem,
        text: &str,
        style: Style,
        max_width: u32,
        max_lines: usize,
        direction: Direction,
    ) -> Self {
        // A strong mark of the wanted direction opens each line. Unicode's
        // rule then gives the line that direction; the mark has no width.
        let mark = match direction {
            Direction::Rtl => '\u{200F}',
            Direction::Ltr => '\u{200E}',
        };
        let marked: String = text
            .lines()
            .map(|line| format!("{mark}{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut buffer = Buffer::new_empty(Metrics::new(style.size, style.line));
        buffer.set_wrap(Wrap::WordOrGlyph);
        buffer.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(
            max_lines.max(1),
        )));
        buffer.set_size(Some(max_width.max(1) as f32), None);
        let attrs = Attrs::new().weight(style.weight);
        let spans: Vec<(&str, Attrs)> = script_runs(&marked)
            .into_iter()
            .map(
                |(run, family)| match family.filter(|f| has_family(fonts, f)) {
                    Some(name) => (run, attrs.clone().family(Family::Name(name))),
                    None => (run, attrs.clone()),
                },
            )
            .collect();
        buffer.set_rich_text(spans, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        let (natural, lines) = buffer
            .layout_runs()
            .fold((0f32, 0usize), |(w, n), run| (w.max(run.line_w), n + 1));
        let width = (natural.ceil() as u32).clamp(1, max_width.max(1));
        let mut paragraph = Self {
            buffer,
            width,
            height: 0,
            lines,
            direction,
        };
        paragraph.set_width(fonts, width);
        paragraph
    }

    /// Lay the text out again in a box of exactly `width` pixels, so a right
    /// to left paragraph ends at the box's right edge.
    pub fn set_width(&mut self, fonts: &mut FontSystem, width: u32) {
        self.width = width.max(1);
        self.buffer.set_size(Some(self.width as f32), None);
        self.buffer.shape_until_scroll(fonts, false);
        let (lines, bottom) = self
            .buffer
            .layout_runs()
            .fold((0usize, 0f32), |(n, _), run| {
                (n + 1, run.line_top + run.line_height)
            });
        self.lines = lines;
        self.height = bottom.ceil() as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hebrew_runs_get_their_own_face_and_words_never_split() {
        let runs = script_runs("\u{200F}פתחתי את Chrome בחלון חדש.");
        let text: Vec<(&str, bool)> = runs.iter().map(|(t, f)| (*t, f.is_some())).collect();
        assert_eq!(
            text,
            vec![
                ("\u{200F}פתחתי את ", true),
                ("Chrome ", false),
                ("בחלון חדש.", true)
            ]
        );
        assert_eq!(
            script_runs("Plain text, 2 lines."),
            vec![("Plain text, 2 lines.", None)]
        );
        assert_eq!(script_runs(""), vec![]);
    }

    #[test]
    fn direction_follows_most_words_and_ties_go_to_the_first() {
        assert_eq!(direction("Saved the file"), Direction::Ltr);
        assert_eq!(direction("שמרתי את הקובץ"), Direction::Rtl);
        // A Hebrew sentence that opens with a product name still reads RTL.
        assert_eq!(direction("Chrome נפתח בחלון חדש"), Direction::Rtl);
        assert_eq!(direction("Opened ספרים in Safari"), Direction::Ltr);
        assert_eq!(direction("נפתח Safari"), Direction::Rtl);
        assert_eq!(direction("Safari נפתח"), Direction::Ltr);
        // Digits and punctuation decide nothing.
        assert_eq!(direction("12:30 — ?"), Direction::Ltr);
        assert_eq!(direction("12:30 מחר"), Direction::Rtl);
        // Points under Hebrew letters are marks, not letters.
        assert_eq!(direction("שָׁלוֹם"), Direction::Rtl);
        assert_eq!(direction("مرحبا بك"), Direction::Rtl);
    }

    #[test]
    fn clean_collapses_whitespace_and_strips_emphasis() {
        assert_eq!(
            clean("  **Done**\t saved   `a.txt`  ", 100, false),
            "Done saved a.txt"
        );
        assert_eq!(clean("one\n\n\ntwo\u{7}three", 100, true), "one\ntwo three");
        assert_eq!(clean("one\ntwo", 100, false), "one two");
    }

    #[test]
    fn cap_counts_graphemes_and_ends_with_an_ellipsis() {
        assert_eq!(cap("short", 10), "short");
        assert_eq!(cap("exactly10!", 10), "exactly10!");
        assert_eq!(cap("one two three four", 9), "one two…");
        // Hebrew with points and an emoji family stay whole clusters.
        let hebrew = "שָׁלוֹם עוֹלָם";
        let capped = cap(hebrew, 5);
        assert!(capped.ends_with('…'));
        assert_eq!(capped.graphemes(true).count(), 5);
        let family = "👨‍👩‍👧 👨‍👩‍👧 👨‍👩‍👧";
        // Five clusters (three people, two spaces) cut to two, then trimmed.
        assert_eq!(cap(family, 3), "👨‍👩‍👧…");
    }

    #[test]
    fn word_count_handles_both_scripts() {
        assert_eq!(word_count("Saved it to Downloads."), 4);
        assert_eq!(word_count("שמרתי את זה בהורדות"), 4);
        assert_eq!(word_count("Opened Chrome ופתחתי טאב"), 4);
    }
}
