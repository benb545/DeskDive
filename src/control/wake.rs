//! Wake words at the start of a transcript.
//!
//! A configured wake word matches as written. Fork: the name in it also
//! matches the spellings a recognizer produces for the same sound, such as
//! "Cloud", "Clod" or "Clawed" for "Claude", "כלוד" or "קלאוד" for "קלוד", and
//! "לוד" when the microphone clipped the first consonant. Only the first word
//! (after an optional greeting) can be the name, so "I told Claude about it",
//! "Claudette" or "Cloudy weather" are not addressed.
use super::ControlConfig;

/// The command after the wake word, or `None` when the transcript does not
/// start with one. Without wake words every transcript is addressed.
pub fn addressed<'a>(config: &ControlConfig, text: &'a str) -> Option<&'a str> {
    if !config.wake_enabled {
        return Some(text);
    }
    let text = text.trim_start();
    let separator = |c: char| c.is_whitespace() || ",:，：!！.。?？".contains(c);
    config
        .wake_words
        .iter()
        .map(|w| w.trim())
        .filter(|w| !w.is_empty())
        .filter_map(|word| {
            let exact = text.get(..word.len()).and_then(|prefix| {
                let rest = &text[word.len()..];
                (prefix.eq_ignore_ascii_case(word)
                    && (!word.is_ascii() || rest.starts_with(separator) || rest.is_empty()))
                .then(|| rest.trim_start_matches(separator))
            });
            exact.or_else(|| by_words(word, text))
        })
        .min_by_key(|s| s.len())
        .or_else(|| by_sound(&config.wake_words, text))
}

fn other(c: char) -> bool {
    !c.is_alphanumeric()
}

/// Matches a wake word word by word and ignores the punctuation a transcriber
/// puts between them, so "Hey, Claude. Open" is addressed by "hey claude".
fn by_words<'a>(word: &str, text: &'a str) -> Option<&'a str> {
    let mut tokens = word.split(other).filter(|t| !t.is_empty()).peekable();
    tokens.peek()?;
    let mut rest = text;
    for token in tokens {
        rest = rest.trim_start_matches(other);
        let end = rest.find(other).unwrap_or(rest.len());
        if rest[..end].to_lowercase() != token.to_lowercase() {
            return None;
        }
        rest = &rest[end..];
    }
    Some(rest.trim_start_matches(other))
}

/// The next word and the text after it. Apostrophes and gereshes inside a
/// word belong to it ("ג׳ימייל").
fn word(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start_matches(other);
    let inner = |c: char| c.is_alphanumeric() || "'׳’".contains(c);
    let end = text.find(|c| !inner(c)).unwrap_or(text.len());
    (end > 0).then(|| (&text[..end], &text[end..]))
}

const GREETINGS: [&str; 7] = ["hey", "hi", "hay", "היי", "הי", "האי", "הַי"];

fn by_sound<'a>(words: &[String], text: &'a str) -> Option<&'a str> {
    let names: Vec<Name> = words
        .iter()
        .filter_map(|w| w.split(other).filter(|t| !t.is_empty()).next_back())
        .filter_map(Name::new)
        .collect();
    let greetings: Vec<String> = words
        .iter()
        .filter_map(|w| {
            let tokens: Vec<&str> = w.split(other).filter(|t| !t.is_empty()).collect();
            (tokens.len() > 1).then(|| tokens[0].to_lowercase())
        })
        .collect();
    let (mut first, mut rest) = word(text)?;
    // "ל-קלוד": a recognizer sometimes hears the onset as a one-letter prefix.
    if first.chars().count() == 1
        && "להבומשכ".contains(first)
        && rest.starts_with(['-', '־'])
        && let Some(next) = word(rest)
    {
        (first, rest) = next;
    }
    let lower = first.to_lowercase();
    if GREETINGS.contains(&lower.as_str()) || greetings.contains(&lower) {
        (first, rest) = word(rest)?;
    }
    names
        .iter()
        .any(|name| name.sounds_like(first))
        .then(|| rest.trim_start_matches(other))
}

enum Name {
    Latin(String),
    Hebrew { key: String, clipped: Option<String> },
}

impl Name {
    fn new(token: &str) -> Option<Self> {
        let token = token.to_lowercase();
        if token.chars().all(|c| c.is_ascii_alphabetic()) && token.len() >= 4 {
            return Some(Self::Latin(latin_key(&token)));
        }
        if !token.chars().all(hebrew_letter) {
            return None;
        }
        let key = hebrew_key(&token);
        // A short plosive onset ("ק") is the part a quiet start loses.
        let clipped = (key.chars().count() >= 4 && key.starts_with(['ק', 'כ', 'ט', 'ת', 'פ', 'ב', 'ג', 'ד']))
            .then(|| key.chars().skip(1).collect());
        (key.chars().count() >= 3).then_some(Self::Hebrew { key, clipped })
    }

    fn sounds_like(&self, token: &str) -> bool {
        let token = token.to_lowercase();
        match self {
            Self::Latin(key) => token.chars().all(|c| c.is_ascii_alphabetic()) && latin_key(&token) == *key,
            Self::Hebrew { key, clipped } => {
                let stripped: String = token.chars().filter(|&c| !niqqud(c)).collect();
                if !stripped.chars().all(hebrew_letter) {
                    return false;
                }
                let heard = hebrew_key(&stripped);
                heard == *key || clipped.as_ref().is_some_and(|c| heard == *c)
            }
        }
    }
}

/// Folds the spellings of one English sound: "claude", "claud", "cloud",
/// "clod", "clawed" and "klod" all become "clod"; "cloudy" or "closed" do not.
fn latin_key(token: &str) -> String {
    let mut key = token.to_ascii_lowercase();
    if key.starts_with('k') {
        key.replace_range(..1, "c");
    }
    for (from, to) in [("aw", "o"), ("au", "o"), ("ou", "o"), ("oa", "o"), ("ow", "o")] {
        key = key.replace(from, to);
    }
    if key.len() > 4 && key.ends_with("ed") {
        key.truncate(key.len() - 2);
        key.push('d');
    }
    // "Clause", "Claus": a recognizer hears the final "d" as "s" after "au".
    if token.to_ascii_lowercase().contains("au") && (key.ends_with("ose") || key.ends_with("os")) {
        key.truncate(key.rfind('s').unwrap());
        key.push('d');
    }
    while key.len() > 3 && key.ends_with('e') {
        key.pop();
    }
    key
}

fn niqqud(c: char) -> bool {
    ('\u{0591}'..='\u{05C7}').contains(&c) && c != '\u{05BE}'
}

fn hebrew_letter(c: char) -> bool {
    ('\u{05D0}'..='\u{05EA}').contains(&c) || niqqud(c) || "'׳".contains(c)
}

/// Folds Hebrew spellings of one sound: vowel alefs and gereshes go, and an
/// initial "כ" sounds like "ק" ("כלוד", "קלאוד" -> "קלוד").
fn hebrew_key(token: &str) -> String {
    let mut key = String::new();
    for (i, c) in token.chars().filter(|&c| !niqqud(c) && !"'׳".contains(c)).enumerate() {
        match c {
            'א' if i > 0 => {}
            'כ' if i == 0 => key.push('ק'),
            'ו' if key.ends_with('ו') => {}
            _ => key.push(c),
        }
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(words: &[&str]) -> ControlConfig {
        ControlConfig {
            wake_enabled: true,
            wake_words: words.iter().map(|w| (*w).into()).collect(),
            ..ControlConfig::default()
        }
    }

    fn user() -> ControlConfig {
        config(&["claude", "hey claude", "cloud", "hey cloud", "claud", "קלוד", "היי קלוד"])
    }

    #[test]
    fn recognizer_spellings_of_the_name_are_addressed() {
        let c = user();
        for (heard, command) in [
            ("Clod, open a new tab.", "open a new tab."),
            ("Clawed open a new tab", "open a new tab"),
            ("Klaud, open a new tab", "open a new tab"),
            ("Clause, take a screenshot", "take a screenshot"),
            ("Hey, Clod. Scroll down", "Scroll down"),
            ("כלוד, תפתח את כרום", "תפתח את כרום"),
            ("קלאוד תפתח את כרום", "תפתח את כרום"),
            ("לוד, תפתח את כרום", "תפתח את כרום"),
            ("ל-קלוד, תפתח את Chrome", "תפתח את Chrome"),
            ("היי כלוד, תגלול למטה", "תגלול למטה"),
            ("קְלוֹד, תפתח", "תפתח"),
        ] {
            assert_eq!(addressed(&c, heard), Some(command), "{heard}");
        }
        assert_eq!(addressed(&c, "Clod."), Some(""));
    }

    #[test]
    fn ordinary_speech_is_not_addressed() {
        let c = user();
        for heard in [
            "Cloudy weather again today",
            "I think the cloud bill went up again",
            "Claudette, open the door",
            "Closed for the day",
            "Close the window",
            "Because it is late",
            "Called him yesterday",
            "Cold outside",
            "Loud music next door",
            "אני חושב שנאכל בחוץ היום",
            "כלומר, לא היום",
            "קלוט את זה",
            "",
        ] {
            assert_eq!(addressed(&c, heard), None, "{heard}");
        }
    }

    #[test]
    fn other_wake_words_keep_their_exact_spelling() {
        let c = config(&["computer", "מחשב"]);
        assert_eq!(addressed(&c, "Computer, open mail"), Some("open mail"));
        assert_eq!(addressed(&c, "Commuter, open mail"), None);
        // "מ" is not a plosive the microphone clips: "חשב" stays a verb.
        assert_eq!(addressed(&c, "חשב על זה"), None);
    }

    #[test]
    fn without_wake_words_everything_is_addressed() {
        assert_eq!(addressed(&ControlConfig::default(), "hello"), Some("hello"));
    }
}
