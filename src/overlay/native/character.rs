//! The Jupie face in the overlay worker: its place, its caption pill, and
//! what the character page is told. See `overlay::jupie`.

use super::*;
use crate::overlay::jupie::{
    self, CharacterFrame, Content, Indicator, View, capsule, geometry, page,
};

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
                *self.shared.indicator.lock().unwrap() = None;
                self.windows.set_character(CharacterFrame::hidden());
            }
            return;
        }
        if !self.character.shown {
            // Read once per appearance: it needs the main thread on macOS.
            self.character.reduce_motion = self.windows.reduce_motion();
        }
        let (dock, s) = (layout.host, layout.scale);
        let center =
            geometry::center_for(self.options.position.as_ref(), dock, s, self.options.top_offset);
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

    /// Something for the Jupie face to show: owner input or a timed change.
    pub(super) fn jupie_due(&self, now: Instant) -> bool {
        self.layout.as_ref().is_some_and(|l| l.jupie.is_some())
            && (self.shared.character.lock().unwrap().changed
                || self.character.next_event(now).is_some_and(|at| at <= now))
    }

    /// When the Jupie face changes next on its own.
    pub(super) fn jupie_next(&self, now: Instant) -> Option<Instant> {
        self.layout
            .as_ref()
            .is_some_and(|l| l.jupie.is_some())
            .then(|| self.character.next_event(now))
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
        let menu = self.chrome.view.as_ref().filter(|_| self.chrome.open).map(|v| {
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
        let content = self.character.content(label, self.animation.notice(), words);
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
        let key = (width, (opacity * 255.).round() as u8, content.clone(), layout.bounds);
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
                },
            );
            self.pill = Some(pixels);
            self.character.painted = Some(key);
        }
        let frame = CharacterFrame {
            shown: true,
            orb: j.orb,
            center: j.center,
            capsule: (opacity > 0.004).then_some((pill.pill, opacity)),
            follow: step.follow,
            panel_up: menu.is_some_and(|m| m.up),
            scripts: step.message.iter().map(page::script).collect(),
            snapshot: page::script(&step.snapshot),
        };
        let moved = self
            .character
            .last
            .as_ref()
            .is_none_or(|last| !last.same_place(&frame));
        dirty |= moved;
        if moved || !frame.scripts.is_empty() {
            self.character.last = Some(frame.clone());
            self.windows.set_character(frame);
        }
        self.character.shown = true;
        let orb = j.visible_in(layout.bounds);
        let global = |r: crate::desktop::Rect| crate::desktop::Rect {
            x: layout.bounds.x + r.x,
            y: layout.bounds.y + r.y,
            ..r
        };
        *self.shared.indicator.lock().unwrap() = Some(Indicator {
            display: self.dock_id.clone(),
            work_area: layout.host,
            scale: layout.scale,
            orb,
            caption: (opacity > 0.004).then(|| global(pill.pill)),
            panel: self.chrome.view.as_ref().map(|v| v.bounds),
            attach: Indicator::attach_for(orb, layout.host),
            anchor_x: center.0,
        });
        Ok(dirty)
    }
}

/// The Jupie face's share of the overlay state, owned by the worker.
pub(super) type CharacterState = jupie::Character;
