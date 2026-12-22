//! Which option a spoken answer meant, for Hebrew, English or both.
//!
//! An answer names an option by its letter ("B", "bee", "option B", Hebrew
//! "בי", or the Hebrew letter "ב" for the second), by its place ("the second
//! one", "number 2", "השנייה", "אפשרות שלישית", "the last one"), or by its
//! own words ("Opus", "the personal account", "העבודה"). Speech recognition
//! mishears single letters ("see" for C, "eight" for A); those count, but a
//! weak reading never beats a clear one and never opens a prompt without the
//! wake word. When two options fit equally the answer is ambiguous and the
//! caller asks again instead of guessing.
//!
//! Safety: [`wake_free_answer`] is the gate for speech without "Claude":
//! a short utterance (four words at most once fillers are gone) that names
//! exactly one option clearly. Anything longer, weaker or unclear is left to
//! the normal wake-word path, where [`match_answer`] decides whether the
//! command is an answer or free text.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    Letter,
    Ordinal,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Match {
    Option {
        index: usize,
        kind: MatchKind,
        /// No misheard letter and no partial text was needed.
        clear: bool,
    },
    /// These options fit equally well. Do not guess.
    Ambiguous(Vec<usize>),
    None,
}

/// Words that carry no choice. "one" is handled separately: "the second
/// one" is a pronoun, "option one" a number.
const FILLERS: &[&str] = &[
    // English
    "claude",
    "option",
    "options",
    "choice",
    "answer",
    "letter",
    "number",
    "no",
    "num",
    "the",
    "an",
    "go",
    "with",
    "lets",
    "let",
    "us",
    "i",
    "ill",
    "id",
    "choose",
    "chose",
    "pick",
    "select",
    "take",
    "want",
    "would",
    "like",
    "please",
    "its",
    "it",
    "is",
    "that",
    "this",
    "do",
    "use",
    "say",
    "ok",
    "okay",
    "yes",
    "yeah",
    "um",
    "uh",
    "umm",
    "hmm",
    "er",
    "well",
    "so",
    "and",
    "then",
    "me",
    "my",
    "just",
    "think",
    "guess",
    "maybe",
    "of",
    "course",
    "sure",
    "thanks",
    "thank",
    "you",
    "will",
    "be",
    "one's",
    // Hebrew (final letters already normalised)
    "קלוד",
    "אפשרות",
    "תשובה",
    "מספר",
    "בחר",
    "בחרתי",
    "בחרי",
    "תבחר",
    "תבחרי",
    "נבחר",
    "אני",
    "רוצה",
    "את",
    "זה",
    "זו",
    "זאת",
    "בבקשה",
    "יאללה",
    "טוב",
    "אוקיי",
    "אוקי",
    "כנ",
    "של",
    "לי",
    "על",
    "עמ",
    "נלכ",
    "בוא",
    "בואו",
    "אז",
    "אממ",
    "אמ",
    "אה",
    "אהה",
    "נו",
    "תודה",
    "פשוט",
    "חושב",
    "חושבת",
    "אולי",
    "ניקח",
    "קח",
    "קחי",
    "לכ",
    "עמ",
];

/// Hebrew one-letter prefixes: and, the, in, to, that, from, as.
const PREFIXES: &[char] = &['ו', 'ה', 'ב', 'ל', 'ש', 'מ', 'כ'];

fn final_to_regular(c: char) -> char {
    match c {
        'ך' => 'כ',
        'ם' => 'מ',
        'ן' => 'נ',
        'ף' => 'פ',
        'ץ' => 'צ',
        c => c,
    }
}

fn niqqud(c: char) -> bool {
    ('\u{0591}'..='\u{05C7}').contains(&c) && c != '\u{05BE}'
}

/// Lower case, no points under Hebrew letters, regular forms of final
/// letters, punctuation as spaces (a geresh or apostrophe inside a word is
/// dropped, so "let's" is "lets").
pub fn normalize(text: &str) -> Vec<String> {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if niqqud(c) || matches!(c, '\'' | '’' | '׳' | '״' | '"') {
            continue;
        }
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase().map(final_to_regular));
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().map(str::to_owned).collect()
}

fn hebrew(word: &str) -> bool {
    word.chars()
        .next()
        .is_some_and(|c| ('\u{05D0}'..='\u{05EA}').contains(&c))
}

/// The word and its forms without one or two Hebrew prefixes.
fn forms(word: &str) -> Vec<String> {
    let mut forms = vec![word.to_owned()];
    if hebrew(word) {
        let mut rest = word;
        for _ in 0..2 {
            let mut chars = rest.chars();
            match chars.next() {
                Some(c) if PREFIXES.contains(&c) && chars.as_str().chars().count() >= 2 => {
                    rest = chars.as_str();
                    forms.push(rest.to_owned());
                }
                _ => break,
            }
        }
    }
    forms
}

fn filler(word: &str) -> bool {
    forms(word).iter().any(|f| FILLERS.contains(&f.as_str()))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    Index(usize),
    Last,
}

/// A word that names an option by letter or place, with how sure it is.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Reading {
    kind: MatchKind,
    places: Vec<Place>,
    clear: bool,
}

fn letter(word: &str) -> Option<(Vec<usize>, bool)> {
    Some(match word {
        "a" | "ayy" | "איי" | "א" | "אלפ" => (vec![0], true),
        "b" | "bee" | "bea" | "בי" | "ב" | "בית" => (vec![1], true),
        "c" | "see" | "sea" | "cee" | "סי" | "ג" | "גימל" => (vec![2], true),
        "d" | "dee" | "די" | "ד" | "דלת" => (vec![3], true),
        "e" | "ה" => (vec![4], true),
        "f" | "eff" | "אפ" | "ו" | "ואו" | "וו" => (vec![5], true),
        // Mishearings: count only when nothing clearer was said.
        "ay" | "aye" | "eh" | "ei" | "eight" | "hay" => (vec![0], false),
        "be" | "bi" | "vee" | "v" | "pee" | "p" => (vec![1], false),
        "si" | "she" | "ce" | "sie" | "z" | "zee" => (vec![2], false),
        "de" | "di" | "tee" | "t" => (vec![3], false),
        "ee" | "ii" | "he" => (vec![4], false),
        "ef" | "if" | "af" => (vec![5], false),
        // Hebrew "אי" is how both A and E are often written down.
        "אי" => (vec![0, 4], false),
        _ => return None,
    })
}

fn ordinal(word: &str) -> Option<(Place, bool)> {
    use Place::*;
    Some(match word {
        "1" | "one" | "first" | "1st" | "אחת" | "אחד" | "ראשונ" | "ראשונה" => {
            (Index(0), true)
        }
        "2" | "two" | "second" | "2nd" | "שתיימ" | "שתימ" | "שניימ" | "שנימ" | "שני" | "שנייה"
        | "שניה" | "שתי" => (Index(1), true),
        "3" | "three" | "third" | "3rd" | "שלוש" | "שלושה" | "שלישי" | "שלישית" => {
            (Index(2), true)
        }
        "4" | "four" | "fourth" | "4th" | "ארבע" | "ארבעה" | "רביעי" | "רביעית" => {
            (Index(3), true)
        }
        "5" | "five" | "fifth" | "5th" | "חמש" | "חמישה" | "חמישי" | "חמישית" => {
            (Index(4), true)
        }
        "6" | "six" | "sixth" | "6th" | "שש" | "שישה" | "שישי" | "שישית" => {
            (Index(5), true)
        }
        "last" | "final" | "אחרונ" | "אחרונה" => (Last, true),
        "won" | "to" | "too" | "tree" | "free" | "for" | "fore" | "sex" => (
            match word {
                "won" => Index(0),
                "to" | "too" => Index(1),
                "tree" | "free" => Index(2),
                "for" | "fore" => Index(3),
                _ => Index(5),
            },
            false,
        ),
        _ => return None,
    })
}

/// Number words as digits, so "five" can match an option that says "5".
fn as_digits(word: &str) -> Option<&'static str> {
    const EN: [&str; 21] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
    ];
    const DIGITS: [&str; 21] = [
        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
        "17", "18", "19", "20",
    ];
    const HE: [(&str, usize); 12] = [
        ("אפס", 0),
        ("אחת", 1),
        ("אחד", 1),
        ("שתיימ", 2),
        ("שניימ", 2),
        ("שלוש", 3),
        ("ארבע", 4),
        ("חמש", 5),
        ("שש", 6),
        ("שבע", 7),
        ("שמונה", 8),
        ("עשר", 10),
    ];
    if let Some(i) = EN.iter().position(|w| *w == word) {
        return Some(DIGITS[i]);
    }
    HE.iter().find(|(w, _)| *w == word).map(|(_, n)| DIGITS[*n])
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut prev = row[0];
        row[0] = i;
        for j in 1..=b.len() {
            let cur = row[j];
            row[j] = (row[j] + 1)
                .min(row[j - 1] + 1)
                .min(prev + usize::from(a[i - 1] != b[j - 1]));
            prev = cur;
        }
    }
    row[b.len()]
}

/// Two words that a recogniser could have swapped: equal up to Hebrew
/// prefixes, or a letter or two apart in a long word.
fn similar(a: &str, b: &str) -> bool {
    let (fa, fb) = (forms(a), forms(b));
    if fa.iter().any(|x| fb.contains(x)) {
        return true;
    }
    let n = a.chars().count().min(b.chars().count());
    let allowed = match n {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    };
    allowed > 0 && edit_distance(a, b) <= allowed
}

/// How well the spoken words name one option's text, 0 to 1, and whether
/// the naming was literal. Partial names count only in short utterances, so
/// a long command that happens to share a word with an option is no answer.
fn text_score(spoken: &[String], option: &[String], others: &[Vec<String>]) -> (f32, bool) {
    let content: Vec<&String> = option.iter().filter(|w| !filler(w)).collect();
    let said: Vec<&String> = spoken
        .iter()
        .filter(|w| !filler(w) && w.as_str() != "one")
        .collect();
    if content.is_empty() || said.is_empty() {
        return (0., false);
    }
    let same = |a: &str, b: &str| forms(a).iter().any(|f| forms(b).contains(f));
    if content.len() == said.len() && content.iter().zip(&said).all(|(a, b)| same(a, b)) {
        return (1., true);
    }
    let extra = said
        .iter()
        .filter(|s| !content.iter().any(|w| similar(s, w)))
        .count();
    // Every word of the option was said, with a few more.
    if content.iter().all(|w| said.iter().any(|s| similar(s, w))) {
        let literal = content.iter().all(|w| said.iter().any(|s| same(s, w)));
        return if extra <= 3 {
            (0.9, literal)
        } else {
            (0., false)
        };
    }
    // Some words no other option shares.
    let distinctive: Vec<&&String> = content
        .iter()
        .filter(|w| !others.iter().any(|o| o.iter().any(|x| similar(x, w))))
        .collect();
    let hit = distinctive
        .iter()
        .filter(|w| said.iter().any(|s| similar(s, w)))
        .count();
    if hit > 0 && extra <= 2 {
        // Nothing but words only this option has, heard exactly ("April"
        // for "April, Globex"): as clear as the whole option.
        let only_this = extra == 0
            && said
                .iter()
                .all(|s| distinctive.iter().any(|w| same(s, w)));
        return (0.5 + 0.4 * hit as f32 / distinctive.len() as f32, only_this);
    }
    (0., false)
}

/// Options most of whose words were said, with little else: an answer that
/// names what several options share, like "save as" for "Save as PDF" and
/// "Save as Word".
fn partly_named(spoken: &[String], options: &[Vec<String>]) -> Vec<usize> {
    let said: Vec<&String> = spoken.iter().filter(|w| !filler(w)).collect();
    options
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            let content: Vec<&String> = o.iter().filter(|w| !filler(w)).collect();
            let covered = content
                .iter()
                .filter(|w| said.iter().any(|s| similar(s, w)))
                .count();
            let extra = said
                .iter()
                .filter(|s| !content.iter().any(|w| similar(s, w)))
                .count();
            !content.is_empty() && covered * 2 >= content.len() && extra <= 1
        })
        .map(|(i, _)| i)
        .collect()
}

fn places(readings: &[Reading], n: usize) -> Vec<Vec<usize>> {
    readings
        .iter()
        .map(|r| {
            let mut v: Vec<usize> = r
                .places
                .iter()
                .filter_map(|p| match *p {
                    Place::Index(i) if i < n => Some(i),
                    Place::Last if n > 0 => Some(n - 1),
                    _ => None,
                })
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        })
        .filter(|v| !v.is_empty())
        .collect()
}

/// Decide which option `transcript` names, if any. See the module comment.
pub fn match_answer(options: &[String], transcript: &str) -> Match {
    let n = options.len();
    if n == 0 {
        return Match::None;
    }
    let spoken = normalize(transcript);
    let opts: Vec<Vec<String>> = options.iter().map(|o| normalize(o)).collect();
    // Numbers an option spells out literally belong to its text.
    let literal = |word: &str| {
        let digits = as_digits(word).unwrap_or(word);
        opts.iter()
            .enumerate()
            .filter(|(_, o)| o.iter().any(|w| w == digits))
            .map(|(i, _)| i)
            .collect::<Vec<_>>()
    };
    let core: Vec<&String> = spoken.iter().filter(|w| !filler(w)).collect();
    let mut readings: Vec<Reading> = Vec::new();
    let mut literal_hits: Vec<usize> = Vec::new();
    let mut leftovers = 0usize;
    for (position, word) in spoken.iter().enumerate() {
        if filler(word) {
            continue;
        }
        // "the second one", "the PDF one": a pronoun. "option one", or
        // "one" alone: a number.
        if word.as_str() == "one" {
            let before = position.checked_sub(1).map(|p| spoken[p].as_str());
            let numbered = core.len() == 1
                || matches!(
                    before,
                    Some("option" | "number" | "no" | "num" | "choice" | "answer")
                );
            if !numbered {
                continue;
            }
        }
        let lit = literal(word);
        if !lit.is_empty()
            && (as_digits(word).is_some() || word.chars().all(|c| c.is_ascii_digit()))
        {
            literal_hits.extend(lit);
            continue;
        }
        let mut found = false;
        for form in forms(word) {
            if let Some((letters, clear)) = letter(&form) {
                readings.push(Reading {
                    kind: MatchKind::Letter,
                    places: letters.into_iter().map(Place::Index).collect(),
                    clear,
                });
                found = true;
                break;
            }
            if let Some((place, clear)) = ordinal(&form) {
                readings.push(Reading {
                    kind: MatchKind::Ordinal,
                    places: vec![place],
                    clear,
                });
                found = true;
                break;
            }
        }
        if !found {
            leftovers += 1;
        }
    }
    // Text: how well the words name each option.
    let scores: Vec<(f32, bool)> = opts
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let others: Vec<Vec<String>> = opts
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, o)| o.clone())
                .collect();
            let (mut score, mut clear) = text_score(&spoken, o, &others);
            if literal_hits.contains(&i) {
                score = score.max(0.95);
                clear = true;
            }
            (score, clear)
        })
        .collect();
    let best_text = scores.iter().cloned().fold(0f32, |m, (s, _)| m.max(s));
    let text_leaders: Vec<usize> = (0..n)
        .filter(|&i| best_text > 0. && scores[i].0 >= best_text - 0.05)
        .collect();
    // Letters and places. Clear words win over misheard ones.
    let clear: Vec<Reading> = readings.iter().filter(|r| r.clear).cloned().collect();
    let chosen_readings = if clear.is_empty() {
        readings.clone()
    } else {
        clear
    };
    let sets = places(&chosen_readings, n);
    let short = leftovers <= 1 && core.len() <= 3;
    if !sets.is_empty() && short {
        let mut agreed: Vec<usize> = sets[0].clone();
        for set in &sets[1..] {
            agreed.retain(|i| set.contains(i));
        }
        let all: Vec<usize> = {
            let mut v: Vec<usize> = sets.iter().flatten().copied().collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        if agreed.len() == 1 {
            let index = agreed[0];
            // Text naming a different option just as clearly: refuse.
            if best_text >= 0.9 && !text_leaders.contains(&index) {
                let mut both = text_leaders.clone();
                both.push(index);
                both.sort_unstable();
                both.dedup();
                return Match::Ambiguous(both);
            }
            let reading = chosen_readings
                .iter()
                .find(|r| {
                    places(std::slice::from_ref(r), n)
                        .first()
                        .is_some_and(|s| s.contains(&index))
                })
                .unwrap();
            return Match::Option {
                index,
                kind: reading.kind,
                clear: reading.clear,
            };
        }
        return Match::Ambiguous(all);
    }
    if best_text < 0.5 {
        let partly = partly_named(&spoken, &opts);
        if partly.len() >= 2 {
            return Match::Ambiguous(partly);
        }
    }
    if best_text >= 0.5 {
        if text_leaders.len() == 1 {
            let index = text_leaders[0];
            return Match::Option {
                index,
                kind: MatchKind::Text,
                clear: scores[index].1,
            };
        }
        return Match::Ambiguous(text_leaders);
    }
    Match::None
}

/// The gate for an answer without the wake word while a prompt is open:
/// four words at most once fillers are gone, naming exactly one option by a
/// clear letter, place, or the option's own words.
pub fn wake_free_answer(options: &[String], transcript: &str) -> Option<usize> {
    let words = normalize(transcript);
    let core = words.iter().filter(|w| !filler(w)).count();
    if words.is_empty() || core == 0 || core > 4 || words.len() > 8 {
        return None;
    }
    match match_answer(options, transcript) {
        Match::Option {
            index, clear: true, ..
        } => Some(index),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn pick(options: &[String], said: &str) -> Option<usize> {
        match match_answer(options, said) {
            Match::Option { index, .. } => Some(index),
            _ => None,
        }
    }

    #[test]
    fn letters_in_english_and_hebrew() {
        let o = opts(&["Haiku", "Sonnet", "Opus"]);
        for (said, want) in [
            ("A", 0),
            ("b", 1),
            ("C.", 2),
            ("option B", 1),
            ("Claude, option C please", 2),
            ("bee", 1),
            ("see", 2),
            ("let's go with A", 0),
            ("I choose C", 2),
            ("איי", 0),
            ("בי", 1),
            ("סי", 2),
            ("אפשרות בי", 1),
            ("א", 0),
            ("ב", 1),
            ("ג", 2),
            ("אפשרות ג", 2),
        ] {
            assert_eq!(pick(&o, said), Some(want), "{said:?}");
        }
    }

    #[test]
    fn ordinals_and_numbers_in_both_languages() {
        let o = opts(&["Work", "Personal", "Both", "Neither"]);
        for (said, want) in [
            ("the first one", 0),
            ("second", 1),
            ("the second one", 1),
            ("number 3", 2),
            ("option three", 2),
            ("3", 2),
            ("the last one", 3),
            ("fourth", 3),
            ("הראשונה", 0),
            ("האפשרות השנייה", 1),
            ("אפשרות שלישית", 2),
            ("שלוש", 2),
            ("השלישי", 2),
            ("האחרונה", 3),
            ("אפשרות מספר שתיים", 1),
        ] {
            assert_eq!(pick(&o, said), Some(want), "{said:?}");
        }
    }

    #[test]
    fn option_words_or_a_distinctive_part() {
        let o = opts(&["Save as PDF", "Save as Word document", "Print it"]);
        assert_eq!(pick(&o, "PDF"), Some(0));
        assert_eq!(pick(&o, "the word one"), Some(1));
        assert_eq!(pick(&o, "word document please"), Some(1));
        assert_eq!(pick(&o, "print"), Some(2));
        let he = opts(&["חשבון עבודה", "חשבון אישי"]);
        assert_eq!(pick(&he, "העבודה"), Some(0));
        assert_eq!(pick(&he, "האישי"), Some(1));
        assert_eq!(pick(&he, "חשבון אישי"), Some(1));
        let mixed = opts(&["Chrome", "Safari", "פיירפוקס"]);
        assert_eq!(
            pick(&mixed, "בספארי"),
            None,
            "a transliteration is not a match"
        );
        assert_eq!(pick(&mixed, "Safari"), Some(1));
        assert_eq!(pick(&mixed, "פיירפוקס"), Some(2));
        // A recogniser's spelling slip in a long word still lands.
        assert_eq!(
            pick(&opts(&["Downloads", "Documents"]), "documets"),
            Some(1)
        );
    }

    #[test]
    fn numbers_an_option_spells_out_mean_that_option() {
        let o = opts(&["5 minutes", "10 minutes", "15 minutes"]);
        assert_eq!(pick(&o, "five"), Some(0));
        assert_eq!(pick(&o, "ten minutes"), Some(1));
        assert_eq!(pick(&o, "15"), Some(2));
        assert_eq!(pick(&o, "the second one"), Some(1));
        assert_eq!(pick(&o, "C"), Some(2));
    }

    #[test]
    fn misheard_letters_count_when_nothing_clearer_was_said() {
        let three = opts(&["Red", "Green", "Blue"]);
        assert_eq!(pick(&three, "eight"), Some(0));
        assert_eq!(pick(&three, "she"), Some(2));
        assert_eq!(pick(&three, "אי"), Some(0), "only A exists of A and E");
        let five = opts(&["1", "2", "3", "4", "5"]);
        assert_eq!(match_answer(&five, "אי"), Match::Ambiguous(vec![0, 4]));
        // A clear letter beats a misheard one in the same breath.
        assert_eq!(pick(&three, "eh B"), Some(1));
        assert!(matches!(
            match_answer(&three, "eight"),
            Match::Option { clear: false, .. }
        ));
    }

    #[test]
    fn two_equal_fits_are_refused() {
        let o = opts(&["Save as PDF", "Save as Word"]);
        assert_eq!(match_answer(&o, "save as"), Match::Ambiguous(vec![0, 1]));
        let o = opts(&["Haiku", "Sonnet", "Opus"]);
        assert_eq!(match_answer(&o, "B or C"), Match::Ambiguous(vec![1, 2]));
        assert_eq!(
            match_answer(&o, "the second, no, the third"),
            Match::Ambiguous(vec![1, 2])
        );
        assert_eq!(match_answer(&o, "D"), Match::None, "no fourth option");
        // A letter and an option's own words that disagree.
        let tricky = opts(&["Option B is fine", "Go back"]);
        assert!(matches!(
            match_answer(&tricky, "B"),
            Match::Option { .. } | Match::Ambiguous(_)
        ));
    }

    #[test]
    fn unrelated_speech_is_not_an_answer() {
        let o = opts(&["Work", "Personal"]);
        assert_eq!(
            match_answer(&o, "open safari and search for flights"),
            Match::None
        );
        assert_eq!(match_answer(&o, "פתח את הדפדפן"), Match::None);
        assert_eq!(match_answer(&o, ""), Match::None);
    }

    #[test]
    fn without_the_wake_word_only_short_clear_answers_pass() {
        let o = opts(&["Haiku", "Sonnet", "Opus"]);
        assert_eq!(wake_free_answer(&o, "B"), Some(1));
        assert_eq!(wake_free_answer(&o, "the second one"), Some(1));
        assert_eq!(wake_free_answer(&o, "Opus"), Some(2));
        assert_eq!(wake_free_answer(&o, "אפשרות שלישית"), Some(2));
        assert_eq!(wake_free_answer(&o, "בי"), Some(1));
        // A word only one option has, said alone.
        let invoices = opts(&["March, Acme", "April, Globex"]);
        assert_eq!(wake_free_answer(&invoices, "April."), Some(1));
        assert_eq!(wake_free_answer(&invoices, "Globex"), Some(1));
        assert_eq!(wake_free_answer(&invoices, "the April one"), Some(1));
        assert_eq!(wake_free_answer(&invoices, "April was busy"), None);
        assert_eq!(wake_free_answer(&invoices, "March or April"), None);
        assert_eq!(wake_free_answer(&invoices, "Aprl"), None, "only exact words");
        // Misheard letters, long sentences and words around a name wait for "Claude".
        assert_eq!(wake_free_answer(&o, "eight"), None);
        assert_eq!(
            wake_free_answer(
                &o,
                "I think we should probably go with opus because it is smarter"
            ),
            None
        );
        assert_eq!(wake_free_answer(&o, "open safari"), None);
        assert_eq!(wake_free_answer(&o, "B or C"), None);
        assert_eq!(wake_free_answer(&o, ""), None);
    }

    #[test]
    fn normalize_handles_points_final_letters_and_punctuation() {
        assert_eq!(normalize("שָׁלוֹם, עוֹלָם!"), vec!["שלומ", "עולמ"]);
        assert_eq!(normalize("Let's go: B."), vec!["lets", "go", "b"]);
        assert_eq!(forms("והשלישית"), vec!["והשלישית", "השלישית", "שלישית"]);
        assert_eq!(forms("ב"), vec!["ב"], "a lone letter is never a prefix");
    }
}
