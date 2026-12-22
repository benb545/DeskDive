//! On-screen cards: short messages and option prompts in the HUD's glass.
//!
//! Claude's words reach the user here now that spoken replies are off. A
//! card is a message (optional title, body, kind) or a prompt (a question and
//! two to six options known as A, B, C…). Cards stack from the top left of
//! the display Claude works on, or sit at an anchor or beside a point without
//! covering it. A layout pass keeps every card clear of every other card, the
//! Pill, the Quick Panel, the menu bar, the notch and the screen edges, and
//! runs again whenever any of those change. Cards pop in, make room with
//! springs, fade out, and leave together when the next command starts.
//!
//! The owner talks to [`Cards`]; the platform draws through
//! [`runtime::CardSurfaces`]. See `api` for Claude's side and `answer` for
//! matching spoken answers to options.
use std::time::Duration;

use futures::{future::BoxFuture, stream::BoxStream};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod answer;
pub mod api;
mod deck;
mod layout;
mod motion;
mod render;
pub mod runtime;
mod text;

#[cfg(test)]
mod gallery;
#[cfg(test)]
mod tests;

pub use answer::{Match, MatchKind, match_answer, wake_free_answer};
pub use deck::{CardFrame, MAX_CARDS};
pub use layout::Screen;
pub use runtime::{CardOverlay, HudGeometry, publish_hud, publish_indicator, publish_screens};

/// Stable for a card's life. Claude may choose it; otherwise "c1", "c2"…
pub type CardId = String;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardKind {
    /// A plain reply: no badge.
    #[default]
    Info,
    Success,
    Warning,
    Question,
}

/// Named spots on a display. Several cards at one spot stack away from the
/// nearest edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

/// Which side of the indicator the default stack prefers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Attach {
    /// Whichever side has more room.
    #[default]
    Auto,
    /// Below, unless the stack does not fit there and above has more room.
    Below,
    /// Above, unless the stack does not fit there and below has more room.
    Above,
}

/// The on-screen indicator the default stack attaches to: the Pill today,
/// the Jupie orb next. Whatever draws it publishes this with
/// [`runtime::publish_indicator`] whenever any of it moves or changes size.
/// Global physical pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Indicator {
    /// What the stack lines up with: the orb, or the Pill body.
    pub body: crate::desktop::Rect,
    /// Everything it occupies besides the body: the caption pill, the open
    /// quick panel. Cards never overlap any of these or the body.
    pub occupied: Vec<crate::desktop::Rect>,
    pub attach: Attach,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Placement {
    /// Beside the indicator, stacking away from it on the side with room;
    /// the top left of the focus display when no indicator is shown.
    #[default]
    Stack,
    Anchor(Anchor),
    /// Beside a global physical pixel, never covering it. The owner maps
    /// Claude's screenshot fractions here with the same mapping clicks use.
    Near {
        x: i32,
        y: i32,
    },
}

/// What a card shows. A new component is a new variant plus its layout and
/// paint in `render`; nothing else looks inside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Message {
        title: Option<String>,
        body: String,
        kind: CardKind,
    },
    Prompt {
        question: String,
        options: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardSpec {
    /// Reuse an id to replace that card in place.
    pub id: Option<CardId>,
    pub content: Content,
    pub placement: Placement,
    /// Leave by itself after this long. None stays until cleared.
    pub ttl: Option<Duration>,
}

impl CardSpec {
    pub fn message(body: impl Into<String>) -> Self {
        Self {
            id: None,
            content: Content::Message {
                title: None,
                body: body.into(),
                kind: CardKind::Info,
            },
            placement: Placement::Stack,
            ttl: None,
        }
    }

    pub fn prompt(
        question: impl Into<String>,
        options: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            id: None,
            content: Content::Prompt {
                question: question.into(),
                options: options.into_iter().map(Into::into).collect(),
            },
            placement: Placement::Stack,
            ttl: None,
        }
    }

    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        if let Content::Message { title: t, .. } = &mut self.content {
            *t = Some(title.into());
        }
        self
    }

    pub fn kind(mut self, kind: CardKind) -> Self {
        if let Content::Message { kind: k, .. } = &mut self.content {
            *k = kind;
        }
        self
    }

    pub fn at(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    pub fn ttl(mut self, ttl: Duration) -> Self {
        self.ttl = Some(ttl);
        self
    }

    /// Refuse what could never be drawn sensibly.
    pub fn validate(&self) -> Result<(), CardError> {
        if let Some(id) = &self.id
            && (id.is_empty()
                || id.len() > 32
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        {
            return Err(CardError::Invalid(
                "id: 1 to 32 letters, digits, - or _".into(),
            ));
        }
        match &self.content {
            Content::Message { body, title, .. } => {
                if body.trim().is_empty() && title.as_deref().is_none_or(|t| t.trim().is_empty()) {
                    return Err(CardError::Invalid("text is empty".into()));
                }
            }
            Content::Prompt { question, options } => {
                if question.trim().is_empty() {
                    return Err(CardError::Invalid("question is empty".into()));
                }
                if !(2..=render::LETTERS.len()).contains(&options.len()) {
                    return Err(CardError::Invalid("options: 2 to 6".into()));
                }
                if options.iter().any(|o| o.trim().is_empty()) {
                    return Err(CardError::Invalid("an option is empty".into()));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChosenBy {
    Click,
    /// The owner matched speech and called [`Cards::choose`].
    Voice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// [`Cards::remove`].
    Removed,
    /// [`Cards::clear`].
    Cleared,
    /// [`Cards::command_started`].
    CommandStarted,
    Expired,
    /// An option was chosen and shown.
    Answered,
    /// A newer prompt took this one's place.
    Replaced,
    /// The oldest message made way for a newer card.
    Evicted,
    /// No free spot on the display, even after every message left.
    NoRoom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardEvent {
    /// Emitted once per prompt, for clicks and for [`Cards::choose`].
    Chosen {
        id: CardId,
        index: usize,
        option: String,
        by: ChosenBy,
    },
    /// The card started to leave. Its pixels fade out over the next moment.
    Closed { id: CardId, reason: CloseReason },
}

/// The prompt that would take an answer now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPrompt {
    pub id: CardId,
    pub question: String,
    pub options: Vec<String>,
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum CardError {
    #[error("Invalid card: {0}")]
    Invalid(String),
    #[error("Cards unavailable: {0}")]
    Unavailable(String),
}

/// What the session owner calls. Every method returns at once; drawing
/// happens on the card thread.
pub trait Cards: Send + Sync {
    /// Show a card, or replace the live card with the same id. Returns its id.
    fn show(&self, spec: CardSpec) -> Result<CardId, CardError>;
    /// Fade one card out.
    fn remove(&self, id: &str);
    /// Fade every card out.
    fn clear(&self);
    /// A new command started: every card leaves, as with [`Cards::clear`].
    fn command_started(&self);
    /// Show that option `index` was chosen (by voice), then let the prompt go.
    fn choose(&self, id: &str, index: usize);
    /// The display anchored cards use, by monitor id. None follows the Pill.
    fn set_focus(&self, display: Option<String>);
    fn open_prompt(&self) -> Option<OpenPrompt>;
    fn events(&self) -> BoxStream<'static, CardEvent>;
    /// Paired like the HUD's: hide before a capture, restore after.
    fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), CardError>>;
    fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), CardError>>;
}

/// Cards on a platform that cannot draw them. Ids still come back, so the
/// owner's flow does not change; nothing appears and no prompt is open.
#[derive(Default)]
pub struct NoopCards {
    next: std::sync::atomic::AtomicU64,
}

impl Cards for NoopCards {
    fn show(&self, spec: CardSpec) -> Result<CardId, CardError> {
        spec.validate()?;
        Ok(spec.id.unwrap_or_else(|| {
            format!(
                "c{}",
                self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
            )
        }))
    }
    fn remove(&self, _: &str) {}
    fn clear(&self) {}
    fn command_started(&self) {}
    fn choose(&self, _: &str, _: usize) {}
    fn set_focus(&self, _: Option<String>) {}
    fn open_prompt(&self) -> Option<OpenPrompt> {
        None
    }
    fn events(&self) -> BoxStream<'static, CardEvent> {
        Box::pin(futures::stream::pending())
    }
    fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
        Box::pin(async { Ok(()) })
    }
    fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
        Box::pin(async { Ok(()) })
    }
}

/// The cards for this machine: native on macOS inside `run_with_appkit`,
/// otherwise [`NoopCards`].
pub fn platform_cards() -> std::sync::Arc<dyn Cards> {
    #[cfg(target_os = "macos")]
    if let Some(cards) = super::macos::cards::start() {
        return std::sync::Arc::new(cards);
    }
    std::sync::Arc::new(NoopCards::default())
}

/// Window numbers of the card windows on screen now. Screenshots for the
/// model leave them out, like the HUD's own windows. Empty off macOS.
pub fn window_ids() -> Vec<u32> {
    #[cfg(target_os = "macos")]
    return super::macos::cards::window_ids();
    #[cfg(not(target_os = "macos"))]
    Vec::new()
}

const _: () = {
    const fn check<T: Send + Sync>() {}
    check::<CardOverlay>();
    check::<NoopCards>();
};
