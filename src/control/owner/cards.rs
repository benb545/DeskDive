//! Fork: Claude's words on screen, as cards (`overlay::cards`).
//!
//! - The text a turn ends with becomes cards once the turn is over: a
//!   message, or a question with lettered options that the user answers by
//!   clicking, by saying the option, or with a wake-word command. The answer
//!   is the next command. "Done." alone shows nothing; a detailed answer
//!   the user asked for is split into reading cards, never cut silently.
//! - A `card` tool call shows, replaces or removes a card at once. A call
//!   with options is a question in the middle of the task: it is held, the
//!   turn's deadline waits for it, and the answer (or what the user said
//!   instead, or nothing after `ASK_TIMEOUT`) comes back as its result,
//!   with a fresh screenshot when the user answered.
//! - Every card leaves when the next command starts, on Stop, on New
//!   conversation and when a running command is paused.
//!
//! Speech: while a prompt is open, an utterance without the wake word
//! answers it only when it is short and names exactly one option clearly
//! (`answer::wake_free_answer`), within `WAKE_FREE_WINDOW` of the prompt
//! appearing. Anything else said without the wake word is ignored as
//! before. A wake-word command answers when it clearly names an option;
//! otherwise it is the user's own words: the answer to a held question, or
//! an ordinary command after a reply's question, which Claude reads with
//! its question just above.
use serde_json::{Value, json};

use super::*;
use crate::overlay::CaptionAddress;
use crate::overlay::cards::{
    CardEvent, CardSpec, Cards, ChosenBy, CloseReason, Content, Match, NoopCards, OpenPrompt, api,
    match_answer, wake_free_answer,
};

/// How long a question asked in the middle of a task waits for an answer:
/// as long as speech without the wake word may answer it.
pub(super) const ASK_TIMEOUT: Duration = api::WAKE_FREE_WINDOW;

/// After a click answers a held question, pointer motion does not take the
/// desktop back for this long: the hand leaves the card as Claude goes on.
const CLICK_GRACE: Duration = Duration::from_secs(3);

pub(super) struct CardState {
    pub(super) handle: Arc<dyn Cards>,
    /// The turn's text since its last tool call: at its end, the reply.
    reply: String,
    /// A question Claude asked with the `card` tool, waiting for its answer.
    ask: Option<HeldAsk>,
    /// The prompt on screen and when it appeared.
    prompt: Option<(OpenPrompt, Instant)>,
    /// Pointer motion until then is the hand leaving a card just clicked.
    grace: Option<Instant>,
}

struct HeldAsk {
    command_id: String,
    card: String,
    origin: ProposalOrigin,
    until: Instant,
}

impl CardState {
    pub(super) fn new(handle: Option<Arc<dyn Cards>>) -> Self {
        Self {
            handle: handle.unwrap_or_else(|| Arc::new(NoopCards::default())),
            reply: String::new(),
            ask: None,
            prompt: None,
            grace: None,
        }
    }

    /// A question is waiting for the user: the desktop is theirs meanwhile.
    pub(super) fn asking(&self) -> bool {
        self.ask.is_some()
    }

    /// Pointer motion now is the hand leaving a card just clicked.
    pub(super) fn in_grace(&self, at: Instant) -> bool {
        self.grace.is_some_and(|until| at <= until)
    }

    /// When the held question gives up waiting.
    pub(super) fn ask_deadline(&self) -> Option<Instant> {
        self.ask.as_ref().map(|ask| ask.until)
    }
}

/// What a final transcript does to the prompt on screen.
#[derive(Debug, PartialEq)]
pub(super) enum CardAnswer {
    /// The user named this option.
    Choose { prompt: OpenPrompt, index: usize },
    /// Their own words, for the question Claude is holding.
    Said { prompt: OpenPrompt, words: String },
}

fn letter(index: usize) -> char {
    (b'A' + index as u8) as char
}

fn open_prompt(spec: &CardSpec, id: &str) -> Option<OpenPrompt> {
    match &spec.content {
        Content::Prompt { question, options } => Some(OpenPrompt {
            id: id.to_owned(),
            question: question.clone(),
            options: options.clone(),
        }),
        Content::Message { .. } => None,
    }
}

impl Owner {
    /// Text the brain wrote. It reaches clients at once; on screen only
    /// what is left of it when the turn ends.
    pub(super) fn card_text(&mut self, text: String) {
        self.cards.reply.push_str(&text);
        let _ = self.events.send(SessionEvent::Text(text));
    }

    /// The brain called a tool: what it wrote before was narration.
    pub(super) fn card_tool_called(&mut self) {
        self.cards.reply.clear();
    }

    /// A new command: every card leaves.
    pub(super) fn cards_command_started(&mut self) {
        self.cards.handle.command_started();
        self.cards.reply.clear();
        self.cards.prompt = None;
    }

    /// Stop, New conversation or a pause: every card leaves.
    pub(super) fn cards_clear(&mut self) {
        self.cards.handle.clear();
        self.cards.reply.clear();
        self.cards.prompt = None;
        self.cards.ask = None;
    }

    /// The turn is over or gone: a held question has no call to answer.
    pub(super) fn cards_forget_turn(&mut self) {
        self.cards.reply.clear();
        if let Some(ask) = self.cards.ask.take() {
            self.cards.handle.remove(&ask.card);
        }
    }

    /// The turn ended: its last words become cards.
    pub(super) fn show_reply(&mut self) {
        let text = std::mem::take(&mut self.cards.reply);
        if !self.models.brain.replies_as_cards() {
            return;
        }
        let Some(reply) = api::parse_reply(&text) else {
            return;
        };
        for spec in reply.specs() {
            let prompt = open_prompt(&spec, "");
            match self.cards.handle.show(spec) {
                Ok(id) => {
                    if let Some(prompt) = prompt {
                        self.cards.prompt = Some((OpenPrompt { id, ..prompt }, Instant::now()));
                    }
                }
                Err(error) => tracing::warn!(%error, "A reply card was not shown"),
            }
        }
    }

    /// A `card` tool call.
    pub(super) fn card_call(&mut self, command_id: String, call: Value, origin: ProposalOrigin) {
        self.card_tool_called();
        let bounds = self.last.as_ref().map_or(
            Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            |frame| frame.bounds,
        );
        let command = api::CardCall::parse(&call).and_then(|call| call.command(bounds));
        tracing::info!(%command_id, %call, "Claude card");
        let cards = self.cards.handle.clone();
        let result = match command {
            Err(error) => Err(error),
            Ok(api::Command::Show(spec)) => cards.show(spec).map(|id| api::result::shown(&id)),
            Ok(api::Command::Remove(id)) => {
                cards.remove(&id);
                Ok(api::result::removed())
            }
            Ok(api::Command::Clear) => {
                cards.clear();
                self.cards.prompt = None;
                Ok(api::result::removed())
            }
            Ok(api::Command::Ask(spec)) => {
                // One question at a time: the new card replaces the old one.
                self.resolve_ask(api::result::unanswered(), false);
                let prompt = open_prompt(&spec, "");
                match cards.show(spec) {
                    Ok(id) if cards.open_prompt().is_some_and(|open| open.id == id) => {
                        let now = Instant::now();
                        let until = now + ASK_TIMEOUT;
                        self.cards.prompt = prompt.map(|p| (OpenPrompt { id: id.clone(), ..p }, now));
                        self.cards.ask = Some(HeldAsk {
                            command_id,
                            card: id,
                            origin,
                            until,
                        });
                        tracing::info!("Claude waits for the user's answer");
                        return;
                    }
                    // No prompt can show here: nobody will answer.
                    Ok(_) => Ok(api::result::unanswered()),
                    Err(error) => Err(error),
                }
            }
        };
        match result {
            Ok(result) => self.card_result(command_id, result, false, None),
            Err(error) => {
                self.card_result(command_id, json!({"error": error.to_string()}), true, None)
            }
        }
    }

    fn card_result(
        &mut self,
        command_id: String,
        result: Value,
        is_error: bool,
        frame: Option<Observation>,
    ) {
        let revision = self.status.scene_revision;
        if let Some(brain) = &mut self.dialogue
            && brain.live()
        {
            brain.enqueue(
                BrainInput::CardResult {
                    command_id,
                    result,
                    is_error,
                },
                frame.as_ref(),
                revision,
            );
        }
    }

    /// Ends the held question with this result. The user answered (`fresh`):
    /// the screen may have changed while the question waited, so a new
    /// screenshot goes with the answer.
    fn resolve_ask(&mut self, result: Value, fresh: bool) {
        let Some(ask) = self.cards.ask.take() else {
            return;
        };
        if self
            .cards
            .prompt
            .as_ref()
            .is_some_and(|(prompt, _)| prompt.id == ask.card)
        {
            self.cards.prompt = None;
        }
        if !self.permits(&ask.origin) {
            return;
        }
        let timeout = self.brain_timeout;
        if let Some(brain) = &mut self.dialogue {
            brain.deadline = Some(Instant::now() + timeout);
        }
        tracing::info!(%result, "The user's answer goes to Claude");
        if fresh && self.job.is_none() && self.desktop.capabilities().capture {
            let mut work = self.work();
            let request = self.config.capture.clone();
            let origin = ask.origin;
            let command_id = ask.command_id;
            self.job = Some(Box::pin(async move {
                let captured = work.capture(request).await.map(|_| ());
                (
                    work,
                    Completion::CardAnswered(origin, command_id, result, captured),
                )
            }));
        } else {
            self.card_result(ask.command_id, result, false, None);
        }
    }

    /// The screenshot for an answer is taken.
    pub(super) fn card_answered(
        &mut self,
        origin: ProposalOrigin,
        command_id: String,
        result: Value,
        captured: Result<(), ControlError>,
    ) {
        if !self.permits(&origin) {
            return;
        }
        if let Err(error) = &captured {
            tracing::warn!(%error, "No new screenshot for the answer");
        }
        let frame = captured.ok().and(self.last.clone());
        self.card_result(command_id, result, false, frame);
    }

    /// The held question waited `ASK_TIMEOUT`: Claude hears nobody answered.
    /// False when the deadline that passed is the turn's own.
    pub(super) fn card_ask_expired(&mut self) -> bool {
        let Some(ask) = &self.cards.ask else {
            return false;
        };
        if Instant::now() < ask.until {
            return false;
        }
        let card = ask.card.clone();
        tracing::info!("Nobody answered Claude's question");
        self.cards.handle.remove(&card);
        self.resolve_ask(api::result::unanswered(), false);
        true
    }

    /// The brain withdrew a call: if it was the held question, its card goes.
    pub(super) fn card_withdrawn(&mut self, command_id: &str) -> bool {
        if self
            .cards
            .ask
            .as_ref()
            .is_none_or(|ask| ask.command_id != command_id)
        {
            return false;
        }
        let ask = self.cards.ask.take().unwrap();
        self.cards.handle.remove(&ask.card);
        self.cards.prompt = None;
        let timeout = self.brain_timeout;
        if let Some(brain) = &mut self.dialogue {
            brain.deadline = Some(Instant::now() + timeout);
        }
        true
    }

    /// Something the card thread reports: a click on an option, a card gone.
    pub(super) async fn card_event(&mut self, event: CardEvent) {
        match event {
            CardEvent::Chosen {
                id,
                index,
                option,
                by: ChosenBy::Click,
            } => {
                let held = self.cards.ask.as_ref().is_some_and(|ask| ask.card == id);
                let prompt = self
                    .cards
                    .prompt
                    .take_if(|(prompt, _)| prompt.id == id)
                    .map(|(prompt, _)| prompt);
                tracing::info!(%option, held, "The user clicked an option");
                if held {
                    self.cards.grace = Some(Instant::now() + CLICK_GRACE);
                    self.resolve_ask(api::result::answered(letter(index), &option), true);
                } else if let Some(text) = prompt.and_then(|p| api::answer_turn(&p, index)) {
                    self.command(CommandOrigin::LocalText, text, None).await;
                }
            }
            // The owner matched the speech and acted already.
            CardEvent::Chosen {
                by: ChosenBy::Voice,
                ..
            } => {}
            CardEvent::Closed { id, reason } => {
                if self
                    .cards
                    .prompt
                    .as_ref()
                    .is_some_and(|(prompt, _)| prompt.id == id)
                {
                    self.cards.prompt = None;
                }
                if reason != CloseReason::Answered
                    && self.cards.ask.as_ref().is_some_and(|ask| ask.card == id)
                {
                    // Claude removed it, a newer card pushed it out, or it
                    // found no room: nobody can answer it now.
                    self.resolve_ask(api::result::unanswered(), false);
                }
            }
        }
    }

    /// What a final transcript means for the prompt on screen, if anything.
    /// `command` is the words after the wake word (or after a lone wake
    /// word a moment ago); None when the user did not address Claude.
    pub(super) fn card_answer(&self, text: &str, command: Option<&str>) -> Option<CardAnswer> {
        let (prompt, shown) = self.cards.prompt.as_ref()?;
        if self
            .cards
            .handle
            .open_prompt()
            .is_none_or(|open| open.id != prompt.id)
        {
            return None;
        }
        let held = self
            .cards
            .ask
            .as_ref()
            .is_some_and(|ask| ask.card == prompt.id);
        let index = match command {
            None if self.config.wake_enabled => {
                if shown.elapsed() > api::WAKE_FREE_WINDOW {
                    return None;
                }
                wake_free_answer(&prompt.options, text)?
            }
            // Without wake words every utterance is addressed.
            None => return None,
            Some(words) => match match_answer(&prompt.options, words) {
                Match::Option {
                    index, clear: true, ..
                } => index,
                _ if held && !words.trim().is_empty() => {
                    return Some(CardAnswer::Said {
                        prompt: prompt.clone(),
                        words: words.trim().to_owned(),
                    });
                }
                _ => return None,
            },
        };
        Some(CardAnswer::Choose {
            prompt: prompt.clone(),
            index,
        })
    }

    /// Acts on a spoken answer: the held question gets it as its result;
    /// a reply's question gets it as the next command.
    pub(super) async fn card_spoken(&mut self, text: &str, answer: CardAnswer) {
        self.caption_final(text, CaptionAddress::Addressed);
        self.early_abandon("the words answer the card on screen");
        match answer {
            CardAnswer::Choose { prompt, index } => {
                let option = prompt.options[index].clone();
                tracing::info!(%option, heard = %text.trim(), "The user said an option");
                self.cards.handle.choose(&prompt.id, index);
                if self.cards.ask.as_ref().is_some_and(|ask| ask.card == prompt.id) {
                    self.early.timeline.dropped();
                    self.resolve_ask(api::result::answered(letter(index), &option), true);
                } else if let Some(command) = api::answer_turn(&prompt, index) {
                    self.cards.prompt = None;
                    self.command(CommandOrigin::CommittedSpeech, command, None)
                        .await;
                }
            }
            CardAnswer::Said { prompt, words } => {
                tracing::info!(heard = %text.trim(), "The user answered in their own words");
                self.early.timeline.dropped();
                self.cards.handle.remove(&prompt.id);
                self.resolve_ask(api::result::said(&words), true);
            }
        }
    }

    /// Early start leaves alone interim words that may answer the prompt
    /// on screen: the final transcript decides.
    pub(super) fn may_answer_card(&self, command: &str) -> bool {
        self.cards
            .handle
            .open_prompt()
            .is_some_and(|prompt| !matches!(match_answer(&prompt.options, command), Match::None))
    }
}
