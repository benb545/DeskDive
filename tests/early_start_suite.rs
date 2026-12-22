//! Fork: `[control.early_start]`. Work started before the user has finished
//! speaking must be invisible until the final transcript, reused only while
//! it still holds, and absent when the option is off.
#[path = "control_support.rs"]
pub mod support;

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use deskdive::{
    config::EarlyStartMode,
    control::*,
    desktop::{InputKind, MouseButton, Primitive},
    models::{BrainEvent, BrainInput, LocalDecider, ModelBundle, SpeechEvent::*},
};
use tokio::time::timeout;

use support::*;

async fn control_with(recorder: &Arc<Recorder>, mode: EarlyStartMode) -> ControlHandle {
    control_tuned(recorder, mode, 0).await
}

async fn control_tuned(recorder: &Arc<Recorder>, mode: EarlyStartMode, interim_ms: u64) -> ControlHandle {
    let io = &recorder.io;
    start_control(
        ControlConfig {
            wake_enabled: true,
            wake_words: vec!["claude".into()],
            early_start: mode,
            interim_ms,
            ..config()
        },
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
    )
    .await
    .unwrap()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    timeout(Duration::from_secs(2), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

fn texts(io: &Harness) -> Vec<String> {
    io.brain_inputs
        .lock()
        .unwrap()
        .iter()
        .filter_map(|input| match input {
            BrainInput::Text(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn captures(io: &Harness) -> u64 {
    io.captures.load(Ordering::Relaxed)
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn an_addressed_interim_prefetches_the_screenshot_the_command_then_uses() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let _control = control_with(&recorder, EarlyStartMode::Prepare).await;
    recorder.recognition.push(Ok(SpeechStarted));
    recorder
        .recognition
        .push(Ok(Partial(" Claude, click".into())));
    until("the prefetch", || captures(io) == 1).await;
    assert_eq!(io.prewarms.load(Ordering::Relaxed), 1);
    // A later interim of the same utterance neither restarts nor retakes.
    recorder
        .recognition
        .push(Ok(Partial(" Claude, click Save".into())));
    settle().await;
    assert_eq!((captures(io), io.prewarms.load(Ordering::Relaxed)), (1, 1));
    recorder
        .recognition
        .push(Ok(Final(" Claude, click Save.".into())));
    until("the prompt", || texts(io) == ["click Save."]).await;
    settle().await;
    assert_eq!(
        captures(io),
        1,
        "the command reused the prefetched screenshot"
    );
    let inputs = io.brain_inputs.lock().unwrap();
    assert!(
        inputs
            .iter()
            .any(|input| matches!(input, BrainInput::Observation { observation, .. } if observation.observation_id == 1)),
        "the prompt carries the prefetched frame"
    );
}

#[tokio::test]
async fn off_by_default_nothing_happens_before_the_final_transcript() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let _control = control_with(&recorder, EarlyStartMode::Off).await;
    recorder.recognition.push(Ok(SpeechStarted));
    recorder
        .recognition
        .push(Ok(Partial(" Claude, click".into())));
    settle().await;
    assert_eq!((captures(io), io.prewarms.load(Ordering::Relaxed)), (0, 0));
    recorder
        .recognition
        .push(Ok(Final(" Claude, click Save.".into())));
    until("the prompt", || texts(io) == ["click Save."]).await;
    settle().await;
    assert_eq!(captures(io), 1);
}

#[tokio::test]
async fn unaddressed_or_paused_speech_prefetches_nothing() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = control_with(&recorder, EarlyStartMode::Prepare).await;
    recorder.recognition.push(Ok(SpeechStarted));
    recorder
        .recognition
        .push(Ok(Partial(" open the settings".into())));
    recorder
        .recognition
        .push(Ok(Final(" open the settings window.".into())));
    recorder.recognition.push(Ok(SpeechEnded));
    settle().await;
    assert_eq!((captures(io), io.prewarms.load(Ordering::Relaxed)), (0, 0));
    control.pause().await.unwrap();
    recorder.recognition.push(Ok(SpeechStarted));
    recorder
        .recognition
        .push(Ok(Partial(" Claude, click".into())));
    settle().await;
    assert_eq!((captures(io), io.prewarms.load(Ordering::Relaxed)), (0, 0));
}

#[tokio::test]
async fn a_click_after_the_prefetch_makes_the_command_capture_again() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let _control = control_with(&recorder, EarlyStartMode::Prepare).await;
    recorder.recognition.push(Ok(SpeechStarted));
    recorder
        .recognition
        .push(Ok(Partial(" Claude, click".into())));
    until("the prefetch", || captures(io) == 1).await;
    io.physical(InputKind::Button {
        button: MouseButton::Left,
        pressed: true,
        on_overlay: false,
    });
    settle().await;
    recorder
        .recognition
        .push(Ok(Final(" Claude, click Save.".into())));
    until("the prompt", || texts(io) == ["click Save."]).await;
    settle().await;
    assert_eq!(captures(io), 2);
}

#[tokio::test(start_paused = true)]
async fn a_prefetch_older_than_two_seconds_is_taken_again() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let _control = control_with(&recorder, EarlyStartMode::Prepare).await;
    recorder.recognition.push(Ok(SpeechStarted));
    recorder
        .recognition
        .push(Ok(Partial(" Claude, click".into())));
    until("the prefetch", || captures(io) == 1).await;
    tokio::time::sleep(Duration::from_millis(2100)).await;
    recorder
        .recognition
        .push(Ok(Final(" Claude, click Save.".into())));
    until("the prompt", || texts(io) == ["click Save."]).await;
    settle().await;
    assert_eq!(captures(io), 2);
}

/// Log lines of one target, recorded on this thread.
#[derive(Clone, Default)]
struct Lines(Arc<std::sync::Mutex<Vec<String>>>, &'static str);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Lines {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Message<'a>(&'a mut String);
        impl tracing::field::Visit for Message<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    *self.0 = format!("{value:?}");
                } else {
                    self.0.push_str(&format!(" {}={value:?}", field.name()));
                }
            }
        }
        if event.metadata().target() == self.1 {
            let mut line = String::new();
            event.record(&mut Message(&mut line));
            self.0.lock().unwrap().push(line);
        }
    }
}

impl Lines {
    fn watch(target: &'static str) -> (Self, tracing::subscriber::DefaultGuard) {
        use tracing_subscriber::layer::SubscriberExt;
        let lines = Self(Arc::default(), target);
        let guard =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(lines.clone()));
        (lines, guard)
    }

    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn each_voice_command_writes_one_timeline_line_when_it_finishes() {
    let (lines, _guard) = Lines::watch("deskdive::control::owner::timeline");
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = control_with(&recorder, EarlyStartMode::Off).await;
    recorder.recognition.push(Ok(SpeechStarted));
    recorder
        .recognition
        .push(Ok(Partial(" Claude, click".into())));
    recorder
        .recognition
        .push(Ok(Final(" Claude, click Save.".into())));
    until("the prompt", || texts(io) == ["click Save."]).await;
    assert!(lines.all().is_empty(), "written when the command finishes");
    io.brains.lock().unwrap()[0]
        .1
        .unbounded_send(deskdive::models::BrainEvent::Finished)
        .unwrap();
    until("the timeline", || !lines.all().is_empty()).await;
    let all = lines.all();
    assert_eq!(all.len(), 1, "{all:?}");
    let line = &all[0];
    for part in [
        "Voice command timeline utt=1 speech_start=0 first_interim=+",
        " interims=1 ",
        " final=+",
        " turn_start=+",
        " first_tool_call=- first_action=- speculative=no outcome=Completed",
    ] {
        assert!(line.contains(part), "{part:?} in {line}");
    }
    // Unaddressed speech writes none.
    recorder.recognition.push(Ok(SpeechStarted));
    recorder.recognition.push(Ok(Final(" thanks a lot".into())));
    recorder.recognition.push(Ok(SpeechEnded));
    settle().await;
    assert_eq!(lines.all().len(), 1);
    assert_eq!(
        control.status().await.unwrap().state,
        SessionState::Listening
    );
}

// ---------------------------------------------------------------- speculate

/// A brain that takes steered words, in `speculate` mode, with the screenshot
/// of the first addressed interim already taken.
async fn speculating(recorder: &Arc<Recorder>, interim_ms: u64) -> ControlHandle {
    let io = &recorder.io;
    io.steer.store(true, Ordering::Relaxed);
    let control = control_tuned(recorder, EarlyStartMode::Speculate, interim_ms).await;
    recorder.recognition.push(Ok(SpeechStarted));
    recorder.recognition.push(Ok(Partial(" Claude, open".into())));
    until("the prefetch", || captures(io) == 1).await;
    settle().await;
    control
}

fn brain(io: &Harness, event: BrainEvent) {
    io.brains.lock().unwrap().last().unwrap().1.unbounded_send(event).unwrap();
}

async fn ask(io: &Harness, control: &ControlHandle, update: Update) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mut envelope = envelope(&control.status().await.unwrap());
    envelope.command_id = format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let id = envelope.command_id.clone();
    brain(io, BrainEvent::Update { envelope, update });
    id
}

fn steers(io: &Harness) -> Vec<String> {
    io.brain_inputs
        .lock()
        .unwrap()
        .iter()
        .filter_map(|input| match input {
            BrainInput::Steer(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// Tool results in the order the brain got them, with their status.
fn results(io: &Harness) -> Vec<(String, &'static str)> {
    io.brain_inputs
        .lock()
        .unwrap()
        .iter()
        .filter_map(|input| match input {
            BrainInput::ToolResult { command_id, result } => Some((
                command_id.clone(),
                match result {
                    ResultMsg::Nack { .. } => "not run",
                    ResultMsg::Failed(_) => "failed",
                    _ => "ran",
                },
            )),
            _ => None,
        })
        .collect()
}

fn applied(io: &Harness) -> Vec<Primitive> {
    io.applied.lock().unwrap().iter().map(|(_, p)| p.clone()).collect()
}

fn typing(text: &str) -> Update {
    Update::Ready(Action::Text(text.into()))
}

fn focus(target: &str) -> Update {
    Update::SemanticAction {
        intent: "focus_window".into(),
        target: target.into(),
        expected_effect: "focused".into(),
    }
}

#[tokio::test]
async fn speculate_starts_on_interim_words_and_runs_held_calls_when_the_final_matches() {
    let (lines, _guard) = Lines::watch("deskdive::control::owner::timeline");
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = speculating(&recorder, 0).await;
    recorder.recognition.push(Ok(Partial(" Claude, write hello".into())));
    until("the speculative turn", || texts(io).len() == 1).await;
    let prompt = &texts(io)[0];
    assert!(prompt.starts_with("(interim)") && prompt.contains("\"write hello\""), "{prompt}");
    let id = ask(io, &control, typing("hello")).await;
    settle().await;
    // Nothing on screen, nothing shown, nothing answered.
    assert!(applied(io).is_empty());
    assert!(results(io).is_empty());
    assert_eq!(control.status().await.unwrap().state, SessionState::Listening);
    assert_eq!(captures(io), 1);
    recorder.recognition.push(Ok(Final(" Claude, write hello.".into())));
    until("the held call", || !applied(io).is_empty()).await;
    assert_eq!(applied(io), [Primitive::Text("hello".into())]);
    until("its result", || results(io) == [(id.clone(), "ran")]).await;
    assert!(steers(io).is_empty(), "the same words need no steer");
    assert_eq!(texts(io).len(), 1, "no second prompt");
    assert_eq!(control.status().await.unwrap().state, SessionState::Running);
    brain(io, BrainEvent::Finished);
    until("the timeline", || !lines.all().is_empty()).await;
    let line = &lines.all()[0];
    assert!(line.contains(" speculation=confirmed held=1 outcome=Completed"), "{line}");
}

#[tokio::test]
async fn final_words_that_extend_the_interim_are_steered_in_and_typing_waits_for_them() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = speculating(&recorder, 0).await;
    recorder.recognition.push(Ok(Partial(" Claude, open Editor".into())));
    until("the speculative turn", || texts(io).len() == 1).await;
    let focused = ask(io, &control, focus("Editor")).await;
    let typed = ask(io, &control, typing("draft")).await;
    settle().await;
    assert!(applied(io).is_empty() && results(io).is_empty());
    recorder
        .recognition
        .push(Ok(Final(" Claude, open Editor and type hello.".into())));
    until("both answers", || results(io).len() == 2).await;
    let steered = steers(io);
    assert_eq!(steered.len(), 1);
    assert!(
        steered[0].starts_with("(final)") && steered[0].contains("\"open Editor and type hello.\""),
        "{steered:?}"
    );
    // The steer comes first, then the refused typing, then the focus that ran.
    let inputs = io.brain_inputs.lock().unwrap().clone();
    let at = |wanted: &dyn Fn(&BrainInput) -> bool| inputs.iter().position(wanted).unwrap();
    let steer = at(&|i| matches!(i, BrainInput::Steer(_)));
    let refused = at(&|i| matches!(i, BrainInput::ToolResult { command_id, .. } if *command_id == typed));
    let ran = at(&|i| matches!(i, BrainInput::ToolResult { command_id, .. } if *command_id == focused));
    assert!(steer < refused && refused < ran, "{inputs:?}");
    assert_eq!(results(io), [(typed, "not run"), (focused, "ran")]);
    assert!(applied(io).is_empty(), "nothing was typed");
}

#[tokio::test]
async fn different_final_words_refuse_every_held_action() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = speculating(&recorder, 0).await;
    recorder.recognition.push(Ok(Partial(" Claude, open Editor".into())));
    until("the speculative turn", || texts(io).len() == 1).await;
    let focused = ask(io, &control, focus("Editor")).await;
    settle().await;
    recorder
        .recognition
        .push(Ok(Final(" Claude, close the editor.".into())));
    until("the answer", || results(io).len() == 1).await;
    assert_eq!(results(io), [(focused, "not run")]);
    assert_eq!(steers(io).len(), 1);
    assert_eq!(control.status().await.unwrap().state, SessionState::Running);
}

#[tokio::test]
async fn a_speculative_turn_without_a_command_ends_unseen() {
    for ending in ["unaddressed", "click", "silence"] {
        let recorder = Recorder::listening(false);
        let io = &recorder.io;
        let control = speculating(&recorder, 0).await;
        recorder.recognition.push(Ok(Partial(" Claude, write hello".into())));
        until("the speculative turn", || texts(io).len() == 1).await;
        ask(io, &control, typing("hello")).await;
        brain(io, BrainEvent::TextDelta("Typing hello.".into()));
        settle().await;
        let scenes = io.scenes.lock().unwrap().len();
        match ending {
            "unaddressed" => {
                recorder.recognition.push(Ok(Final(" never mind.".into())));
                recorder.recognition.push(Ok(SpeechEnded));
            }
            "click" => io.physical(InputKind::Button {
                button: MouseButton::Left,
                pressed: true,
                on_overlay: false,
            }),
            _ => recorder.recognition.push(Ok(SpeechEnded)),
        }
        settle().await;
        assert!(applied(io).is_empty(), "{ending}");
        assert_eq!(control.status().await.unwrap().state, SessionState::Listening, "{ending}");
        assert_eq!(io.scenes.lock().unwrap().len(), scenes, "nothing presented after {ending}");
        // The stream is gone: its late events reach nobody.
        assert!(io.brains.lock().unwrap().last().unwrap().1.is_closed(), "{ending}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_speculative_turn_without_a_final_in_twenty_seconds_is_dropped() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = speculating(&recorder, 0).await;
    recorder.recognition.push(Ok(Partial(" Claude, write hello".into())));
    until("the speculative turn", || texts(io).len() == 1).await;
    tokio::time::sleep(Duration::from_secs(21)).await;
    assert!(io.brains.lock().unwrap().last().unwrap().1.is_closed());
    // Dropped quietly: the session is not paused.
    assert_eq!(control.status().await.unwrap().state, SessionState::Listening);
}

#[tokio::test]
async fn speculation_needs_its_mode_a_steerable_brain_and_two_words() {
    // prepare mode, a brain that cannot be steered, one word of command.
    for (mode, steer, words) in [
        (EarlyStartMode::Prepare, true, " Claude, write hello"),
        (EarlyStartMode::Speculate, false, " Claude, write hello"),
        (EarlyStartMode::Speculate, true, " Claude, hello"),
    ] {
        let recorder = Recorder::listening(false);
        let io = &recorder.io;
        io.steer.store(steer, Ordering::Relaxed);
        let _control = control_with(&recorder, mode).await;
        recorder.recognition.push(Ok(SpeechStarted));
        recorder.recognition.push(Ok(Partial(" Claude, open".into())));
        until("the prefetch", || captures(io) == 1).await;
        settle().await;
        recorder.recognition.push(Ok(Partial(words.into())));
        settle().await;
        assert!(texts(io).is_empty(), "{mode:?} {steer} {words}");
    }
}

#[tokio::test]
async fn with_interims_while_speaking_it_starts_on_the_words_two_agree_on() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let _control = speculating(&recorder, 700).await;
    // "open" then "write hel": no word agreed yet.
    recorder.recognition.push(Ok(Partial(" Claude, write hel".into())));
    settle().await;
    assert!(texts(io).is_empty());
    recorder.recognition.push(Ok(Partial(" Claude, write hello and".into())));
    settle().await;
    assert!(texts(io).is_empty(), "only \"write\" agreed");
    recorder.recognition.push(Ok(Partial(" Claude, write hello and save".into())));
    until("the speculative turn", || texts(io).len() == 1).await;
    let prompt = &texts(io)[0];
    assert!(prompt.contains("\"write hello and\""), "{prompt}");
}

#[tokio::test]
async fn a_running_task_is_replaced_as_before_without_speculation() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    io.steer.store(true, Ordering::Relaxed);
    let control = control_with(&recorder, EarlyStartMode::Speculate).await;
    control.command("draw".into()).await.unwrap();
    until("the task", || texts(io) == ["draw"]).await;
    recorder.recognition.push(Ok(SpeechStarted));
    recorder.recognition.push(Ok(Partial(" Claude, write".into())));
    recorder.recognition.push(Ok(Partial(" Claude, write hello".into())));
    settle().await;
    assert_eq!(texts(io), ["draw"], "no speculation while a task runs");
    recorder.recognition.push(Ok(Final(" Claude, write hello.".into())));
    until("the new command", || texts(io) == ["draw", "write hello."]).await;
}

#[tokio::test]
async fn a_finished_speculative_turn_shows_its_answer_only_if_the_final_words_match() {
    for (heard, same) in [(" Claude, open Editor.", true), (" Claude, open Editor and write hello.", false)] {
        let recorder = Recorder::listening(false);
        let io = &recorder.io;
        let control = speculating(&recorder, 0).await;
        let mut events = control.events().await.unwrap();
        recorder.recognition.push(Ok(Partial(" Claude, open Editor".into())));
        until("the speculative turn", || texts(io).len() == 1).await;
        brain(io, BrainEvent::TextDelta("Editor is open.".into()));
        brain(io, BrainEvent::Finished);
        settle().await;
        assert_eq!(control.status().await.unwrap().state, SessionState::Listening);
        recorder.recognition.push(Ok(Final(heard.into())));
        settle().await;
        let mut said = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let SessionEvent::Text(text) = event {
                said.push(text);
            }
        }
        if same {
            assert_eq!(said, ["Editor is open."]);
            assert_eq!(texts(io).len(), 1);
        } else {
            assert!(said.is_empty(), "{said:?}");
            // The final words run as a turn of their own, in the same conversation.
            until("the final prompt", || texts(io).len() == 2).await;
            assert!(texts(io)[1].starts_with("(final)") && texts(io)[1].contains("write hello"));
            assert_eq!(io.brains.lock().unwrap().len(), 2);
        }
    }
}

#[tokio::test]
async fn a_held_call_the_brain_withdraws_is_neither_run_nor_answered() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = speculating(&recorder, 0).await;
    recorder.recognition.push(Ok(Partial(" Claude, write hello".into())));
    until("the speculative turn", || texts(io).len() == 1).await;
    let id = ask(io, &control, typing("hello")).await;
    let mut withdrawal = envelope(&control.status().await.unwrap());
    withdrawal.command_id = id;
    brain(io, BrainEvent::Update { envelope: withdrawal, update: Update::Cancelled("changed my mind".into()) });
    settle().await;
    recorder.recognition.push(Ok(Final(" Claude, write hello.".into())));
    settle().await;
    assert!(applied(io).is_empty());
    assert!(results(io).is_empty());
    assert_eq!(control.status().await.unwrap().state, SessionState::Running);
}
