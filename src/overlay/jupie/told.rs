//! What Jupie learns from Claude's cards: the real path, not a guess.
//!
//! The session owner shows every reply card (`Owner::show_reply`) and every
//! card the `card` tool shows or asks with (`Owner::card_call`) through one
//! [`Cards`] handle. [`told`] wraps that handle: each card shown is told to
//! the overlay with the length of its text, so Jupie speaks for as long as
//! the card takes to read, and the overlay hears whether a card's question
//! is waiting for the user's answer. Everything else passes through
//! untouched.

use std::sync::Arc;

use futures::{StreamExt, future::BoxFuture, stream::BoxStream};

use crate::overlay::Overlay;
use crate::overlay::cards::{CardError, CardEvent, CardId, CardSpec, Cards, Content, OpenPrompt};

/// What the cards tell Jupie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// A card with this many characters of text appeared.
    Told(usize),
    /// A card's question waits for the user's answer, or no longer does.
    Waiting(bool),
}

type Tell = Arc<dyn Fn(Seen) + Send + Sync>;

/// `cards`, telling `overlay` what Claude shows. The owner uses the result
/// exactly as it used `cards`.
pub fn told(cards: Arc<dyn Cards>, overlay: Arc<dyn Overlay>) -> Arc<dyn Cards> {
    Arc::new(Told::new(
        cards,
        Arc::new(move |seen| match seen {
            Seen::Told(chars) => overlay.card_told(chars),
            Seen::Waiting(waiting) => overlay.card_waiting(waiting),
        }),
    ))
}

/// How much there is to read on a card.
pub fn chars(spec: &CardSpec) -> usize {
    match &spec.content {
        Content::Message { title, body, .. } => {
            title.as_deref().map_or(0, |t| t.chars().count()) + body.chars().count()
        }
        Content::Prompt { question, options } => {
            question.chars().count() + options.iter().map(|o| o.chars().count()).sum::<usize>()
        }
    }
}

struct Told {
    inner: Arc<dyn Cards>,
    tell: Tell,
}

impl Told {
    fn new(inner: Arc<dyn Cards>, tell: Tell) -> Self {
        Self { inner, tell }
    }

    fn waiting(&self) {
        (self.tell)(Seen::Waiting(self.inner.open_prompt().is_some()));
    }
}

impl Cards for Told {
    fn show(&self, spec: CardSpec) -> Result<CardId, CardError> {
        let chars = chars(&spec);
        let id = self.inner.show(spec)?;
        (self.tell)(Seen::Told(chars));
        self.waiting();
        Ok(id)
    }
    fn remove(&self, id: &str) {
        self.inner.remove(id);
        self.waiting();
    }
    fn clear(&self) {
        self.inner.clear();
        self.waiting();
    }
    fn command_started(&self) {
        self.inner.command_started();
        self.waiting();
    }
    fn choose(&self, id: &str, index: usize) {
        self.inner.choose(id, index);
        self.waiting();
    }
    fn set_focus(&self, display: Option<String>) {
        self.inner.set_focus(display);
    }
    fn open_prompt(&self) -> Option<OpenPrompt> {
        self.inner.open_prompt()
    }
    fn events(&self) -> BoxStream<'static, CardEvent> {
        let (inner, tell) = (self.inner.clone(), self.tell.clone());
        self.inner
            .events()
            .inspect(move |event| {
                // The prompt that was answered or left no longer waits, even
                // if the card thread has not caught up yet.
                let gone = match event {
                    CardEvent::Chosen { id, .. } | CardEvent::Closed { id, .. } => Some(id),
                };
                let open = inner.open_prompt().filter(|p| Some(&p.id) != gone);
                tell(Seen::Waiting(open.is_some()));
            })
            .boxed()
    }
    fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
        self.inner.hide_for_capture()
    }
    fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
        self.inner.restore_after_capture()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::cards::{ChosenBy, CloseReason, NoopCards};
    use futures::{FutureExt, channel::mpsc};
    use std::sync::Mutex;

    /// Cards with one open prompt and events on demand.
    #[derive(Default)]
    struct Fake {
        noop: NoopCards,
        prompt: Mutex<Option<OpenPrompt>>,
        events: Mutex<Option<mpsc::UnboundedReceiver<CardEvent>>>,
    }

    impl Cards for Fake {
        fn show(&self, spec: CardSpec) -> Result<CardId, CardError> {
            let prompt = match &spec.content {
                Content::Prompt { question, options } => Some((question.clone(), options.clone())),
                Content::Message { .. } => None,
            };
            let id = self.noop.show(spec)?;
            if let Some((question, options)) = prompt {
                *self.prompt.lock().unwrap() = Some(OpenPrompt {
                    id: id.clone(),
                    question,
                    options,
                });
            }
            Ok(id)
        }
        fn remove(&self, id: &str) {
            let mut prompt = self.prompt.lock().unwrap();
            if prompt.as_ref().is_some_and(|p| p.id == id) {
                *prompt = None;
            }
        }
        fn clear(&self) {
            *self.prompt.lock().unwrap() = None;
        }
        fn command_started(&self) {
            self.clear();
        }
        fn choose(&self, _: &str, _: usize) {}
        fn set_focus(&self, _: Option<String>) {}
        fn open_prompt(&self) -> Option<OpenPrompt> {
            self.prompt.lock().unwrap().clone()
        }
        fn events(&self) -> BoxStream<'static, CardEvent> {
            self.events.lock().unwrap().take().unwrap().boxed()
        }
        fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
            Box::pin(async { Ok(()) })
        }
        fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn told_with(fake: Fake) -> (Told, Arc<Mutex<Vec<Seen>>>) {
        let seen = Arc::new(Mutex::new(vec![]));
        let log = seen.clone();
        let tell: Tell = Arc::new(move |s| log.lock().unwrap().push(s));
        (Told::new(Arc::new(fake), tell), seen)
    }

    fn prompt() -> CardSpec {
        CardSpec {
            content: Content::Prompt {
                question: "Which file?".into(),
                options: vec!["a.txt".into(), "b.txt".into()],
            },
            ..CardSpec::message("x")
        }
    }

    #[test]
    fn a_card_is_told_with_the_length_of_its_text() {
        let (cards, seen) = told_with(Fake::default());
        let id = cards
            .show(CardSpec::message("The meeting is at 3 pm.").title("Calendar"))
            .unwrap();
        assert_eq!(id, "c1");
        assert_eq!(
            *seen.lock().unwrap(),
            [Seen::Told(31), Seen::Waiting(false)]
        );
        assert_eq!(chars(&prompt()), 11 + 5 + 5);
    }

    #[test]
    fn a_question_waits_until_it_is_answered_or_leaves() {
        let (tx, rx) = mpsc::unbounded();
        let fake = Fake {
            events: Mutex::new(Some(rx)),
            ..Fake::default()
        };
        let (cards, seen) = told_with(fake);
        let mut events = cards.events();
        let id = cards.show(prompt()).unwrap();
        assert_eq!(seen.lock().unwrap().last(), Some(&Seen::Waiting(true)));
        // A click: the event arrives before the card thread lets go.
        tx.unbounded_send(CardEvent::Chosen {
            id: id.clone(),
            index: 1,
            option: "b.txt".into(),
            by: ChosenBy::Click,
        })
        .unwrap();
        events.next().now_or_never().flatten().unwrap();
        assert_eq!(seen.lock().unwrap().last(), Some(&Seen::Waiting(false)));
        // Asked again, then cleared by a new command.
        let id = cards.show(prompt()).unwrap();
        assert_eq!(seen.lock().unwrap().last(), Some(&Seen::Waiting(true)));
        cards.command_started();
        assert_eq!(seen.lock().unwrap().last(), Some(&Seen::Waiting(false)));
        // A card that leaves by itself.
        let other = cards.show(prompt()).unwrap();
        tx.unbounded_send(CardEvent::Closed {
            id: other,
            reason: CloseReason::Removed,
        })
        .unwrap();
        events.next().now_or_never().flatten().unwrap();
        assert_eq!(seen.lock().unwrap().last(), Some(&Seen::Waiting(false)));
        assert_ne!(id, "");
    }
}
