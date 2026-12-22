//! Claude's side of cards: one tool, the reply conventions that need no tool
//! at all, and the short strings that go back to the model.
//!
//! Most turns need no call. The owner shows the turn's final text as a
//! message card ([`Reply::Message`]); a final text that ends in a question
//! and lettered options becomes an options prompt ([`Reply::Prompt`]) whose
//! answer comes back as the next user turn ([`answer_turn`]). The `card` tool
//! is for what a reply cannot do: a card that stays while Claude keeps
//! working, a card beside something on screen, replacing or removing a card,
//! and a question in the middle of a task whose answer should come back as
//! the tool result.
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Anchor, CardError, CardKind, CardSpec, Content, OpenPrompt, Placement, render};
use crate::desktop::{NormPoint, Rect};

/// The tool name. `clear` already belongs to drawings.
pub const TOOL: &str = "card";

/// The `card` declaration in the shape `tools.rs` builds.
pub fn declaration() -> Value {
    json!({
        "name": TOOL,
        "description": "Show or remove an on-screen card. Your final reply is already shown as a card, so call this only to keep a card up while you work, to place one at a spot, or to ask mid-task (options: waits for the answer).",
        "parameters": {
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "Up to 20 words. The question when options are given."},
                "title": {"type": "string"},
                "kind": {"type": "string", "enum": ["info", "success", "warning"]},
                "options": {"type": "array", "items": {"type": "string"}, "minItems": 2, "maxItems": 6, "description": "Shown as A, B, C. The result is the answer."},
                "at": {"type": "object", "description": "Beside this screen fraction, not covering it.", "properties": {"x": {"type": "number"}, "y": {"type": "number"}}, "required": ["x", "y"]},
                "place": {"type": "string", "enum": ["top_left", "top", "top_right", "left", "center", "right", "bottom_left", "bottom", "bottom_right"]},
                "id": {"type": "string", "description": "Reuse to update a card."},
                "remove": {"type": "string", "description": "A card id, or all."}
            },
            "required": []
        }
    })
}

/// Arguments of one `card` call.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CardCall {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<CardKind>,
    #[serde(default)]
    pub options: Option<Vec<String>>,
    #[serde(default)]
    pub at: Option<NormPoint>,
    #[serde(default)]
    pub place: Option<Anchor>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub remove: Option<String>,
}

/// What a call asks the owner to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Show(CardSpec),
    /// Show a prompt and hold the call until it is answered.
    Ask(CardSpec),
    Remove(String),
    Clear,
}

fn invalid(message: &str) -> CardError {
    CardError::Invalid(message.into())
}

impl CardCall {
    pub fn parse(arguments: &Value) -> Result<Self, CardError> {
        serde_json::from_value(arguments.clone()).map_err(|e| CardError::Invalid(e.to_string()))
    }

    /// The owner's command. `bounds` is the observation the model saw, the
    /// same rectangle clicks map through.
    pub fn command(self, bounds: Rect) -> Result<Command, CardError> {
        if let Some(target) = self.remove {
            let content = self.text.is_some() || self.options.is_some() || self.title.is_some();
            if content {
                return Err(invalid("remove takes no text, title or options"));
            }
            return Ok(match target.trim() {
                "all" | "*" => Command::Clear,
                id => Command::Remove(id.to_owned()),
            });
        }
        let placement = match (self.at, self.place) {
            (Some(_), Some(_)) => return Err(invalid("use at or place, not both")),
            (Some(point), None) => {
                let (x, y) = point
                    .to_pixel(bounds)
                    .map_err(|_| invalid("at: x and y are fractions in [0,1]"))?;
                Placement::Near { x, y }
            }
            (None, Some(anchor)) => Placement::Anchor(anchor),
            (None, None) => Placement::Stack,
        };
        let text = self.text.unwrap_or_default();
        let (content, ask) = match self.options {
            Some(options) => {
                if self.title.is_some() || self.kind.is_some() {
                    return Err(invalid(
                        "options take text as the question, no title or kind",
                    ));
                }
                (
                    Content::Prompt {
                        question: text,
                        options,
                    },
                    true,
                )
            }
            None => (
                Content::Message {
                    title: self.title,
                    body: text,
                    kind: self.kind.unwrap_or_default(),
                },
                false,
            ),
        };
        let spec = CardSpec {
            id: self.id,
            content,
            placement,
            ttl: None,
        };
        spec.validate()?;
        Ok(if ask {
            Command::Ask(spec)
        } else {
            Command::Show(spec)
        })
    }
}

/// Tool results: as short as the model can still act on.
pub mod result {
    use serde_json::{Value, json};

    pub fn shown(id: &str) -> Value {
        json!({"id": id})
    }

    pub fn removed() -> Value {
        json!({"ok": true})
    }

    /// The held call ends with the user's choice.
    pub fn answered(letter: char, option: &str) -> Value {
        json!({"answer": letter.to_string(), "option": option})
    }

    /// The user spoke instead of choosing: their words, verbatim.
    pub fn said(text: &str) -> Value {
        json!({"answer": null, "said": text})
    }

    /// No answer in time, or a new command took over. The card is gone.
    pub fn unanswered() -> Value {
        json!({"answer": null})
    }

    /// Without a held call the answer arrives as the next user message.
    pub fn pending(id: &str) -> Value {
        json!({"id": id, "answer": "next message"})
    }
}

/// The next user turn when a prompt is answered without a held call, e.g.
/// `B) Opus`. Claude sees its own question just above in the conversation.
pub fn answer_turn(prompt: &OpenPrompt, index: usize) -> Option<String> {
    let option = prompt.options.get(index)?;
    Some(format!("{}) {option}", render::LETTERS.get(index)?))
}

/// How long a prompt stays open for an answer without the wake word.
pub const WAKE_FREE_WINDOW: Duration = Duration::from_secs(90);

/// A turn's final text, read for the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Message(String),
    Prompt {
        /// Text before the question, if any, shown as its own card.
        lead: Option<String>,
        question: String,
        options: Vec<String>,
    },
}

/// The label of an option line: `A)`, `A.`, `A:`, `(A)`, `A -`, `**A)**`,
/// after an optional list bullet. Hebrew `א.` counts as A.
fn option_line(line: &str) -> Option<(usize, String)> {
    let mut s = line.trim();
    for bullet in ["- ", "* ", "• "] {
        if let Some(rest) = s.strip_prefix(bullet) {
            s = rest.trim_start();
        }
    }
    let s = s.replace("**", "");
    let s = s.trim_start_matches('(');
    let mut chars = s.chars();
    let first = chars.next()?;
    let index = match first {
        'A'..='F' => first as usize - 'A' as usize,
        'א'..='ו' => first as usize - 'א' as usize,
        _ => return None,
    };
    let rest = chars.as_str();
    let rest = rest
        .strip_prefix(')')
        .or_else(|| rest.strip_prefix('.'))
        .or_else(|| rest.strip_prefix(':'))
        .or_else(|| rest.strip_prefix(" -"))
        .or_else(|| rest.strip_prefix(" –"))?;
    let text = rest.trim();
    (!text.is_empty()).then(|| (index, text.to_owned()))
}

/// Split a final reply into a message, or a question with lettered options
/// at its end. Options must run A, B, C… from the first, two to six of them,
/// with nothing after them, and the text before must ask something.
pub fn parse_reply(text: &str) -> Option<Reply> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && option_line(lines[start - 1]).is_some() {
        start -= 1;
    }
    let options: Vec<(usize, String)> = lines[start..end]
        .iter()
        .filter_map(|l| option_line(l))
        .collect();
    let in_order = options
        .iter()
        .enumerate()
        .all(|(i, (index, _))| *index == i);
    let before: Vec<&str> = lines[..start]
        .iter()
        .copied()
        .filter(|l| !l.trim().is_empty())
        .collect();
    if (2..=render::LETTERS.len()).contains(&options.len()) && in_order && !before.is_empty() {
        // The question is the last line before the options; it must ask.
        let question = before[before.len() - 1].trim();
        if question.contains('?') || question.contains('؟') {
            let lead = before[..before.len() - 1].join("\n");
            return Some(Reply::Prompt {
                lead: (!lead.trim().is_empty()).then(|| lead.trim().to_owned()),
                question: question.to_owned(),
                options: options.into_iter().map(|(_, t)| t).collect(),
            });
        }
    }
    Some(Reply::Message(text.to_owned()))
}

impl Reply {
    /// The cards to show for this reply, in order.
    pub fn specs(self) -> Vec<CardSpec> {
        match self {
            Reply::Message(text) => vec![CardSpec::message(text)],
            Reply::Prompt {
                lead,
                question,
                options,
            } => lead
                .map(CardSpec::message)
                .into_iter()
                .chain([CardSpec::prompt(question, options)])
                .collect(),
        }
    }
}

/// Lines for the system prompt, always loaded. The skill holds the rest.
pub const SYSTEM_LINES: &str = "Your final reply appears as an on-screen card: one short sentence, at most 20 words, plain text, the user's language, unless asked for more. To offer a choice, end the reply with the question and lines A) … B) …; the pick comes back as the next message.";

/// Characters of the minified declaration, for token estimates.
pub fn declaration_chars() -> usize {
    declaration().to_string().chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds() -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: 2880,
            height: 1800,
        }
    }

    fn call(v: Value) -> Result<Command, CardError> {
        CardCall::parse(&v)?.command(bounds())
    }

    #[test]
    fn a_text_call_is_a_stacked_message() {
        let Command::Show(spec) = call(json!({"text": "Saved to Downloads."})).unwrap() else {
            panic!()
        };
        assert_eq!(spec.placement, Placement::Stack);
        assert_eq!(
            spec.content,
            Content::Message {
                title: None,
                body: "Saved to Downloads.".into(),
                kind: CardKind::Info
            }
        );
    }

    #[test]
    fn options_make_a_held_prompt_and_points_map_like_clicks() {
        let Command::Ask(spec) = call(json!({
            "text": "Which model?", "options": ["Haiku", "Sonnet", "Opus"], "at": {"x": 0.5, "y": 0.25}
        }))
        .unwrap() else {
            panic!()
        };
        assert_eq!(spec.placement, Placement::Near { x: 1440, y: 450 });
        assert!(matches!(spec.content, Content::Prompt { ref options, .. } if options.len() == 3));
    }

    #[test]
    fn remove_and_place_and_errors() {
        assert_eq!(call(json!({"remove": "all"})).unwrap(), Command::Clear);
        assert_eq!(
            call(json!({"remove": "c2"})).unwrap(),
            Command::Remove("c2".into())
        );
        let Command::Show(spec) =
            call(json!({"text": "Hi", "place": "bottom_right", "id": "status"})).unwrap()
        else {
            panic!()
        };
        assert_eq!(spec.placement, Placement::Anchor(Anchor::BottomRight));
        assert_eq!(spec.id.as_deref(), Some("status"));
        for bad in [
            json!({}),
            json!({"text": "x", "options": ["only one"]}),
            json!({"text": "x", "at": {"x": 2, "y": 0.5}}),
            json!({"text": "x", "at": {"x": 0.2, "y": 0.5}, "place": "top"}),
            json!({"text": "x", "colour": "red"}),
            json!({"remove": "all", "text": "x"}),
            json!({"text": "x", "id": "has space"}),
        ] {
            assert!(call(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_reply_ending_in_lettered_options_is_a_prompt() {
        let reply = parse_reply("Found two accounts.\nWhich one?\nA) Work\nB) Personal").unwrap();
        assert_eq!(
            reply,
            Reply::Prompt {
                lead: Some("Found two accounts.".into()),
                question: "Which one?".into(),
                options: vec!["Work".into(), "Personal".into()],
            }
        );
        assert_eq!(reply.specs().len(), 2);
        let hebrew = parse_reply("לאיזה חשבון?\nא. עבודה\nב. אישי\nג. שניהם").unwrap();
        assert!(matches!(hebrew, Reply::Prompt { ref options, .. } if options.len() == 3));
        let markdown = parse_reply("Pick a size?\n- **A)** Small\n- **B)** Large\n").unwrap();
        assert!(
            matches!(markdown, Reply::Prompt { ref options, .. } if options == &["Small", "Large"])
        );
    }

    #[test]
    fn anything_else_stays_a_message() {
        for text in [
            "Done.",
            "A) first\nB) second",              // no question
            "Which one?\nA) Work\nC) Personal", // skips B
            "Which one?\nA) Work",              // one option
            "Which one?\nA) Work\nB) Personal\nThen I'll continue.", // text after
            "Steps:\nA. open\nB. save",         // not a question
        ] {
            assert!(
                matches!(parse_reply(text), Some(Reply::Message(_))),
                "{text:?}"
            );
        }
        assert_eq!(parse_reply("  \n "), None);
    }

    #[test]
    fn answer_turns_and_results_stay_tiny() {
        let prompt = OpenPrompt {
            id: "c1".into(),
            question: "Which model?".into(),
            options: vec!["Haiku".into(), "Opus".into()],
        };
        assert_eq!(answer_turn(&prompt, 1).as_deref(), Some("B) Opus"));
        assert_eq!(answer_turn(&prompt, 2), None);
        assert_eq!(
            result::answered('B', "Opus").to_string(),
            r#"{"answer":"B","option":"Opus"}"#
        );
        assert_eq!(result::shown("c3").to_string(), r#"{"id":"c3"}"#);
    }

    #[test]
    fn the_declaration_stays_small() {
        let chars = declaration_chars();
        // Roughly 3.5 characters per token for schema JSON.
        eprintln!(
            "card declaration: {chars} chars, ~{} tokens; system lines: {} chars, ~{} tokens",
            chars * 2 / 7,
            SYSTEM_LINES.len(),
            SYSTEM_LINES.len() / 4
        );
        assert!(chars < 1300, "{chars}");
        assert!(SYSTEM_LINES.split_whitespace().count() <= 60);
    }

    const SKILL: &str =
        include_str!("../../../sidecar/claude/deskdive-screen/skills/on-screen/SKILL.md");

    #[test]
    fn the_skill_matches_the_tool_and_stays_short() {
        let (front, body) = SKILL
            .strip_prefix("---\n")
            .and_then(|s| s.split_once("\n---\n"))
            .expect("front matter");
        assert!(front.contains("name: on-screen\n"));
        let description = front
            .lines()
            .find_map(|l| l.strip_prefix("description: "))
            .expect("description");
        // The listing line is loaded every session: keep it to a sentence or two.
        assert!(description.len() < 220, "{}", description.len());
        // Every parameter the tool takes is explained, and only those.
        let decl = declaration();
        let props = decl["parameters"]["properties"].as_object().unwrap();
        for name in props.keys() {
            assert!(body.contains(&format!("`{name}`")), "skill misses `{name}`");
        }
        // The answers it describes are the ones the tool returns.
        for shape in [
            result::answered('B', "April, Globex").to_string(),
            result::said("…").to_string(),
            result::unanswered().to_string(),
        ] {
            assert!(body.contains(&shape), "skill misses {shape}");
        }
        assert!(body.contains(&format!("{} {}", 20, "words")));
        assert!(
            declaration()["parameters"]["properties"]["text"]["description"]
                .as_str()
                .unwrap()
                .starts_with("Up to 20 words")
        );
        // The example in the skill is a prompt the reply parser reads.
        let example = body.split("```").nth(1).expect("example block").trim();
        assert!(matches!(parse_reply(example), Some(Reply::Prompt { .. })));
        eprintln!(
            "skill: {} chars body, ~{} tokens when loaded",
            body.len(),
            body.len() / 4
        );
        assert!(body.len() < 3200, "{}", body.len());
    }
}
