use super::*;
use CaptionAddress::*;

/// Eight pixels per character, so widths are easy to reason about.
fn measure(text: &str) -> f32 {
    text.chars().count() as f32 * 8.
}

struct Rig {
    captions: Captions,
    start: Instant,
    /// The fake clock only moves forward.
    last: u64,
}

impl Rig {
    fn new() -> Self {
        Self::with_area(320.)
    }

    fn with_area(area: f32) -> Self {
        let mut captions = Captions::default();
        captions.set_metrics(Metrics {
            area,
            gap: 4.,
            scale: 1.,
        });
        Self {
            captions,
            start: Instant::now(),
            last: 0,
        }
    }

    fn at(&self, ms: u64) -> Instant {
        self.start + Duration::from_millis(ms)
    }

    fn tick(&mut self, ms: u64) -> Instant {
        assert!(
            ms >= self.last,
            "the clock went back from {} to {ms}",
            self.last
        );
        self.last = ms;
        self.at(ms)
    }

    fn update(&mut self, ms: u64, text: &str, stable: usize, address: CaptionAddress, fin: bool) {
        let now = self.tick(ms);
        self.captions.update(
            now,
            CaptionUpdate {
                text: text.into(),
                stable_words: stable,
                address,
                is_final: fin,
            },
            &mut measure,
        );
    }

    fn frame(&mut self, ms: u64) -> Option<CaptionFrame> {
        let now = self.tick(ms);
        self.captions.frame(now, &mut measure)
    }

    fn visible(&mut self, ms: u64) -> Vec<String> {
        let _ = self.frame(ms);
        self.captions
            .visible_text()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn word<'a>(frame: &'a CaptionFrame, text: &str) -> &'a WordFrame {
        frame
            .words
            .iter()
            .find(|w| w.text.trim_matches(['\u{200E}', '\u{200F}']) == text)
            .unwrap_or_else(|| panic!("{text:?} not in {:?}", frame.words))
    }
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|w| (*w).to_owned()).collect()
}

// --- Transcript differences -------------------------------------------------

#[test]
fn diff_keeps_the_common_start_and_end() {
    use Edit::*;
    assert_eq!(
        diff(&["open"], &["open", "Chrome"]),
        vec![Keep, Insert("Chrome".into())]
    );
    assert_eq!(
        diff(&["flights", "two"], &["flights", "to", "Paris"]),
        vec![Keep, Revise("to".into()), Insert("Paris".into())]
    );
    assert_eq!(
        diff(
            &["open", "crow", "and", "search"],
            &["open", "Chrome", "and", "search"]
        ),
        vec![Keep, Revise("Chrome".into()), Keep, Keep]
    );
    assert_eq!(
        diff(
            &["open", "Chrome", "search"],
            &["open", "Chrome", "and", "search"]
        ),
        vec![Keep, Keep, Insert("and".into()), Keep]
    );
    assert_eq!(
        diff(
            &["search", "for", "flights", "to"],
            &["search", "for", "flights"]
        ),
        vec![Keep, Keep, Keep, Remove]
    );
    assert_eq!(
        diff(&["New", "York"], &["Newark"]),
        vec![Revise("Newark".into()), Remove]
    );
    assert_eq!(diff(&[], &[]), vec![]);
    assert_eq!(
        diff(&["go", "go"], &["go", "go", "go"]),
        vec![Keep, Keep, Insert("go".into())]
    );
}

// --- Words arriving ----------------------------------------------------------

#[test]
fn appended_words_pop_in_one_at_a_time_and_old_words_do_not_pop_again() {
    let mut rig = Rig::new();
    rig.update(0, "open", 0, Unaddressed, false);
    assert!(
        rig.visible(0).is_empty(),
        "the first word waits for the Pill to widen"
    );
    assert_eq!(rig.visible(80), words(&["open"]));
    let first = rig.frame(80).unwrap();
    assert!(Rig::word(&first, "open").scale < 0.7 && Rig::word(&first, "open").alpha < 0.05);
    let settled = rig.frame(700).unwrap();
    assert_eq!(Rig::word(&settled, "open").scale, 1.);
    assert_eq!(Rig::word(&settled, "open").alpha, 1.);
    rig.update(800, "open Chrome", 1, Unaddressed, false);
    let frame = rig.frame(800).unwrap();
    assert_eq!(Rig::word(&frame, "open").scale, 1., "no second pop");
    assert!(Rig::word(&frame, "Chrome").scale < 0.7);
    // The pop overshoots a little, then settles.
    let peak = (800..1400)
        .step_by(8)
        .map(|ms| Rig::word(&rig.frame(ms).unwrap(), "Chrome").scale)
        .fold(0f32, f32::max);
    assert!((1.02..1.06).contains(&peak), "{peak}");
    assert!(!rig.captions.animating(rig.at(1500)));
}

#[test]
fn a_batch_is_revealed_a_beat_apart_never_as_a_block() {
    let mut rig = Rig::new();
    rig.update(0, "open Chrome and search", 0, Addressed, false);
    let mut counts = Vec::new();
    for ms in (0..500).step_by(5) {
        counts.push(rig.visible(ms).len());
    }
    assert!(counts.windows(2).all(|w| w[1] <= w[0] + 1), "{counts:?}");
    assert_eq!(*counts.last().unwrap(), 4);
    // 80 ms for the label to clear, then 85 ms apart.
    let mut rig = Rig::new();
    rig.update(0, "open Chrome and search", 0, Addressed, false);
    assert_eq!(rig.visible(79).len(), 0);
    assert_eq!(rig.visible(80).len(), 1);
    assert_eq!(rig.visible(164).len(), 1);
    assert_eq!(rig.visible(165).len(), 2);
    assert_eq!(rig.visible(335).len(), 4);
    // The next update continues after the last reveal, not on top of it.
    rig.update(
        340,
        "open Chrome and search for flights",
        0,
        Addressed,
        false,
    );
    assert_eq!(rig.visible(340).len(), 4);
    assert_eq!(rig.visible(420).len(), 5);
    assert_eq!(rig.visible(505).len(), 5, "window of five: one in, one out");
    assert_eq!(
        rig.visible(505),
        words(&["Chrome", "and", "search", "for", "flights"])
    );
}

#[test]
fn a_huge_batch_skips_what_the_window_could_never_show() {
    let mut rig = Rig::new();
    rig.update(0, "a b c d e f g h", 0, Addressed, false);
    let mut seen = std::collections::BTreeSet::new();
    for ms in (0..600).step_by(4) {
        seen.extend(rig.visible(ms));
    }
    assert_eq!(seen, ["d", "e", "f", "g", "h"].map(String::from).into());
    // Five words in 0.34 s: 68 ms apart.
    let mut rig = Rig::new();
    rig.update(0, "a b c d e f g h", 0, Addressed, false);
    assert_eq!(rig.visible(80 + 4 * 68 - 1).len(), 4);
    assert_eq!(rig.visible(80 + 4 * 68), words(&["d", "e", "f", "g", "h"]));
}

#[test]
fn a_revised_tail_cross_fades_in_place_without_a_pop_or_a_jump() {
    let mut rig = Rig::new();
    rig.update(0, "search flights two", 1, Addressed, false);
    let before = rig.frame(900).unwrap();
    let two = Rig::word(&before, "two").clone();
    let flights_x = Rig::word(&before, "flights").x;
    rig.update(1000, "search flights to Paris", 2, Addressed, false);
    let frame = rig.frame(1110).unwrap();
    let to = Rig::word(&frame, "to");
    assert_eq!(to.id, two.id, "the same word, revised");
    assert_eq!(to.scale, 1.);
    let (old, fading) = to.previous.clone().unwrap();
    assert_eq!(old.trim_matches(['\u{200E}', '\u{200F}']), "two");
    assert!(fading > 0.2 && to.alpha > 0.2 && to.alpha < 0.95);
    assert_eq!(
        Rig::word(&frame, "flights").x,
        flights_x,
        "the row did not jump"
    );
    assert!(Rig::word(&frame, "to").x == two.x);
    let done = rig.frame(1300).unwrap();
    assert!(Rig::word(&done, "to").previous.is_none());
    assert_eq!(
        rig.visible(1300),
        words(&["search", "flights", "to", "Paris"])
    );
}

#[test]
fn an_earlier_word_changes_in_place_and_its_neighbours_make_room() {
    let mut rig = Rig::new();
    rig.update(0, "open crow and search", 0, Addressed, false);
    let before = rig.frame(1000).unwrap();
    let and_before = Rig::word(&before, "and").x;
    rig.update(1000, "open Chrome and search", 2, Addressed, false);
    // The later words make room gradually, never jumping in one frame...
    let mut last = and_before;
    for ms in (1000..1600).step_by(16) {
        let x = Rig::word(&rig.frame(ms).unwrap(), "and").x;
        assert!(x >= last && x - last < 4., "{last} -> {x}");
        last = x;
    }
    let after = rig.frame(2000).unwrap();
    let chrome = Rig::word(&after, "Chrome");
    assert_eq!(chrome.id, Rig::word(&before, "crow").id);
    // ...by 16 px: "Chrome" is two letters longer.
    assert_eq!(Rig::word(&after, "and").x, and_before + 16.);
}

#[test]
fn shrinking_text_drops_words_with_a_quick_fade_and_closes_the_gap() {
    let mut rig = Rig::new();
    rig.update(0, "search for flights to", 0, Addressed, false);
    rig.frame(1000);
    rig.update(1000, "search for flights", 0, Addressed, false);
    let frame = rig.frame(1060).unwrap();
    let to = Rig::word(&frame, "to");
    assert!(to.alpha < 1. && to.alpha > 0. && to.scale < 1.);
    assert_eq!(rig.visible(1060), words(&["search", "for", "flights"]));
    assert!(
        rig.frame(1300)
            .unwrap()
            .words
            .iter()
            .all(|w| w.text != "to")
    );
}

#[test]
fn punctuation_and_numbers_stay_with_their_words() {
    let mut rig = Rig::new();
    rig.update(0, "Call 911, then text 2026-12-22.", 0, Addressed, false);
    assert_eq!(
        rig.visible(1000),
        words(&["Call", "911,", "then", "text", "2026-12-22."])
    );
    let frame = rig.frame(1000).unwrap();
    let xs: Vec<f32> = ["Call", "911,", "then", "text", "2026-12-22."]
        .iter()
        .map(|w| Rig::word(&frame, w).x)
        .collect();
    assert!(xs.windows(2).all(|p| p[0] < p[1]), "left to right: {xs:?}");
    // A Latin word with trailing punctuation keeps it on the right.
    assert_eq!(
        shaping_text(&["Chrome,", "and"], 0, false),
        "\u{200E}Chrome,\u{200E}"
    );
    assert_eq!(shaping_text(&["911,"], 0, false), "911,");
}

#[test]
fn width_wins_over_the_word_count_and_a_lone_long_word_shows_its_end() {
    let mut rig = Rig::with_area(200.);
    rig.update(0, "internationalization configuration", 0, Addressed, false);
    // 160 + 4 + 104 px do not fit in 200: only the newest word shows.
    assert_eq!(rig.visible(1000), words(&["configuration"]));
    rig.update(
        1000,
        "a supercalifragilisticexpialidocious",
        0,
        Addressed,
        false,
    );
    let frame = rig.frame(2000).unwrap();
    let long = Rig::word(&frame, "supercalifragilisticexpialidocious");
    // Wider than the area: aligned to the end, the start overflows.
    assert_eq!(long.x, 200. - long.width);
    assert_eq!(rig.visible(2000).len(), 1);
    // Short words fill up to five.
    let mut rig = Rig::with_area(200.);
    rig.update(0, "a b c d e f g", 0, Addressed, false);
    assert_eq!(rig.visible(1000).len(), MAX_WORDS);
}

#[test]
fn an_empty_update_shows_nothing_and_an_emptied_caption_leaves() {
    let mut rig = Rig::new();
    rig.update(0, "", 0, Unaddressed, false);
    assert!(rig.frame(0).is_none() && !rig.captions.active());
    rig.update(10, "   ", 0, Unaddressed, true);
    assert!(rig.frame(10).is_none());
    rig.update(100, "hello there", 0, Unaddressed, false);
    assert_eq!(rig.visible(600).len(), 2);
    rig.update(600, "", 0, Unaddressed, false);
    assert!(rig.visible(600).is_empty());
    assert!(rig.frame(1000).is_some(), "waits a moment for new words");
    assert!(rig.frame(2000).is_none(), "then leaves");
}

#[test]
fn a_new_utterance_resets_the_row_and_the_wake_state() {
    let mut rig = Rig::new();
    rig.update(0, "Claude open Chrome", 3, Addressed, true);
    let held = rig.frame(500).unwrap();
    assert_eq!(held.tint, 1.);
    rig.update(900, "what time is it", 0, Unaddressed, false);
    let frame = rig.frame(900).unwrap();
    assert!(frame.ripple.is_none());
    // The old words fade out where they are; the new utterance starts fresh.
    let open = Rig::word(&frame, "open");
    assert!(open.alpha <= 1. && frame.words.iter().all(|w| w.text != "what"));
    assert_eq!(rig.visible(2000), words(&["what", "time", "is", "it"]));
    assert!(rig.frame(2000).unwrap().tint < 0.01);
    rig.update(2100, "what time is it Claude", 0, Addressed, false);
    assert_eq!(rig.frame(2100).unwrap().ripple, Some(0.));
}

#[test]
fn hebrew_starts_on_the_right_and_new_words_enter_on_the_left() {
    let mut rig = Rig::new();
    rig.update(0, "תפתח את", 0, Addressed, false);
    let frame = rig.frame(1000).unwrap();
    assert!(frame.rtl);
    let first = Rig::word(&frame, "תפתח");
    let second = Rig::word(&frame, "את");
    // Right-aligned: the first word touches the right edge of the area.
    assert_eq!(first.x + first.width, 320.);
    assert!(second.x + second.width <= first.x);
    rig.update(1000, "תפתח את כרום", 0, Addressed, false);
    let frame = rig.frame(2000).unwrap();
    let newest = Rig::word(&frame, "כרום");
    assert!(
        frame.words.iter().all(|w| w.x >= newest.x),
        "newest is leftmost"
    );
    assert_eq!(
        Rig::word(&frame, "תפתח").x + 32.,
        320.,
        "the start did not move"
    );
    // A full row rolls out to the right.
    rig.update(2000, "תפתח את כרום ותחפש טיסות לפריז", 0, Addressed, false);
    let mid = rig.frame(2250).unwrap();
    let rolling = Rig::word(&mid, "תפתח");
    assert!(rolling.x + rolling.width > 320. && rolling.alpha < 1.);
    assert!(
        rig.frame(3000)
            .unwrap()
            .words
            .iter()
            .all(|w| w.text != "תפתח")
    );
}

#[test]
fn mixed_hebrew_and_english_follow_the_bidirectional_order() {
    let tokens = ["Claude", "תפתח", "את", "Chrome", "ותחפש"];
    assert_eq!(visual_order(&tokens, true), vec![4, 3, 2, 1, 0]);
    let tokens = ["תפתח", "את", "Google", "Chrome"];
    assert_eq!(
        visual_order(&tokens, true),
        vec![2, 3, 1, 0],
        "Latin stays left to right"
    );
    let tokens = ["open", "שלום", "עולם", "now"];
    assert_eq!(visual_order(&tokens, false), vec![0, 2, 1, 3]);
    let tokens = ["פרק", "12", "עמוד"];
    assert_eq!(visual_order(&tokens, true), vec![2, 1, 0]);
    assert_eq!(
        visual_order(&tokens, false),
        vec![2, 1, 0],
        "numbers join Hebrew"
    );
    let tokens = ["page", "12", "now"];
    assert_eq!(visual_order(&tokens, false), vec![0, 1, 2]);
    assert_eq!(visual_order(&["Chrome", "12"], true), vec![0, 1]);
    // A dash between two Hebrew words is Hebrew; between scripts, the paragraph's.
    assert_eq!(visual_order(&["שלום", "—", "עולם"], false), vec![2, 1, 0]);
    assert_eq!(visual_order(&["hello", "—", "עולם"], false), vec![0, 1, 2]);
    // Trailing punctuation resolves as in the whole line.
    assert_eq!(shaping_text(&["כרום."], 0, true), "\u{200F}כרום.\u{200F}");
    assert_eq!(
        shaping_text(&["Hi", "שלום."], 1, false),
        "\u{200F}שלום.\u{200E}"
    );
    assert_eq!(
        shaping_text(&["Claude,", "תפתח"], 0, true),
        "\u{200E}Claude,\u{200F}"
    );
    assert_eq!(
        shaping_text(&["Google,", "Chrome"], 0, true),
        "\u{200E}Google,\u{200E}"
    );
    assert_eq!(
        shaping_text(&["\"שלום\""], 0, true),
        "\u{200F}\"שלום\"\u{200F}"
    );
}

#[test]
fn the_wake_word_then_hebrew_settles_right_to_left_and_stays() {
    let mut rig = Rig::new();
    rig.update(0, "Claude", 0, Addressed, false);
    assert!(!rig.frame(500).unwrap().rtl);
    rig.update(500, "Claude תפתח", 0, Addressed, false);
    assert!(!rig.frame(1000).unwrap().rtl, "a tie keeps the direction");
    rig.update(1000, "Claude תפתח את", 0, Addressed, false);
    let frame = rig.frame(1001).unwrap();
    assert!(frame.rtl);
    // Already visible words dissolve to their new places instead of sliding across.
    assert!(Rig::word(&frame, "Claude").ghost.is_some());
    rig.update(
        1500,
        "Claude תפתח את Google Chrome Safari Firefox",
        0,
        Addressed,
        false,
    );
    assert!(rig.frame(2500).unwrap().rtl, "locked after three words");
}

#[test]
fn the_final_caption_holds_without_redrawing_then_leaves() {
    let mut rig = Rig::new();
    rig.update(0, "open Chrome", 0, Addressed, false);
    rig.update(200, "open Chrome now", 3, Addressed, true);
    // The last word is revealed at 250 ms, a beat after the one before;
    // it holds 1.5 s from then.
    assert_eq!(rig.captions.next_event(), Some(rig.at(250)));
    rig.frame(900);
    assert_eq!(rig.captions.next_event(), Some(rig.at(250) + secs(HOLD)));
    assert!(
        !rig.captions.animating(rig.at(900)),
        "an idle hold requests no frames"
    );
    assert_eq!(rig.visible(1749).len(), 3);
    let leaving = rig.frame(1751).unwrap();
    assert!(rig.captions.visible_text().is_empty());
    assert!(leaving.words.iter().all(|w| w.alpha <= 1.));
    assert!(rig.captions.animating(rig.at(1800)));
    assert!(rig.frame(1900).unwrap().presence < 1.);
    assert!(rig.frame(2600).is_none(), "gone");
    assert!(!rig.captions.active() && !rig.captions.animating(rig.at(2600)));
}

#[test]
fn an_unaddressed_utterance_dims_and_fades_out_quietly() {
    let mut rig = Rig::new();
    rig.update(0, "so I told him", 0, Unaddressed, false);
    let frame = rig.frame(600).unwrap();
    assert_eq!((frame.tint, frame.ripple, frame.dim), (0., None, 1.));
    rig.update(600, "so I told him", 4, Unaddressed, true);
    let dimmed = rig.frame(1100).unwrap();
    assert!(dimmed.dim < 0.6);
    assert!(rig.visible(1150).len() == 4);
    assert!(rig.visible(1250).is_empty(), "leaves 0.6 s after the end");
    assert!(rig.frame(2000).is_none());
}

#[test]
fn armed_keeps_the_lit_caption_and_the_command_continues_the_row() {
    let mut rig = Rig::new();
    rig.update(0, "Claude", 1, Armed, true);
    let lit = rig.frame(400).unwrap();
    assert_eq!(lit.ripple.map(|p| p > 0.), Some(true));
    assert_eq!(rig.frame(600).unwrap().tint, 1.);
    let claude = Rig::word(&rig.frame(600).unwrap(), "Claude").id;
    assert_eq!(
        rig.visible(5000),
        words(&["Claude"]),
        "armed holds past 1.5 s"
    );
    assert!(!rig.captions.animating(rig.at(5000)));
    rig.update(5000, "open", 0, Armed, false);
    let frame = rig.frame(5000).unwrap();
    assert_eq!(Rig::word(&frame, "Claude").id, claude);
    assert!(frame.ripple.is_none() && frame.tint == 1.);
    assert_eq!(rig.visible(5500), words(&["Claude", "open"]));
    rig.update(5500, "open Chrome", 2, Addressed, true);
    assert_eq!(rig.visible(6000), words(&["Claude", "open", "Chrome"]));
    // Without a command the armed look ends with the wake window.
    let mut rig = Rig::new();
    rig.update(0, "Claude", 1, Armed, true);
    assert!(rig.frame(8000).is_some());
    assert!(rig.frame(9000).is_none());
}

#[test]
fn the_wake_word_lights_the_caption_once_with_a_ripple() {
    let mut rig = Rig::new();
    rig.update(0, "hey", 0, Unaddressed, false);
    assert_eq!(rig.frame(300).unwrap().tint, 0.);
    rig.update(300, "hey Claude", 1, Addressed, false);
    let frame = rig.frame(300).unwrap();
    assert_eq!(frame.ripple, Some(0.));
    assert_eq!(frame.tint, 0.);
    assert!(rig.frame(450).unwrap().tint > 0.3);
    assert_eq!(rig.frame(700).unwrap().tint, 1.);
    assert!(rig.frame(1100).unwrap().ripple.is_none());
    rig.update(1100, "hey Claude open", 2, Addressed, false);
    assert!(
        rig.frame(1100).unwrap().ripple.is_none(),
        "one ripple per utterance"
    );
}

#[test]
fn tentative_words_are_lighter_until_confirmed() {
    let mut rig = Rig::new();
    rig.update(0, "open the", 1, Addressed, false);
    let frame = rig.frame(600).unwrap();
    assert_eq!(Rig::word(&frame, "open").ink, 1.);
    assert_eq!(Rig::word(&frame, "the").ink, 0.);
    rig.update(600, "open the door", 2, Addressed, false);
    let soon = rig.frame(700).unwrap();
    let the = Rig::word(&soon, "the").ink;
    assert!(the > 0. && the < 1., "confirmation fades in: {the}");
    assert_eq!(Rig::word(&rig.frame(1200).unwrap(), "the").ink, 1.);
    rig.update(1200, "open the door", 0, Addressed, true);
    assert_eq!(Rig::word(&rig.frame(1700).unwrap(), "door").ink, 1.);
}

#[test]
fn rolling_words_never_overlap_and_the_oldest_slides_out_at_the_start() {
    let mut rig = Rig::new();
    rig.update(0, "one two three four five", 5, Addressed, false);
    rig.frame(1000);
    rig.update(
        1000,
        "one two three four five sixty seventy",
        7,
        Addressed,
        false,
    );
    for ms in (1000..1800).step_by(8) {
        let frame = rig.frame(ms).unwrap();
        if ms == 1104 {
            let one = Rig::word(&frame, "one");
            assert!(
                one.x < 0. && one.alpha < 1.,
                "slides out past the start, fading"
            );
        }
        let mut row: Vec<&WordFrame> = frame.words.iter().filter(|w| w.alpha > 0.02).collect();
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
        for pair in row.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            // Scaled around the centre: the right edge of a grows by half the excess.
            let right = a.x + a.width * (1. + (a.scale - 1.) / 2.);
            let left = b.x + b.width * (1. - b.scale) / 2.;
            assert!(
                right <= left + 0.5,
                "{ms} ms: {:?} overlaps {:?}",
                a.text,
                b.text
            );
        }
    }
    assert_eq!(
        rig.visible(2000),
        words(&["three", "four", "five", "sixty", "seventy"])
    );
    assert!(!rig.captions.animating(rig.at(2000)));
}

#[test]
fn reduce_motion_fades_instead_of_scaling_and_sliding() {
    let mut rig = Rig::new();
    rig.captions.reduce_motion = true;
    rig.update(0, "one two three four five", 5, Addressed, false);
    for ms in (0..800).step_by(10) {
        let frame = rig.frame(ms).unwrap();
        assert!(frame.reduce_motion);
        assert!(frame.words.iter().all(|w| w.scale == 1.));
    }
    rig.update(1000, "one two three four five six", 6, Addressed, false);
    let frame = rig.frame(1100).unwrap();
    let two = Rig::word(&frame, "two");
    // Moved by dissolving: a ghost at the old place, the word at the new one.
    let (old, ghost) = two.ghost.unwrap();
    assert!(old > two.x && ghost > 0. && two.alpha < 1.);
    let one = Rig::word(&frame, "one");
    assert_eq!(one.x, 0., "the leaving word fades where it is");
    rig.update(1500, "one two three four five six", 6, Addressed, true);
    // On leaving the width keeps still while the words fade, then steps.
    assert_eq!(rig.frame(3000 + 150).unwrap().width, 1.);
    assert_eq!(rig.frame(3000 + 210).unwrap().width, 0.);
}

#[test]
fn the_legacy_retraction_ends_the_utterance_with_a_hold() {
    let mut rig = Rig::new();
    rig.update(0, "open the calendar", usize::MAX, Addressed, false);
    rig.captions.end(rig.at(100), &mut measure);
    assert!(rig.captions.is_final);
    assert_eq!(rig.visible(1500).len(), 3);
    assert!(rig.visible(2000).is_empty());
    // Ending again, or with nothing on screen, does nothing.
    rig.captions.end(rig.at(2100), &mut measure);
    assert!(rig.frame(3000).is_none());
}

#[test]
fn clear_leaves_gracefully_and_reset_is_immediate() {
    let mut rig = Rig::new();
    rig.update(0, "open Chrome", 0, Addressed, false);
    rig.frame(500);
    rig.captions.clear(rig.at(500), &mut measure);
    // The words fade first; the label returns once they are mostly gone.
    let frame = rig.frame(550).unwrap();
    assert!(frame.presence == 1. && frame.words.iter().all(|w| w.alpha < 1.));
    let frame = rig.frame(700).unwrap();
    assert!(frame.presence < 1. && frame.words.iter().all(|w| w.alpha < 0.05));
    assert!(rig.frame(1400).is_none());
    rig.update(1500, "again", 0, Addressed, false);
    rig.captions.reset();
    assert!(rig.frame(1500).is_none() && !rig.captions.active());
}

#[test]
fn the_pill_widens_once_and_holds_its_width_while_words_change() {
    let mut rig = Rig::new();
    rig.update(0, "one", 0, Addressed, false);
    let widths: Vec<f32> = (0..600)
        .step_by(16)
        .map(|ms| rig.frame(ms).unwrap().width)
        .collect();
    assert!(widths.windows(2).all(|w| w[1] >= w[0]), "{widths:?}");
    assert_eq!(*widths.last().unwrap(), 1.);
    for (ms, text) in [
        (600, "one two"),
        (900, "one two three"),
        (1200, "one too"),
        (1500, "one"),
    ] {
        rig.update(ms, text, 0, Addressed, false);
        for t in (ms..ms + 300).step_by(16) {
            assert_eq!(rig.frame(t).unwrap().width, 1.);
        }
    }
}

#[test]
fn springs_retarget_without_losing_velocity() {
    let start = Instant::now();
    let mut s = Spring::rest(0., start, 0.3);
    s.retarget(100., start);
    let mid = start + Duration::from_millis(80);
    let (x, v) = s.state(mid);
    s.retarget(50., mid);
    let (x2, v2) = s.state(mid);
    assert!((x - x2).abs() < 1e-3 && (v - v2).abs() < 1e-2);
    assert!(s.settled(start + Duration::from_secs(2), 0.05));
    assert_eq!(s.value(start + Duration::from_secs(2), 0.05), 50.);
    assert_eq!(pop_scale(0.), POP_FROM);
    assert_eq!(pop_scale(POP_SETTLE), 1.);
}

/// No two visible words overlap at any frame between `from` and `to`.
fn assert_no_overlap(rig: &mut Rig, from: u64, to: u64) {
    for ms in (from..to).step_by(4) {
        let frame = rig.frame(ms).unwrap();
        let mut row: Vec<&WordFrame> = frame.words.iter().filter(|w| w.alpha > 0.04).collect();
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
        for pair in row.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let right = a.x + a.width * (1. + (a.scale - 1.) / 2.);
            let left = b.x + b.width * (1. - b.scale) / 2.;
            assert!(
                right <= left + 1.,
                "{ms} ms: {:?} overlaps {:?}",
                a.text,
                b.text
            );
        }
    }
}

#[test]
fn a_word_inserted_mid_row_waits_for_its_neighbours_to_make_room() {
    let mut rig = Rig::new();
    rig.update(0, "open Chrome search", 3, Addressed, false);
    rig.frame(1000);
    rig.update(1000, "open Chrome and search", 4, Addressed, false);
    assert_no_overlap(&mut rig, 1000, 1800);
    assert_eq!(
        rig.visible(1800),
        words(&["open", "Chrome", "and", "search"])
    );
    // A Latin island growing inside a Hebrew line.
    let mut rig = Rig::new();
    rig.update(0, "תפתח את Google", 3, Addressed, false);
    rig.frame(1000);
    rig.update(1000, "תפתח את Google Chrome", 4, Addressed, false);
    assert_no_overlap(&mut rig, 1000, 1800);
    let frame = rig.frame(1800).unwrap();
    assert!(Rig::word(&frame, "Google").x < Rig::word(&frame, "Chrome").x);
}
