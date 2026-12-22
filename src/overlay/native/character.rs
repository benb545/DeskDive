//! The Jupie face in the overlay worker: its place, its caption pill, and
//! what the character page is told. See `overlay::jupie`.

use super::*;
use crate::overlay::cards;
use crate::overlay::jupie::{self, CharacterFrame, Content, View, capsule, geometry, page};

impl NativeOverlay {
    /// Change Jupie's inputs from the owner's side. The worker wakes only
    /// while the face shows and `change` says something moved; a card told
    /// while it does not show is not spoken later.
    pub(super) fn character(&self, change: impl FnOnce(&mut jupie::Inputs) -> bool) {
        let mut inputs = self.shared.character.lock().unwrap();
        let moved = change(&mut inputs);
        if !inputs.active {
            (inputs.reply, inputs.reply_at) = (0, None);
        } else if moved {
            inputs.changed = true;
            drop(inputs);
            self.wake();
        }
    }
}

impl<S: Surfaces> Hud<S> {
    /// Whether the Jupie face shows: the style asks for it, the backend can
    /// host the page, and no other face is needed (typing a command, a
    /// review card, recording).
    fn jupie_applies(&self, state: &PillState, layout: &PillLayout) -> bool {
        self.windows.supports_character()
            && self.chrome.resolved_style(self.options.style) == HudStyle::Jupie
            && !self.chrome.compact
            && !matches!(state, PillState::Editing | PillState::Reviewing(_))
            && !matches!(self.context.presentation, HudPresentation::Trusted(_))
            && layout.card.is_none()
    }

    /// Lay out the Jupie face in place of the Pill, or tell the host to hide
    /// the page when another face shows.
    pub(super) fn configure_jupie(&mut self, state: &PillState, layout: &mut PillLayout) {
        let on = self.jupie_applies(state, layout);
        self.shared.character.lock().unwrap().active = on;
        if !on {
            layout.jupie = None;
            if self.character.shown {
                self.character.shown = false;
                self.character.last = None;
                self.character.painted = None;
                self.windows.set_character(CharacterFrame::hidden());
            }
            return;
        }
        if !self.character.shown {
            // Read once per appearance: it needs the main thread on macOS.
            self.character.reduce_motion = self.windows.reduce_motion();
        }
        let (dock, s) = (layout.host, layout.scale);
        let center = geometry::center_for(
            self.options.position.as_ref(),
            dock,
            s,
            self.options.top_offset,
        );
        if self.pointer.drag.is_none() {
            self.character.drag_offset.set(None);
        }
        // The caption keeps its side while the orb is dragged.
        let dragging = self.pointer.drag.as_ref().is_some_and(|d| d.moved);
        let side = match self.character.side {
            Some(side) if dragging => side,
            _ => geometry::side_for(center, dock),
        };
        self.character.side = Some(side);
        let (bounds, j) = geometry::layout(center, side, dock, s);
        layout.bounds = bounds;
        layout.orb = j.hit;
        layout.status = j.capsule(j.text_max).text;
        layout.editor = None;
        layout.stop = None;
        layout.resume = None;
        layout.confirm = None;
        layout.cancel = None;
        layout.jupie = Some(j);
    }

    /// The stored position for a dragged Jupie: the orb centre follows the
    /// pointer, onto the display under it.
    pub(super) fn jupie_drag(
        &self,
        layout: &PillLayout,
        (left, top): (i32, i32),
        pointer: (i32, i32),
    ) -> Option<crate::config::HudPosition> {
        let j = layout.jupie.as_ref()?;
        // Taken when the drag starts moving, before anything moves.
        let offset = match self.character.drag_offset.get() {
            Some(offset) => offset,
            None => {
                self.character.drag_offset.set(Some(j.center_offset()));
                j.center_offset()
            }
        };
        let displays = &self.renderer.displays;
        let target = displays
            .iter()
            .find(|d| d.bounds.contains(pointer.0, pointer.1))
            .or_else(|| displays.iter().find(|d| d.id == self.dock_id))?;
        let dock = target
            .work_area
            .and_then(|work| layout::intersection(target.bounds, work))
            .unwrap_or(target.bounds);
        // The display's layout scale, as Hud::layout gives it.
        let scale = (target.scale_factor as f32).clamp(0.5, 3.);
        let center = (left + offset.0, top + offset.1);
        Some(geometry::position_for(&target.id, center, dock, scale))
    }

    /// Move the HUD to a stored position and lay it out there.
    pub(super) fn move_to(&mut self, position: crate::config::HudPosition) -> ResultOf<()> {
        if self.options.position.as_ref() == Some(&position) {
            return Ok(());
        }
        self.options.position = Some(position);
        match self.scene.clone() {
            Some(scene) => self.present(scene, false),
            None => Ok(()),
        }
    }

    /// Tell the owner whether to measure the microphone: only while the
    /// Jupie face is on screen, not hidden for a capture.
    pub(super) fn jupie_listens(&self) {
        let on = self.layout.as_ref().is_some_and(|l| l.jupie.is_some())
            && self.mapped
            && self.hidden == 0;
        self.shared.voice_wanted.store(on, Ordering::Relaxed);
    }

    /// Something for the Jupie face to show: owner input or a timed change.
    pub(super) fn jupie_due(&self, now: Instant) -> bool {
        self.layout.as_ref().is_some_and(|l| l.jupie.is_some())
            && (self.shared.character.lock().unwrap().changed
                || self.character.wake_at.is_some_and(|at| at <= now))
    }

    /// When the Jupie face changes next on its own.
    pub(super) fn jupie_next(&self, _now: Instant) -> Option<Instant> {
        self.layout
            .as_ref()
            .is_some_and(|l| l.jupie.is_some())
            .then_some(self.character.wake_at)
            .flatten()
    }

    /// Paint the Jupie face: the caption pill into the Pill surface, the
    /// character's frame to the host. True when the surface needs a draw.
    pub(super) fn paint_jupie(&mut self, now: Instant, repaint: bool) -> ResultOf<bool> {
        let state = self.scene.as_ref().unwrap().pill.clone();
        let mut layout = self.layout.clone().unwrap();
        let Some(j) = layout.jupie else {
            return Ok(false);
        };
        let muted = self.chrome.model.settings.muted;
        layout.muted = muted;
        let phase = self.animation.phase();
        let material = self.windows.supports_material();
        self.chrome.set_material(material);
        self.chrome
            .ensure_panel_view(&layout, &self.options, &state, &mut self.renderer.fonts)?;
        // The live caption, sized for the caption pill.
        let caption = if self.captions.active() {
            let metrics = self.renderer.caption_metrics(&layout);
            self.captions.set_metrics(metrics);
            let renderer = &mut self.renderer;
            let mut measure = |text: &str| renderer.caption_width(text, metrics.scale);
            let frame = self.captions.frame(now, &mut measure);
            self.caption_frame = self.captions.animating(now).then_some(now + CAPTION_FRAME);
            frame
        } else {
            self.caption_frame = None;
            None
        };
        let words = caption
            .as_ref()
            .is_some_and(|f| !f.words.is_empty() || f.presence > 0.);
        let center = j.center_in(layout.bounds);
        let menu = self
            .chrome
            .view
            .as_ref()
            .filter(|_| self.chrome.open)
            .map(|v| {
                geometry::menu(
                    center,
                    j.side,
                    (v.pixels.width(), v.pixels.height()),
                    layout.host,
                    layout.scale,
                )
            });
        let view = View {
            stopped: state == PillState::Terminated,
            paused: state == PillState::Paused,
            running: state == PillState::Running,
            compacting: phase == Some(HudPhase::Compacting),
            muted,
            failed: self.failed,
            words,
            tint: caption.as_ref().map_or(0., |f| f.tint),
            partial: !self.animation.partial.trim().is_empty(),
            lock: menu.map(|m| m.gaze),
            visible: true,
        };
        if !self.character.shown {
            self.character.resend();
        }
        let step = {
            let mut inputs = self.shared.character.lock().unwrap();
            self.character.update(now, &view, &mut inputs)
        };
        // What the caption pill says, and how wide it grows.
        let error = self.failed && state == PillState::Paused;
        let label = state_label(&state, phase, error, muted);
        let notice = shows_notice(&state)
            .then(|| self.animation.notice())
            .flatten();
        let content = self.character.content(label, notice, words);
        let catalog = I18nCatalog::new(layout.locale);
        let target = match content {
            Content::None => self.character.width.target(),
            _ => capsule::width(
                &mut self.renderer,
                &content,
                caption.as_ref(),
                &catalog,
                layout.scale,
            )
            .min(j.text_max) as f32,
        };
        let calm = self.character.reduce_motion;
        self.character.width.set(target, now, calm);
        let open = if content == Content::None { 0. } else { 1. };
        self.character.opacity.set(open, now, false);
        if content == Content::None && self.character.opacity.value(now) <= 0. {
            // Closed: the next opening grows from nothing, as in the prototype.
            self.character.width.set(0., now, true);
        }
        let width = self.character.width.value(now).round() as u32;
        let opacity = self.character.opacity.value(now);
        let pill = j.capsule(width);
        let key = (
            width,
            (opacity * 255.).round() as u8,
            content.clone(),
            layout.bounds,
        );
        let mut dirty = repaint
            || caption.is_some()
            || self.character.painted.as_ref() != Some(&key)
            || self.pill.as_ref().is_none_or(|p| {
                (p.width(), p.height()) != (layout.bounds.width, layout.bounds.height)
            });
        if dirty {
            let pixels = self.character.painter.paint(
                &mut self.renderer,
                capsule::Frame {
                    layout: &layout,
                    capsule: pill,
                    opacity,
                    content: &content,
                    caption: caption.as_ref(),
                    catalog: &catalog,
                    material,
                    text_max: j.text_max,
                },
            );
            self.pill = Some(pixels);
            self.character.painted = Some(key);
        }
        // Cards stack from the orb, clear of the caption pill at its final
        // width (not every frame of its growth) and of the open panel.
        let global = |r: crate::desktop::Rect| crate::desktop::Rect {
            x: layout.bounds.x + r.x,
            y: layout.bounds.y + r.y,
            ..r
        };
        let target_pill = j.capsule(self.character.width.target().round() as u32).pill;
        let panel = self
            .chrome
            .view
            .as_ref()
            .filter(|_| self.chrome.open)
            .map(|v| v.bounds);
        let indicator = cards::Indicator {
            body: j.visible_in(layout.bounds),
            occupied: (open > 0.)
                .then(|| global(target_pill))
                .into_iter()
                .chain(panel)
                .collect(),
            attach: cards::Attach::Auto,
        };
        let frame = CharacterFrame {
            shown: true,
            orb: j.orb,
            center: j.center,
            capsule: (opacity > 0.004).then_some((pill.pill, opacity)),
            follow: step.follow,
            panel_up: menu.is_some_and(|m| m.up),
            scripts: step.message.iter().map(page::script).collect(),
            snapshot: step.snapshot,
            indicator: Some(indicator),
        };
        let last = self.character.last.as_ref();
        let moved = last.is_none_or(|last| !last.same_place(&frame));
        let attach = last.is_none_or(|last| last.indicator != frame.indicator);
        dirty |= moved;
        if moved || attach || !frame.scripts.is_empty() {
            self.character.last = Some(frame.clone());
            self.windows.set_character(frame);
        }
        self.character.shown = true;
        self.character.wake_at = self.character.next_event(now);
        Ok(dirty)
    }
}

/// The Jupie face's share of the overlay state, owned by the worker.
pub(super) type CharacterState = jupie::Character;

#[cfg(test)]
mod gallery;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{InputSource, MonitorInfo};
    use crate::overlay::jupie::Side;
    use futures::{FutureExt, StreamExt};
    use serde_json::Value;
    use std::time::Duration;

    /// A 1512 x 945 point display at 2x, under a 25 point menu bar.
    pub(super) const DOCK: Rect = Rect {
        x: 0,
        y: 0,
        width: 3024,
        height: 1890,
    };
    pub(super) const WORK: Rect = Rect {
        x: 0,
        y: 50,
        width: 3024,
        height: 1840,
    };

    #[derive(Default)]
    pub(super) struct Fake {
        character: bool,
        pub(super) frames: Vec<CharacterFrame>,
        input: Option<InputShape>,
        pub(super) panel_input: Option<InputShape>,
        pill_bounds: Option<Rect>,
        pub(super) inputs: Vec<UiInput>,
        visible: bool,
    }

    impl Surfaces for Fake {
        fn supports_character(&self) -> bool {
            self.character
        }
        fn set_character(&mut self, frame: CharacterFrame) {
            self.frames.push(frame);
        }
        fn supports_pill_drag(&self) -> bool {
            true
        }
        fn supports_material(&self) -> bool {
            true
        }
        fn displays(&self) -> ResultOf<Vec<MonitorInfo>> {
            Ok(vec![MonitorInfo {
                id: "main".into(),
                bounds: DOCK,
                scale_factor: 2.,
                primary: true,
                work_area: Some(WORK),
            }])
        }
        fn draw_update(&mut self, u: DrawUpdate<'_>) -> ResultOf<()> {
            assert_eq!(
                (u.pill.width(), u.pill.height()),
                (u.pill_bounds.width, u.pill_bounds.height)
            );
            self.input = u.pill_input;
            self.panel_input = u.panel_input;
            self.pill_bounds = Some(u.pill_bounds);
            Ok(())
        }
        fn workspace(&self) -> ResultOf<Rect> {
            Ok(DOCK)
        }
        fn draw(&mut self, _: Option<&Pixmap>, _: &Pixmap, _: Rect, b: Rect) -> ResultOf<()> {
            self.pill_bounds = Some(b);
            Ok(())
        }
        fn set_visible(&mut self, visible: bool) -> ResultOf<()> {
            self.visible = visible;
            Ok(())
        }
        fn set_editing(&mut self, _: bool) -> ResultOf<()> {
            Ok(())
        }
        fn poll(&mut self) -> ResultOf<Vec<UiInput>> {
            Ok(std::mem::take(&mut self.inputs))
        }
    }

    pub(super) fn hud(character: bool, position: Option<crate::config::HudPosition>) -> Hud<Fake> {
        Hud::with_options(
            Fake {
                character,
                ..Fake::default()
            },
            Events::default(),
            HudOptions {
                style: HudStyle::Jupie,
                position,
                ..Default::default()
            },
            Shared::default(),
        )
    }

    pub(super) fn show(hud: &mut Hud<Fake>, pill: PillState) {
        hud.request(Command::Present(
            Scene {
                revision: 1,
                bounds: DOCK,
                shapes: Vec::new(),
                pill,
            },
            Some(HudContext {
                generation_id: 7,
                ..Default::default()
            }),
        ))
        .unwrap();
    }

    pub(super) fn orb(hud: &Hud<Fake>) -> (i32, i32) {
        let layout = hud.layout.as_ref().unwrap();
        layout.jupie.unwrap().center_in(layout.bounds)
    }

    pub(super) fn tap(hud: &mut Hud<Fake>, (x, y): (i32, i32)) {
        let b = hud.layout.as_ref().unwrap().bounds;
        hud.windows.inputs = vec![
            UiInput::Press(x, y),
            UiInput::Click(x - b.x, y - b.y, InputSource::Physical, Instant::now()),
            UiInput::Release(x, y),
        ];
        hud.poll().unwrap();
    }

    #[test]
    fn jupie_replaces_the_pill_only_where_the_page_can_show() {
        let mut pill = hud(false, None);
        show(&mut pill, PillState::Ready);
        assert!(
            pill.layout.as_ref().unwrap().jupie.is_none(),
            "no web view: the Pill"
        );
        assert!(pill.windows.frames.is_empty());

        let mut h = hud(true, None);
        show(&mut h, PillState::Ready);
        let layout = h.layout.clone().unwrap();
        let j = layout.jupie.expect("Jupie lays out");
        assert_eq!(h.windows.pill_bounds, Some(layout.bounds));
        // Centred under the menu bar by default, the orb fully on screen.
        let (cx, cy) = j.center_in(layout.bounds);
        assert_eq!(cx, (WORK.width / 2) as i32);
        assert!(cy - (geometry::REACH * j.size as f32) as i32 >= WORK.y);
        // The surface takes the mouse in the orb circle only.
        let input = h.windows.input.expect("input shape");
        assert_eq!(input.rect, j.hit);
        assert_eq!(input.radius_px, j.hit.width / 2);
        let frame = h.windows.frames.last().unwrap();
        assert!(frame.shown);
        assert_eq!(frame.orb, j.orb);
        assert_eq!(frame.snapshot["mood"]["s"], "idle");
        let indicator = frame.indicator.clone().unwrap();
        assert_eq!(indicator.body, j.visible_in(layout.bounds));
        assert_eq!(indicator.attach, cards::Attach::Auto);

        // Typing a command needs the Pill's editor: Jupie steps aside.
        show(&mut h, PillState::Editing);
        assert!(h.layout.as_ref().unwrap().jupie.is_none());
        let last = h.windows.frames.last().unwrap();
        assert!(!last.shown);
        assert_eq!(last.indicator, None);
    }

    #[test]
    fn tapping_the_orb_opens_the_panel_beside_it_and_the_eyes_follow() {
        let mut h = hud(true, None);
        show(&mut h, PillState::Ready);
        let (cx, cy) = orb(&h);
        // Inside the box but outside the circle: nothing.
        let j = h.layout.as_ref().unwrap().jupie.unwrap();
        let corner = (
            cx - j.hit.width as i32 / 2 + 2,
            cy - j.hit.height as i32 / 2 + 2,
        );
        tap(&mut h, corner);
        assert!(!h.chrome.open);
        tap(&mut h, (cx, cy));
        assert!(h.chrome.open, "a tap on the orb opens the quick panel");
        let panel = h.chrome.view.as_ref().unwrap().bounds;
        let size = j.size as i32;
        assert!(panel.y > cy + size / 2, "opens under the orb");
        assert!(panel.x <= cx + size / 2 && panel.x + panel.width as i32 >= cx - size / 2);
        let frame = h.windows.frames.last().unwrap();
        assert_eq!(frame.snapshot["lock"][1], 1.);
        assert!(frame.scripts.iter().any(|s| s.contains("\"cue\":\"menu\"")));
        let occupied = &frame.indicator.as_ref().unwrap().occupied;
        assert!(occupied.contains(&panel), "cards keep clear of the panel");
        tap(&mut h, (cx, cy));
        assert!(!h.chrome.open);
        assert_eq!(
            h.windows.frames.last().unwrap().snapshot["lock"],
            Value::Null
        );
    }

    #[test]
    fn dragging_the_orb_moves_it_and_keeps_the_place() {
        let mut h = hud(true, None);
        let mut actions = h.shared.actions.stream();
        show(&mut h, PillState::Ready);
        let (cx, cy) = orb(&h);
        h.windows.inputs = vec![
            UiInput::Press(cx, cy),
            UiInput::Motion(cx + 300, cy + 500),
            UiInput::Motion(cx + 600, cy + 900),
            UiInput::Release(cx + 600, cy + 900),
        ];
        h.poll().unwrap();
        assert_eq!(orb(&h), (cx + 600, cy + 900), "the orb follows the pointer");
        assert!(!h.chrome.open, "a drag is not a tap");
        let position = h.options.position.clone().expect("a position");
        match actions.next().now_or_never().flatten() {
            Some(PanelAction::SetHudPosition(saved)) => assert_eq!(saved, position),
            other => panic!("expected the position to be saved, got {other:?}"),
        }
        // The saved place restores the orb where it was dropped.
        let mut again = hud(true, Some(position));
        show(&mut again, PillState::Ready);
        let (x, y) = orb(&again);
        assert!(
            (x - cx - 600).abs() <= 1 && (y - cy - 900).abs() <= 1,
            "{x},{y}"
        );
    }

    #[test]
    fn caption_pill_grows_toward_the_roomier_side() {
        let left = crate::config::HudPosition::new("main", 0.1, 0.5);
        let right = crate::config::HudPosition::new("main", 0.9, 0.5);
        for (position, side) in [(left, Side::Right), (right, Side::Left)] {
            let mut h = hud(true, Some(position));
            show(&mut h, PillState::Running);
            let layout = h.layout.clone().unwrap();
            let j = layout.jupie.unwrap();
            assert_eq!(j.side, side);
            let pill = j.capsule(200).pill;
            match side {
                Side::Right => assert!(pill.x + pill.width as i32 > j.center.0 + 200),
                Side::Left => assert!(pill.x < j.center.0 - 200),
            }
            // Running shows the thinking face and the label in the pill.
            let frame = h.windows.frames.last().unwrap();
            assert_eq!(frame.snapshot["mood"]["s"], "thinking");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn timed_changes_paint_without_new_input() {
        let mut h = hud(true, None);
        show(&mut h, PillState::Terminated);
        let opacity = |h: &Hud<Fake>| h.windows.frames.last().unwrap().capsule.map_or(0., |c| c.1);
        let mut seen = 0f32;
        let start = Instant::now();
        // The "Stopped" label fades in, stays 2 s and fades out, every step
        // scheduled by the face itself; then nothing wakes the worker.
        let mut paints = 0;
        while let Some(at) = h.jupie_next(Instant::now()) {
            tokio::time::advance(at.saturating_duration_since(Instant::now())).await;
            h.poll().unwrap();
            seen = seen.max(opacity(&h));
            paints += 1;
            assert!(paints < 200, "the face settles");
        }
        assert_eq!(seen, 1.);
        assert_eq!(opacity(&h), 0.);
        let took = Instant::now() - start;
        assert!(
            took > Duration::from_secs(2) && took < Duration::from_secs(3),
            "{took:?}"
        );
        assert_eq!(h.jupie_next(Instant::now()), None, "at rest: no wakeups");
    }

    /// The owner's handle on this worker, as the daemon holds it.
    pub(super) fn overlay(h: &Hud<Fake>) -> NativeOverlay {
        NativeOverlay {
            requests: None,
            shared: h.shared.clone(),
            events: h.events.clone(),
            waker: None,
            supports_confirmation: true,
            worker: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cards_claude_shows_make_jupie_speak_then_wait_for_the_answer() {
        let mut h = hud(true, None);
        show(&mut h, PillState::Ready);
        let owner: Arc<dyn Overlay> = Arc::new(overlay(&h));
        // The handle the owner shows replies and questions through.
        let cards = jupie::told(Arc::new(cards::NoopCards::default()), owner.clone());
        cards
            .show(cards::CardSpec::message("x".repeat(80)))
            .unwrap();
        assert!(h.shared.character.lock().unwrap().changed);
        h.poll().unwrap();
        let frame = h.windows.frames.last().unwrap();
        assert_eq!(frame.snapshot["mood"]["s"], "speaking");
        assert!(frame.scripts.iter().any(|s| s.contains("\"reply\":12")));
        // The card asks: once told, Jupie listens for the answer.
        owner.card_waiting(true);
        for _ in 0..300 {
            tokio::time::advance(Duration::from_millis(16)).await;
            h.poll().unwrap();
        }
        let frame = h.windows.frames.last().unwrap();
        assert_eq!(frame.snapshot["mood"]["s"], "listening");
        assert_eq!(frame.snapshot["mood"]["level"], "voice");
        assert_eq!(h.character.situation(), jupie::mood::Situation::Asking);
        owner.card_waiting(false);
        h.poll().unwrap();
        assert_eq!(
            h.windows.frames.last().unwrap().snapshot["mood"]["s"],
            "idle"
        );
        // Other faces ignore cards, and nothing is kept for later.
        let mut pill = hud(false, None);
        show(&mut pill, PillState::Ready);
        overlay(&pill).card_told(80);
        pill.poll().unwrap();
        assert!(pill.windows.frames.is_empty());
        assert_eq!(pill.shared.character.lock().unwrap().reply, 0);
    }

    #[test]
    fn the_owner_measures_the_microphone_only_while_jupie_is_on_screen() {
        let mut h = hud(true, None);
        let owner = overlay(&h);
        h.jupie_listens();
        assert!(!owner.wants_voice_level(), "nothing shown yet");
        show(&mut h, PillState::Listening);
        h.jupie_listens();
        assert!(owner.wants_voice_level());
        // Hidden for a capture, then back.
        h.request(Command::Hide).unwrap();
        h.jupie_listens();
        assert!(!owner.wants_voice_level());
        h.request(Command::Restore).unwrap();
        h.jupie_listens();
        assert!(owner.wants_voice_level());
        // The Pill never asks.
        let mut pill = hud(false, None);
        show(&mut pill, PillState::Listening);
        pill.jupie_listens();
        assert!(!overlay(&pill).wants_voice_level());
    }

    #[test]
    fn the_voice_level_moves_jupie_while_speech_is_heard() {
        let mut h = hud(true, None);
        show(&mut h, PillState::Ready);
        overlay(&h).set_voice_level(0.6);
        assert!(h.shared.character.lock().unwrap().changed);
        h.poll().unwrap();
        let frame = h.windows.frames.last().unwrap();
        assert_eq!(frame.snapshot["mood"]["s"], "listening");
        assert_eq!(frame.snapshot["level"], 0.6);
        assert!(frame.scripts.iter().any(|s| s.contains("\"level\":0.6")));
    }
}
