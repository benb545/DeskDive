//! Fork: Claude's words on screen as cards, end to end through the owner:
//! replies, the `card` tool, answers by click and by voice, clearing, and
//! the line between an answer and ordinary speech in the room.
#[path = "control_support.rs"]
#[allow(dead_code, unused_imports)]
mod support;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use deskdive::{
    config::EarlyStartMode,
    control::*,
    desktop::{InputKind, MouseButton},
    models::{BrainEvent, BrainInput, LocalDecider, ModelBundle, SpeechEvent::*},
    overlay::cards::{
        CardError, CardEvent, CardId, CardSpec, Cards, ChosenBy, CloseReason, Content, OpenPrompt,
    },
};
use futures::{future::BoxFuture, stream::BoxStream};
use serde_json::{Value, json};
use support::*;
use tokio::{sync::broadcast, time::timeout};

/// Cards that remember what the owner asked of them, and report closes
/// the way the real deck does.
struct FakeCards {
    io: Arc<Harness>,
    log: Mutex<Vec<String>>,
    live: Mutex<Vec<(CardId, CardSpec)>>,
    prompt: Mutex<Option<OpenPrompt>>,
    next: AtomicU64,
    events: broadcast::Sender<CardEvent>,
}

impl FakeCards {
    fn new(io: &Arc<Harness>) -> Arc<Self> {
        Arc::new(Self {
            io: io.clone(),
            log: Mutex::default(),
            live: Mutex::default(),
            prompt: Mutex::default(),
            next: AtomicU64::new(0),
            events: broadcast::channel(64).0,
        })
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn shown(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter(|l| l.starts_with("show "))
            .collect()
    }

    fn live(&self) -> Vec<CardId> {
        self.live.lock().unwrap().iter().map(|(id, _)| id.clone()).collect()
    }

    fn close_all(&self, reason: CloseReason) {
        for (id, _) in self.live.lock().unwrap().drain(..) {
            let _ = self.events.send(CardEvent::Closed { id, reason });
        }
        *self.prompt.lock().unwrap() = None;
    }

    /// The user clicks option `index` of card `id`.
    fn click(&self, id: &str, index: usize) {
        let option = match &self.live.lock().unwrap().iter().find(|(c, _)| c == id).unwrap().1.content {
            Content::Prompt { options, .. } => options[index].clone(),
            Content::Message { .. } => panic!("not a prompt"),
        };
        let _ = self.events.send(CardEvent::Chosen {
            id: id.into(),
            index,
            option,
            by: ChosenBy::Click,
        });
    }
}

fn describe(spec: &CardSpec) -> String {
    match &spec.content {
        Content::Message { body, .. } => format!("message: {body}"),
        Content::Prompt { question, options } => format!("prompt: {question} [{}]", options.join("|")),
    }
}

impl Cards for FakeCards {
    fn show(&self, spec: CardSpec) -> Result<CardId, CardError> {
        spec.validate()?;
        let id = spec
            .id
            .clone()
            .unwrap_or_else(|| format!("c{}", self.next.fetch_add(1, Ordering::Relaxed) + 1));
        self.log.lock().unwrap().push(format!("show {id} {}", describe(&spec)));
        if let Content::Prompt { question, options } = &spec.content {
            *self.prompt.lock().unwrap() = Some(OpenPrompt {
                id: id.clone(),
                question: question.clone(),
                options: options.clone(),
            });
        }
        let mut live = self.live.lock().unwrap();
        live.retain(|(c, _)| *c != id);
        live.push((id.clone(), spec));
        Ok(id)
    }
    fn remove(&self, id: &str) {
        self.log.lock().unwrap().push(format!("remove {id}"));
        let mut live = self.live.lock().unwrap();
        if let Some(at) = live.iter().position(|(c, _)| c == id) {
            live.remove(at);
            let _ = self.events.send(CardEvent::Closed {
                id: id.into(),
                reason: CloseReason::Removed,
            });
        }
        let mut prompt = self.prompt.lock().unwrap();
        if prompt.as_ref().is_some_and(|p| p.id == id) {
            *prompt = None;
        }
    }
    fn clear(&self) {
        self.log.lock().unwrap().push("clear".into());
        self.close_all(CloseReason::Cleared);
    }
    fn command_started(&self) {
        self.log.lock().unwrap().push("command started".into());
        self.close_all(CloseReason::CommandStarted);
    }
    fn choose(&self, id: &str, index: usize) {
        self.log.lock().unwrap().push(format!("choose {id} {index}"));
        let mut live = self.live.lock().unwrap();
        if let Some(at) = live.iter().position(|(c, _)| c == id) {
            live.remove(at);
            let _ = self.events.send(CardEvent::Closed {
                id: id.into(),
                reason: CloseReason::Answered,
            });
        }
        *self.prompt.lock().unwrap() = None;
    }
    fn set_focus(&self, _: Option<String>) {}
    fn open_prompt(&self) -> Option<OpenPrompt> {
        self.prompt.lock().unwrap().clone()
    }
    fn events(&self) -> BoxStream<'static, CardEvent> {
        Box::pin(futures::stream::unfold(self.events.subscribe(), |mut rx| async move {
            rx.recv().await.ok().map(|event| (event, rx))
        }))
    }
    fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
        self.io.log("cards hidden");
        Box::pin(async { Ok(()) })
    }
    fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), CardError>> {
        self.io.log("cards back");
        Box::pin(async { Ok(()) })
    }
}

struct Rig {
    recorder: Arc<Recorder>,
    cards: Arc<FakeCards>,
    control: ControlHandle,
}

impl Rig {
    fn io(&self) -> &Arc<Harness> {
        &self.recorder.io
    }

    /// The brain of the newest turn writes, calls or ends.
    fn brain(&self, event: BrainEvent) {
        self.io()
            .brains
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .1
            .unbounded_send(event)
            .unwrap();
    }

    fn reply(&self, text: &str) {
        self.brain(BrainEvent::TextDelta(text.into()));
        self.brain(BrainEvent::Finished);
    }

    fn card(&self, id: &str, call: Value) {
        self.brain(BrainEvent::Card {
            command_id: id.into(),
            call,
        });
    }

    fn hear(&self, text: &str) {
        self.recorder.recognition.push(Ok(SpeechStarted));
        self.recorder.recognition.push(Ok(Final(text.into())));
    }

    fn texts(&self) -> Vec<String> {
        self.io()
            .brain_inputs
            .lock()
            .unwrap()
            .iter()
            .filter_map(|i| match i {
                BrainInput::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    fn card_results(&self) -> Vec<(String, Value, bool)> {
        self.io()
            .brain_inputs
            .lock()
            .unwrap()
            .iter()
            .filter_map(|i| match i {
                BrainInput::CardResult {
                    command_id,
                    result,
                    is_error,
                } => Some((command_id.clone(), result.clone(), *is_error)),
                _ => None,
            })
            .collect()
    }

    /// Inputs after the card result for `id`: a screenshot goes with an answer.
    fn observed_after(&self, id: &str) -> bool {
        let inputs = self.io().brain_inputs.lock().unwrap();
        let at = inputs
            .iter()
            .position(|i| matches!(i, BrainInput::CardResult { command_id, .. } if command_id == id))
            .unwrap();
        matches!(inputs.get(at + 1), Some(BrainInput::Observation { .. }))
    }

    async fn state(&self) -> SessionState {
        self.control.status().await.unwrap().state
    }

    /// A typed command up to the brain's turn.
    async fn command(&self, text: &str) {
        let turns = self.io().brains.lock().unwrap().len();
        self.control.command(text.into()).await.unwrap();
        until("the turn", || self.io().brains.lock().unwrap().len() > turns).await;
        until("the words", || self.texts().last().is_some_and(|t| t == text)).await;
    }
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    timeout(Duration::from_secs(3), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
}

/// A session whose brain shows its replies as cards, with wake words.
async fn rig() -> Rig {
    rig_with(true, true).await
}

async fn rig_with(cards_on: bool, wake: bool) -> Rig {
    rig_tuned(cards_on, wake, |_| {}).await
}

async fn rig_tuned(cards_on: bool, wake: bool, tune: impl FnOnce(&mut ControlConfig)) -> Rig {
    let recorder = Recorder::listening(false);
    let io = recorder.io.clone();
    io.cards.store(cards_on, Ordering::Relaxed);
    let cards = FakeCards::new(&io);
    let mut config = ControlConfig {
        wake_enabled: wake,
        wake_words: if wake { vec!["claude".into()] } else { vec![] },
        ..config()
    };
    tune(&mut config);
    let control = ControlHandle::start_with_runtime(
        config,
        io.clone(),
        recorder.clone(),
        Some(io.clone()),
        ModelBundle {
            decider: Arc::new(LocalDecider {
                wake_words: vec!["claude".into()],
            }),
            speech: recorder.clone(),
            brain: io.clone(),
            motor: io.clone(),
            verify: io.clone(),
            capabilities: io.capabilities,
        },
        ControlRuntime {
            cards: Some(cards.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    Rig {
        recorder,
        cards,
        control,
    }
}

async fn ready(rig: &Rig) {
    timeout(Duration::from_secs(3), async {
        while !matches!(rig.state().await, SessionState::Ready | SessionState::Listening) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the turn ends");
}

// ---- Replies ----

#[tokio::test]
async fn the_reply_a_turn_ends_with_is_shown_as_a_card() {
    let rig = rig().await;
    let mut events = rig.control.events().await.unwrap();
    rig.command("close the item window").await;
    rig.reply("Which item window: iTerm or Finder?");
    until("the card", || !rig.cards.shown().is_empty()).await;
    assert_eq!(
        rig.cards.shown(),
        ["show c1 message: Which item window: iTerm or Finder?"]
    );
    // Clients still get the text as it streams.
    let mut text = String::new();
    while let Ok(event) = events.try_recv() {
        if let SessionEvent::Text(t) = event {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "Which item window: iTerm or Finder?");
}

#[tokio::test]
async fn done_alone_shows_nothing() {
    let rig = rig().await;
    rig.command("open Safari").await;
    rig.reply("Done.");
    ready(&rig).await;
    settle().await;
    assert!(rig.cards.shown().is_empty(), "{:?}", rig.cards.log());
}

#[tokio::test]
async fn words_before_a_desktop_action_are_narration_not_the_reply() {
    let rig = rig().await;
    rig.command("type x").await;
    rig.brain(BrainEvent::TextDelta("Let me type it.".into()));
    let envelope = envelope(&rig.control.status().await.unwrap());
    rig.brain(BrainEvent::Update {
        envelope,
        update: Update::Ready(Action::Text("x".into())),
    });
    until("the action", || !rig.io().applied.lock().unwrap().is_empty()).await;
    until("its result", || {
        rig.io()
            .brain_inputs
            .lock()
            .unwrap()
            .iter()
            .any(|i| matches!(i, BrainInput::ToolResult { .. }))
    })
    .await;
    rig.reply(" Typed x in Notes.");
    until("the card", || !rig.cards.shown().is_empty()).await;
    assert_eq!(rig.cards.shown(), ["show c1 message: Typed x in Notes."]);
}

#[tokio::test]
async fn a_long_answer_the_user_asked_for_is_split_never_cut() {
    let rig = rig().await;
    rig.command("explain in detail how the backup works").await;
    let sentence = "The backup copies every changed file to the external disk each night at two. ";
    let long = sentence.repeat(16);
    rig.reply(long.trim());
    until("the cards", || rig.cards.shown().len() >= 2).await;
    settle().await;
    let bodies: Vec<String> = rig
        .cards
        .shown()
        .iter()
        .map(|l| l.split_once("message: ").unwrap().1.to_owned())
        .collect();
    assert!(bodies.len() <= deskdive::overlay::cards::MAX_CARDS);
    assert_eq!(bodies.join(" "), long.trim(), "every word, in order");
}

#[tokio::test]
async fn with_reply_cards_off_nothing_is_shown() {
    let rig = rig_with(false, true).await;
    rig.command("close the item window").await;
    rig.reply("Which item window: iTerm or Finder?\nA) iTerm\nB) Finder");
    ready(&rig).await;
    settle().await;
    assert!(rig.cards.shown().is_empty(), "{:?}", rig.cards.log());
}

// ---- A question in the reply ----

async fn asked(rig: &Rig) {
    rig.command("send the invoice").await;
    rig.reply("Which invoice should I send?\nA) March, Acme\nB) April, Globex");
    until("the prompt", || rig.cards.open_prompt().is_some()).await;
    ready(rig).await;
    assert_eq!(
        rig.cards.shown(),
        ["show c1 prompt: Which invoice should I send? [March, Acme|April, Globex]"]
    );
}

const PICKED_B: &str = "B) April, Globex (answer to: Which invoice should I send?)";

#[tokio::test]
async fn a_click_on_a_reply_option_is_the_next_command() {
    let rig = rig().await;
    asked(&rig).await;
    rig.cards.click("c1", 1);
    until("the answer", || rig.texts().last().is_some_and(|t| t == PICKED_B)).await;
    assert!(rig.cards.log().contains(&"command started".to_string()));
    assert_eq!(rig.state().await, SessionState::Running);
}

#[tokio::test]
async fn saying_an_option_without_the_wake_word_answers_the_reply() {
    for said in ["B", "April.", "the second one", "בי"] {
        let rig = rig().await;
        asked(&rig).await;
        rig.hear(said);
        until(said, || rig.texts().last().is_some_and(|t| t == PICKED_B)).await;
        assert!(rig.cards.log().contains(&"choose c1 1".to_string()), "{said}");
    }
}

#[tokio::test]
async fn ordinary_speech_in_the_room_does_not_answer() {
    // Where the line is: longer talk, words that name no option clearly, or
    // two options at once are the room talking, not an answer.
    for said in [
        "I think April was a busy month for all of us",
        "maybe",
        "March or April, I'm not sure",
        "yes",
        "send it",
    ] {
        let rig = rig().await;
        asked(&rig).await;
        rig.hear(said);
        settle().await;
        assert_eq!(rig.texts().len(), 1, "{said:?} answered: {:?}", rig.texts());
        assert!(rig.cards.open_prompt().is_some(), "{said:?} closed the prompt");
    }
}

#[tokio::test(start_paused = true)]
async fn speech_without_the_wake_word_stops_answering_after_ninety_seconds() {
    let rig = rig().await;
    asked(&rig).await;
    tokio::time::sleep(Duration::from_secs(91)).await;
    rig.hear("April");
    settle().await;
    assert_eq!(rig.texts().len(), 1);
    // The wake word still answers.
    rig.hear("Claude, April");
    until("the answer", || rig.texts().last().is_some_and(|t| t == PICKED_B)).await;
}

#[tokio::test]
async fn a_claude_command_that_names_an_option_answers_it() {
    let rig = rig().await;
    asked(&rig).await;
    rig.hear("Claude, the April one");
    until("the answer", || rig.texts().last().is_some_and(|t| t == PICKED_B)).await;
}

#[tokio::test]
async fn a_claude_command_in_other_words_is_an_ordinary_command() {
    let rig = rig().await;
    asked(&rig).await;
    rig.hear("Claude, neither, send the one from May");
    until("the command", || rig.texts().len() == 2).await;
    assert_eq!(rig.texts()[1], "neither, send the one from May");
    assert!(rig.cards.log().contains(&"command started".to_string()));
}

// ---- The card tool ----

#[tokio::test]
async fn a_card_call_shows_at_once_and_claude_gets_its_id() {
    let rig = rig().await;
    rig.command("rename the photos").await;
    rig.card("k1", json!({"text": "Renaming 40 photos…", "id": "progress"}));
    until("the result", || !rig.card_results().is_empty()).await;
    assert_eq!(rig.cards.shown(), ["show progress message: Renaming 40 photos…"]);
    assert_eq!(rig.card_results(), [("k1".to_string(), json!({"id": "progress"}), false)]);
    rig.card("k2", json!({"remove": "progress"}));
    until("the removal", || rig.card_results().len() == 2).await;
    assert!(rig.cards.log().contains(&"remove progress".to_string()));
    assert_eq!(rig.card_results()[1].1, json!({"ok": true}));
    rig.card("k3", json!({"text": "   "}));
    until("the error", || rig.card_results().len() == 3).await;
    assert!(rig.card_results()[2].2, "an empty card is an error for Claude");
}

async fn holding(rig: &Rig) {
    rig.command("send the invoice").await;
    rig.card(
        "ask1",
        json!({"text": "Which invoice?", "options": ["March, Acme", "April, Globex"]}),
    );
    until("the prompt", || rig.cards.open_prompt().is_some()).await;
    settle().await;
    assert!(rig.card_results().is_empty(), "the question waits for the user");
    assert_eq!(rig.state().await, SessionState::Running);
}

#[tokio::test]
async fn a_question_mid_task_waits_and_a_click_answers_it_with_a_new_screenshot() {
    let rig = rig().await;
    holding(&rig).await;
    // Using the mouse while Claude waits is no takeover.
    rig.io().physical(InputKind::Motion { dx: 40.0, dy: 9.0 });
    rig.io().physical(InputKind::Button {
        button: MouseButton::Left,
        pressed: true,
        on_overlay: false,
    });
    settle().await;
    assert_eq!(rig.state().await, SessionState::Running);
    let captures = rig.io().captures.load(Ordering::Relaxed);
    rig.cards.click("c1", 1);
    until("the answer", || !rig.card_results().is_empty()).await;
    assert_eq!(
        rig.card_results(),
        [("ask1".to_string(), json!({"answer": "B", "option": "April, Globex"}), false)]
    );
    assert!(rig.io().captures.load(Ordering::Relaxed) > captures);
    assert!(rig.observed_after("ask1"));
    // The cards were out of the screenshot.
    let trace = rig.io().trace.lock().unwrap().clone();
    let observe = trace.iter().rposition(|t| *t == "observe").unwrap();
    assert_eq!(trace[observe - 1], "cards hidden", "{trace:?}");
    assert_eq!(rig.state().await, SessionState::Running);
}

#[tokio::test]
async fn a_question_mid_task_takes_a_spoken_option_or_the_users_own_words() {
    let rig = rig().await;
    holding(&rig).await;
    rig.hear("April");
    until("the answer", || !rig.card_results().is_empty()).await;
    assert_eq!(rig.card_results()[0].1, json!({"answer": "B", "option": "April, Globex"}));

    let rig = self::rig().await;
    holding(&rig).await;
    rig.hear("Claude, the one I sent Dana yesterday");
    until("the answer", || !rig.card_results().is_empty()).await;
    assert_eq!(
        rig.card_results()[0].1,
        json!({"answer": null, "said": "the one I sent Dana yesterday"})
    );
    assert!(rig.cards.log().contains(&"remove c1".to_string()));
    // Words to Claude while it waits never start a second command.
    assert_eq!(rig.texts().len(), 1);
}

#[tokio::test]
async fn a_question_mid_task_ignores_the_room() {
    let rig = rig().await;
    holding(&rig).await;
    rig.hear("did anyone see my keys this morning");
    settle().await;
    assert!(rig.card_results().is_empty());
    assert_eq!(rig.texts().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn nobody_answers_in_ninety_seconds_and_claude_hears_so() {
    let rig = rig().await;
    holding(&rig).await;
    tokio::time::sleep(Duration::from_secs(89)).await;
    settle().await;
    assert!(rig.card_results().is_empty());
    tokio::time::sleep(Duration::from_secs(2)).await;
    until("no answer", || !rig.card_results().is_empty()).await;
    assert_eq!(rig.card_results()[0].1, json!({"answer": null}));
    assert!(rig.cards.log().contains(&"remove c1".to_string()));
    // The turn goes on, with its own deadline again.
    assert_eq!(rig.state().await, SessionState::Running);
}

#[tokio::test]
async fn claude_removing_its_own_question_ends_the_wait() {
    let rig = rig().await;
    holding(&rig).await;
    rig.cards.remove("c1");
    until("no answer", || !rig.card_results().is_empty()).await;
    assert_eq!(rig.card_results()[0].1, json!({"answer": null}));
}

#[tokio::test]
async fn without_wake_words_speech_while_claude_waits_is_the_answer_not_a_barge_in() {
    let rig = rig_with(true, false).await;
    holding(&rig).await;
    rig.hear("the April one");
    until("the answer", || !rig.card_results().is_empty()).await;
    assert_eq!(rig.card_results()[0].1, json!({"answer": "B", "option": "April, Globex"}));
    assert_eq!(rig.state().await, SessionState::Running);
}

// ---- Clearing ----

#[tokio::test]
async fn a_new_command_clears_the_cards() {
    let rig = rig().await;
    rig.command("what time is it in Tokyo").await;
    rig.reply("It is 3 a.m. in Tokyo.");
    until("the card", || !rig.cards.live().is_empty()).await;
    ready(&rig).await;
    rig.command("and in Paris").await;
    assert!(rig.cards.live().is_empty());
    assert_eq!(rig.cards.log().last().unwrap(), "command started");
}

#[tokio::test]
async fn stop_and_new_conversation_clear_the_cards() {
    let rig = rig().await;
    rig.command("what time is it in Tokyo").await;
    rig.reply("It is 3 a.m. in Tokyo.");
    until("the card", || !rig.cards.live().is_empty()).await;
    ready(&rig).await;
    rig.control
        .reset_session(SessionResetReason::UserRequested)
        .await
        .unwrap();
    assert!(rig.cards.live().is_empty());
    assert_eq!(rig.cards.log().last().unwrap(), "clear");

    let rig = self::rig().await;
    holding(&rig).await;
    rig.control.stop().await.unwrap();
    until("the stop", || rig.cards.log().contains(&"clear".to_string())).await;
    assert!(rig.cards.live().is_empty());
}

#[tokio::test]
async fn claude_clears_its_cards() {
    let rig = rig().await;
    rig.command("rename the photos").await;
    rig.card("k1", json!({"text": "Renaming…"}));
    until("the card", || rig.card_results().len() == 1).await;
    rig.card("k2", json!({"remove": "all"}));
    until("the clear", || rig.card_results().len() == 2).await;
    assert!(rig.cards.live().is_empty());
}

#[tokio::test]
async fn escape_pauses_and_takes_the_cards_down() {
    let rig = rig().await;
    holding(&rig).await;
    rig.io().physical(InputKind::Key {
        key: "Escape".into(),
        pressed: true,
    });
    until("the pause", || rig.cards.log().contains(&"clear".to_string())).await;
    assert_eq!(rig.state().await, SessionState::Paused);
}

#[tokio::test]
async fn the_mouse_after_a_reply_and_mute_leave_the_cards_up() {
    let rig = rig().await;
    rig.command("what time is it in Tokyo").await;
    rig.reply("It is 3 a.m. in Tokyo.");
    until("the card", || !rig.cards.live().is_empty()).await;
    ready(&rig).await;
    rig.io().physical(InputKind::Motion { dx: 40.0, dy: 9.0 });
    rig.io().physical(InputKind::Button {
        button: MouseButton::Left,
        pressed: true,
        on_overlay: false,
    });
    rig.control.set_muted(true).await.unwrap();
    settle().await;
    assert_eq!(rig.cards.live(), ["c1"]);
    let log = rig.cards.log();
    let shown = log.iter().position(|l| l.starts_with("show c1")).unwrap();
    assert_eq!(log.len(), shown + 1, "{log:?}");
}

#[tokio::test]
async fn compacting_on_request_is_a_command_and_clears_the_cards() {
    let rig = rig().await;
    rig.command("what time is it in Tokyo").await;
    rig.reply("It is 3 a.m. in Tokyo.");
    until("the card", || !rig.cards.live().is_empty()).await;
    ready(&rig).await;
    let _ = rig.control.command("compact".into()).await;
    until("the clear", || rig.cards.live().is_empty()).await;
}

// ---- Early start ----

/// Speculation on: a speculative turn opens on the interim words.
async fn speculating() -> Rig {
    let rig = rig_tuned(true, true, |c| {
        c.early_start = EarlyStartMode::Speculate;
        c.interim_ms = 0;
    })
    .await;
    rig.io().steer.store(true, Ordering::Relaxed);
    rig.recorder.recognition.push(Ok(SpeechStarted));
    rig.recorder.recognition.push(Ok(Partial(" Claude, open".into())));
    until("the prefetch", || rig.io().captures.load(Ordering::Relaxed) == 1).await;
    settle().await;
    rig.recorder.recognition.push(Ok(Partial(" Claude, open Editor".into())));
    until("the speculative turn", || rig.texts().len() == 1).await;
    rig.card("k1", json!({"text": "Opening Editor…"}));
    settle().await;
    assert!(rig.cards.shown().is_empty(), "no card before the final words");
    assert!(rig.card_results().is_empty());
    rig
}

#[tokio::test]
async fn a_card_planned_on_interim_words_shows_once_the_final_words_keep_them() {
    let rig = speculating().await;
    rig.recorder.recognition.push(Ok(Final(" Claude, open Editor.".into())));
    until("the card", || !rig.card_results().is_empty()).await;
    assert_eq!(rig.cards.shown(), ["show c1 message: Opening Editor…"]);
    assert!(!rig.card_results()[0].2);
    rig.reply("Editor is open.");
    until("the reply", || rig.cards.shown().len() == 2).await;
    assert_eq!(rig.cards.shown()[1], "show c2 message: Editor is open.");
}

#[tokio::test]
async fn a_card_planned_on_interim_words_the_final_words_change_is_never_shown() {
    let rig = speculating().await;
    rig.recorder.recognition.push(Ok(Final(" Claude, close Safari.".into())));
    until("the refusal", || !rig.card_results().is_empty()).await;
    assert!(rig.cards.shown().is_empty(), "{:?}", rig.cards.log());
    let (id, result, is_error) = rig.card_results()[0].clone();
    assert_eq!(id, "k1");
    assert!(is_error && result["error"].as_str().unwrap().starts_with("Not shown"));
}

#[test]
fn reply_cards_is_a_control_setting_on_by_default() {
    use deskdive::config::AppConfig;
    let parse = |line: &str| {
        toml::from_str::<AppConfig>(&format!("version = 1\n[routing]\n[control]\n{line}\n"))
    };
    assert!(parse("").unwrap().control.reply_cards);
    assert!(parse("reply_cards = true").unwrap().control.reply_cards);
    assert!(!parse("reply_cards = false").unwrap().control.reply_cards);
    assert!(parse("reply_cards = \"no\"").is_err());
    // The default is not written out; off is.
    let mut config = parse("").unwrap();
    assert!(!toml::to_string(&config).unwrap().contains("reply_cards"));
    config.control.reply_cards = false;
    assert!(toml::to_string(&config).unwrap().contains("reply_cards = false"));
}

#[test]
fn the_claude_agent_route_shows_replies_as_cards_unless_turned_off() {
    use deskdive::{
        config::{AppConfig, EnvFileStore},
        models::routing::build_models_for_app,
    };
    let home = tempfile::tempdir().unwrap();
    for (line, on) in [("", true), ("reply_cards = false", false)] {
        let app = AppConfig::from_toml_str(&format!(
            "version=1\n[control]\n{line}\n[routing]\nbrain='claude'\n[providers.claude]\nkind='claude-agent'\n"
        ))
        .unwrap();
        let models = build_models_for_app(&app, &EnvFileStore::new(home.path().join("env"))).unwrap();
        assert_eq!(models.brain.replies_as_cards(), on, "{line:?}");
    }
    // Other brains were never told about cards.
    let app = AppConfig::from_toml_str(
        "version=1\n[routing]\nbrain='peer'\n[providers.peer]\nkind='vllm'\nprotocol='openai-chat'\nmodel='fixture'\nendpoint='http://127.0.0.1:9/v1'",
    )
    .unwrap();
    let models = build_models_for_app(&app, &EnvFileStore::new(home.path().join("env"))).unwrap();
    assert!(!models.brain.replies_as_cards());
}

#[tokio::test]
async fn a_question_cut_short_by_a_pause_is_dropped_and_continue_carries_the_command_on() {
    let rig = rig().await;
    holding(&rig).await;
    rig.io().physical(InputKind::Key {
        key: "Escape".into(),
        pressed: true,
    });
    until("the pause", || rig.cards.log().contains(&"clear".to_string())).await;
    rig.hear("Claude, continue");
    until("the continuation", || rig.texts().len() == 2).await;
    assert!(rig.texts()[1].contains("send the invoice"), "{:?}", rig.texts());
    // The stopped call gets no late answer, even from a click in flight.
    let _ = rig.cards.events.send(CardEvent::Chosen {
        id: "c1".into(),
        index: 0,
        option: "March, Acme".into(),
        by: ChosenBy::Click,
    });
    settle().await;
    assert!(rig.card_results().is_empty());
    assert_eq!(rig.texts().len(), 2);
}
