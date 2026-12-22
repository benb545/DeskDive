//! Fork: what the pointer does to a running command.
#[path = "control_support.rs"]
#[allow(dead_code, unused_imports)]
mod support;

use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

use deskdive::{
    control::*,
    desktop::{InputKind, MouseButton},
    models::{BrainEvent, BrainInput, LocalDecider, ModelBundle, SpeechEvent::*},
    overlay::HudCueKind,
};
use support::*;
use tokio::time::timeout;

async fn voice_control(
    recorder: &Arc<Recorder>,
    tune: impl FnOnce(&mut ControlConfig),
) -> ControlHandle {
    let io = &recorder.io;
    let mut config = ControlConfig {
        wake_enabled: true,
        wake_words: vec!["claude".into()],
        ..config()
    };
    tune(&mut config);
    start_control(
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
    )
    .await
    .unwrap()
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    timeout(Duration::from_secs(2), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn state_is(control: &ControlHandle, state: SessionState) {
    timeout(Duration::from_secs(2), async {
        while control.status().await.unwrap().state != state {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {state:?}"));
}

fn texts(io: &Harness) -> Vec<String> {
    io.brain_inputs
        .lock()
        .unwrap()
        .iter()
        .filter_map(|i| match i {
            BrainInput::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn nudge(io: &Harness) {
    io.physical(InputKind::Motion { dx: 9.0, dy: 2.0 });
}

fn notices(recorder: &Recorder) -> Vec<String> {
    recorder
        .cues
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match &c.kind {
            HudCueKind::Notice(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    /// Paused while the screenshot was taken: the brain never got the words.
    BeforeTheTurn,
    /// The brain is thinking, no tool call yet.
    BeforeAToolCall,
    /// The brain's first action ran.
    AfterAnAction,
}

/// A spoken command running to `case`, in a session tuned by `tune`.
async fn running(
    recorder: &Arc<Recorder>,
    case: Case,
    tune: impl FnOnce(&mut ControlConfig),
) -> ControlHandle {
    let io = &recorder.io;
    let control = voice_control(recorder, tune).await;
    io.stall_capture
        .store(case == Case::BeforeTheTurn, Ordering::Relaxed);
    recorder.recognition.push(Ok(SpeechStarted));
    recorder
        .recognition
        .push(Ok(Final(" Claude, open the file.".into())));
    state_is(&control, SessionState::Running).await;
    if case != Case::BeforeTheTurn {
        until("the turn", || !texts(io).is_empty()).await;
    }
    if case == Case::AfterAnAction {
        let envelope = envelope(&control.status().await.unwrap());
        io.brains
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .1
            .unbounded_send(BrainEvent::Update {
                envelope,
                update: Update::Ready(Action::Text("x".into())),
            })
            .unwrap();
        until("the action", || !io.applied.lock().unwrap().is_empty()).await;
    }
    control
}

const CONTINUE: &str = "(The user paused you by moving the mouse and now asks you to continue. Carry on with their request: \"open the file.\". The screen may have changed since; look before you act.)";

/// The three commands lost live: a nudge of 9 px paused each. The Pill says
/// why without an error look, and Resume or "Claude, continue" carries the
/// command on: started again if the brain never had it, continued if it did.
#[tokio::test]
async fn a_nudge_pauses_with_a_reason_and_the_command_carries_on() {
    for case in [
        Case::BeforeTheTurn,
        Case::BeforeAToolCall,
        Case::AfterAnAction,
    ] {
        for by_voice in [false, true] {
            let recorder = Recorder::listening(false);
            let io = &recorder.io;
            let control = running(&recorder, case, |_| {}).await;
            let before = texts(io);
            nudge(io);
            state_is(&control, SessionState::Paused).await;
            io.stall_capture.store(false, Ordering::Relaxed);
            assert_eq!(
                notices(&recorder),
                ["You moved the mouse. Say \u{201c}Claude, continue\u{201d}"],
                "{case:?}"
            );
            assert_eq!(
                *recorder.outcomes.lock().unwrap(),
                [CommandOutcome::Cancelled],
                "{case:?}"
            );
            assert_eq!(
                recorder.shown.lock().unwrap().last().unwrap().0.pill,
                deskdive::overlay::PillState::Paused
            );
            if by_voice {
                recorder.recognition.push(Ok(SpeechStarted));
                recorder
                    .recognition
                    .push(Ok(Final(" Claude, continue.".into())));
            } else {
                control.resume().await.unwrap();
            }
            until("the command again", || texts(io).len() > before.len()).await;
            let expected = if case == Case::BeforeTheTurn {
                "open the file."
            } else {
                CONTINUE
            };
            assert_eq!(
                texts(io)[before.len()..],
                [expected],
                "{case:?} by voice {by_voice}"
            );
            assert_eq!(control.status().await.unwrap().state, SessionState::Running);
        }
    }
}

#[tokio::test]
async fn another_command_replaces_the_paused_one() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = running(&recorder, Case::BeforeAToolCall, |_| {}).await;
    nudge(io);
    state_is(&control, SessionState::Paused).await;
    recorder.recognition.push(Ok(SpeechStarted));
    recorder
        .recognition
        .push(Ok(Final(" Claude, open mail.".into())));
    until("the new command", || texts(io).len() == 2).await;
    assert_eq!(texts(io), ["open the file.", "open mail."]);
    // Paused again by a click: only the new command is kept.
    io.physical(InputKind::Button {
        button: MouseButton::Left,
        pressed: true,
        on_overlay: false,
    });
    state_is(&control, SessionState::Paused).await;
    assert_eq!(
        notices(&recorder).last().unwrap(),
        "You clicked. Say \u{201c}Claude, continue\u{201d}"
    );
    control.resume().await.unwrap();
    until("the continuation", || texts(io).len() == 3).await;
    assert!(
        texts(io)[2].contains("by clicking") && texts(io)[2].contains("\"open mail.\""),
        "{:?}",
        texts(io)
    );
}

#[tokio::test]
async fn deliberate_mode_ignores_a_bump_and_a_settling_hand_but_not_a_reach() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = running(&recorder, Case::BeforeAToolCall, |c| {
        c.pointer_takeover = deskdive::config::PointerTakeover::Deliberate;
    })
    .await;
    // The live bumps: single deltas of 8 to 10 px.
    for (dx, dy) in [(9.0, 2.0), (-8.0, 3.0), (10.0, 0.0)] {
        io.physical(InputKind::Motion { dx, dy });
    }
    // A hand settling: small deltas back and forth.
    for i in 0..30 {
        let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
        io.physical(InputKind::Motion {
            dx: 7.0 * sign,
            dy: 4.0 * sign,
        });
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(control.status().await.unwrap().state, SessionState::Running);
    assert!(notices(&recorder).is_empty());
    // Reaching across the screen.
    for _ in 0..6 {
        io.physical(InputKind::Motion { dx: 30.0, dy: 6.0 });
    }
    state_is(&control, SessionState::Paused).await;
    assert_eq!(
        notices(&recorder),
        ["You moved the mouse. Say \u{201c}Claude, continue\u{201d}"]
    );
}

/// In every mode a click, a key, a scroll and Escape pause; in `never` the
/// pointer alone does not.
#[tokio::test]
async fn buttons_keys_scroll_and_escape_pause_in_every_mode() {
    use deskdive::config::PointerTakeover::*;
    let inputs = [
        (
            InputKind::Button {
                button: MouseButton::Left,
                pressed: true,
                on_overlay: false,
            },
            "You clicked",
        ),
        (
            InputKind::Key {
                key: "a".into(),
                pressed: true,
            },
            "You pressed a key",
        ),
        (InputKind::Scroll { delta: -3 }, "You scrolled"),
        (
            InputKind::Key {
                key: "Escape".into(),
                pressed: true,
            },
            "You pressed Escape",
        ),
    ];
    for mode in [Any, Deliberate, Never] {
        for (input, said) in &inputs {
            let recorder = Recorder::listening(false);
            let io = &recorder.io;
            let control = running(&recorder, Case::BeforeAToolCall, |c| {
                c.pointer_takeover = mode
            })
            .await;
            if mode == Never {
                for _ in 0..20 {
                    io.physical(InputKind::Motion { dx: 40.0, dy: 10.0 });
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                assert_eq!(control.status().await.unwrap().state, SessionState::Running);
            }
            io.physical(input.clone());
            state_is(&control, SessionState::Paused).await;
            let notice = notices(&recorder);
            assert_eq!(notice.len(), 1, "{mode:?} {said}");
            assert_eq!(
                notice[0],
                format!("{said}. Say \u{201c}Claude, continue\u{201d}")
            );
            assert_eq!(
                *recorder.outcomes.lock().unwrap(),
                [CommandOutcome::Cancelled]
            );
        }
    }
}

/// Fork: a drag that starts on DeskDive's own windows (the Pill, Jupie's
/// orb, the quick panel, a card) moves that window, in every mode. Motion
/// after the button is let go counts as before.
#[tokio::test]
async fn a_drag_that_starts_on_the_overlay_is_not_a_takeover() {
    use deskdive::config::PointerTakeover::*;
    let press = |button, pressed, on_overlay| InputKind::Button {
        button,
        pressed,
        on_overlay,
    };
    for mode in [Any, Deliberate] {
        let recorder = Recorder::listening(false);
        let io = &recorder.io;
        let control = running(&recorder, Case::BeforeAToolCall, |c| {
            c.pointer_takeover = mode
        })
        .await;
        // Pressed on the orb and dragged across the screen.
        io.physical(press(MouseButton::Left, true, true));
        for _ in 0..12 {
            io.physical(InputKind::Motion { dx: 40.0, dy: 10.0 });
        }
        // A second button pressed and let go on the way keeps the drag.
        io.physical(press(MouseButton::Right, true, true));
        io.physical(press(MouseButton::Right, false, false));
        for _ in 0..12 {
            io.physical(InputKind::Motion { dx: -40.0, dy: 10.0 });
        }
        // Released away from where it started.
        io.physical(press(MouseButton::Left, false, false));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            control.status().await.unwrap().state,
            SessionState::Running,
            "{mode:?}"
        );
        assert!(notices(&recorder).is_empty(), "{mode:?}");
        // Let go: the hand moving on takes the desktop back as before.
        for _ in 0..6 {
            io.physical(InputKind::Motion { dx: 30.0, dy: 6.0 });
        }
        state_is(&control, SessionState::Paused).await;
        assert_eq!(
            notices(&recorder),
            ["You moved the mouse. Say \u{201c}Claude, continue\u{201d}"],
            "{mode:?}"
        );
    }
    // A press elsewhere is a click, and the drag it starts still pauses.
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = running(&recorder, Case::BeforeAToolCall, |_| {}).await;
    io.physical(press(MouseButton::Left, true, false));
    state_is(&control, SessionState::Paused).await;
    assert_eq!(
        notices(&recorder),
        ["You clicked. Say \u{201c}Claude, continue\u{201d}"]
    );
}

/// A press on the overlay whose release went missing does not hold off
/// takeovers for good: the next press elsewhere ends it.
#[tokio::test]
async fn a_lost_release_ends_at_the_next_press() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = running(&recorder, Case::BeforeAToolCall, |_| {}).await;
    io.physical(InputKind::Button {
        button: MouseButton::Left,
        pressed: true,
        on_overlay: true,
    });
    io.physical(InputKind::Button {
        button: MouseButton::Left,
        pressed: true,
        on_overlay: false,
    });
    state_is(&control, SessionState::Paused).await;
    control.resume().await.unwrap();
    state_is(&control, SessionState::Running).await;
    nudge(io);
    state_is(&control, SessionState::Paused).await;
    assert_eq!(
        notices(&recorder).last().unwrap(),
        "You moved the mouse. Say \u{201c}Claude, continue\u{201d}"
    );
}

#[test]
fn pointer_takeover_is_a_control_setting() {
    use deskdive::config::{AppConfig, PointerTakeover};
    let parse = |line: &str| {
        toml::from_str::<AppConfig>(&format!("version = 1\n[routing]\n[control]\n{line}\n"))
    };
    assert_eq!(
        parse("").unwrap().control.pointer_takeover,
        PointerTakeover::Any
    );
    for (value, mode) in [
        ("any", PointerTakeover::Any),
        ("deliberate", PointerTakeover::Deliberate),
        ("never", PointerTakeover::Never),
    ] {
        let config = parse(&format!("pointer_takeover = \"{value}\"")).unwrap();
        assert_eq!(config.control.pointer_takeover, mode);
        assert_eq!(ControlConfig::from(&config).pointer_takeover, mode);
    }
    assert!(parse("pointer_takeover = \"sometimes\"").is_err());
}

/// Without wake words the Pill points at Resume. A command from an MCP
/// client is not kept: the client hears that it was cancelled and decides.
#[tokio::test]
async fn without_wake_words_resume_carries_on_and_client_commands_are_not_kept() {
    let recorder = Recorder::listening(false);
    let io = &recorder.io;
    let control = voice_control(&recorder, |c| c.wake_enabled = false).await;
    control.command("open the file".into()).await.unwrap();
    until("the turn", || !texts(io).is_empty()).await;
    nudge(io);
    state_is(&control, SessionState::Paused).await;
    assert_eq!(
        notices(&recorder),
        ["You moved the mouse. Press Resume to go on"]
    );
    control.resume().await.unwrap();
    until("the continuation", || texts(io).len() == 2).await;
    assert!(
        texts(io)[1].contains("\"open the file\""),
        "{:?}",
        texts(io)
    );

    let client = control.clone();
    let mcp = tokio::spawn(async move {
        client
            .command_with_origin(CommandOrigin::Mcp, "open mail".into())
            .await
    });
    until("the client's turn", || texts(io).len() == 3).await;
    nudge(io);
    state_is(&control, SessionState::Paused).await;
    assert_eq!(notices(&recorder).last().unwrap(), "You moved the mouse.");
    assert!(!matches!(mcp.await.unwrap(), Ok(CommandOutcome::Completed)));
    control.resume().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(texts(io).len(), 3);
    // Back to listening, with nothing running.
    assert_eq!(control.status().await.unwrap().state, SessionState::Listening);
}
