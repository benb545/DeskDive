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
    desktop::{InputKind, MouseButton},
    models::{BrainInput, LocalDecider, ModelBundle, SpeechEvent::*},
};
use tokio::time::timeout;

use support::*;

async fn control_with(recorder: &Arc<Recorder>, mode: EarlyStartMode) -> ControlHandle {
    let io = &recorder.io;
    start_control(
        ControlConfig {
            wake_enabled: true,
            wake_words: vec!["claude".into()],
            early_start: mode,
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
