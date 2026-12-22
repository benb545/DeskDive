use super::*;
use crate::daemon::{AgentPermissionDecision, AgentPermissionRequest};
use crate::i18n::{I18nCatalog, Locale, MsgKey};
use crate::recording::{RecordingState, RecordingStatus};
use crate::ui_copy::*;
use cosmic_text::{FontSystem, Weight};

// Keep AppKit's bottom-left point coordinates out of the pixel layout.
#[cfg(any(target_os = "macos", test))]
pub(super) mod appkit_geometry {
    pub fn top_inset(
        (y, height): (f64, f64),
        (visible_y, visible_height): (f64, f64),
        safe_top: f64,
        scale: f64,
    ) -> u32 {
        let menu = (y + height) - (visible_y + visible_height);
        (menu.max(safe_top).max(0.0) * scale.max(0.0)).ceil() as u32
    }

    pub fn flip_y(primary_height: f64, top: f64, height: f64) -> f64 {
        primary_height - top - height
    }

    pub fn local_pixel(x: f64, y: f64, height: f64, scale: f64) -> (i32, i32) {
        (
            (x * scale).floor() as i32,
            ((height - y) * scale).floor() as i32,
        )
    }
}

impl PillState {
    pub fn status(&self) -> &'static str {
        match self {
            Self::Ready => STATUS_READY,
            Self::Listening => STATUS_LISTENING,
            Self::Running => STATUS_RUNNING,
            Self::Paused => STATUS_PAUSED,
            Self::Editing => STATUS_EDITING,
            Self::Reviewing(_) => STATUS_REVIEWING,
            Self::Terminated => STATUS_TERMINATED,
        }
    }

    pub fn countdown(&self, now: Instant) -> Option<String> {
        self.review_timer(now, false)
    }

    pub(super) fn review_timer(&self, now: Instant, compact: bool) -> Option<String> {
        let seconds = self.review_seconds(now)?;
        Some(if compact {
            format!("{seconds}s")
        } else {
            FMT_AUTO_CANCEL.replace("{}", &seconds.to_string())
        })
    }

    pub(super) fn review_seconds(&self, now: Instant) -> Option<u64> {
        let Self::Reviewing(prompt) = self else {
            return None;
        };
        let remaining = prompt.deadline.saturating_duration_since(now);
        Some(remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0))
    }
}

#[derive(Clone, Debug)]
pub(super) struct CardLayout {
    pub title: String,
    pub timer: Option<Rect>,
    pub detail: String,
    pub summary: Rect,
    recording_summary: Rect,
    pub accept: &'static str,
    pub decline: &'static str,
    pub scroll: u32,
    pub overflow: u32,
}

impl CardLayout {
    pub fn scroll_by(&mut self, rows: i32, scale: f32) -> bool {
        let next = self
            .scroll
            .saturating_add_signed((rows as f32 * 20. * scale).round() as i32)
            .min(self.overflow);
        let changed = self.scroll != next;
        self.scroll = next;
        changed
    }
}

fn line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn review_text(
    c: I18nCatalog,
    d: &ReviewDetails,
    preview: Option<&ConfirmPreview>,
) -> (String, String) {
    use crate::desktop::MouseButton;
    use MsgKey::*;
    use ReviewAction::*;
    let mut title = match &d.action {
        Move => c.text(ReviewMove).into(),
        Click { button, count } => c
            .text(ReviewClick)
            .replace(
                "{button}",
                c.text(match button {
                    MouseButton::Left => ReviewLeftButton,
                    MouseButton::Middle => ReviewMiddleButton,
                    MouseButton::Right => ReviewRightButton,
                }),
            )
            .replace("{count}", &count.to_string()),
        Drag => c.text(ReviewDrag).into(),
        Scroll { delta } => c.text(ReviewScroll).replace("{delta}", &delta.to_string()),
        Key { chord } => c
            .text(ReviewKey)
            .replace("{chord}", &line(&chord.join("+"))),
        Text { characters } => c
            .text(ReviewText)
            .replace("{count}", &characters.to_string()),
        Paste { characters: None } => c.text(ReviewPaste).into(),
        Paste {
            characters: Some(n),
        } => c.text(ReviewPasteText).replace("{count}", &n.to_string()),
        Wait { ms } => c.text(ReviewWait).replace("{ms}", &ms.to_string()),
        LaunchApp => c.text(ReviewLaunchApp).into(),
        OpenUrl => c.text(ReviewOpenUrl).into(),
        FocusWindow => c.text(ReviewFocusWindow).into(),
        Block { steps } => c.text(ReviewBlock).replace("{count}", &steps.to_string()),
    };
    if let Some(target) = d.target.as_deref().map(line).filter(|s| !s.is_empty()) {
        let target = if matches!(d.action, OpenUrl) {
            target.split(['?', '#']).next().unwrap_or_default()
        } else {
            &target
        };
        title.push_str(&format!("  {target}"));
    }
    let mut context = Vec::new();
    if let Some(app) = d.application.as_deref().map(line).filter(|s| !s.is_empty()) {
        context.push(app);
    }
    if let Some(index) = d.display {
        context.push(
            c.text(ReviewDisplay)
                .replace("{number}", &index.saturating_add(1).to_string()),
        );
    }
    if let Some(preview) = preview {
        let point = |(x, y): (i32, i32)| {
            c.text(ReviewPoint)
                .replace("{x}", &x.to_string())
                .replace("{y}", &y.to_string())
        };
        context.push(match preview.geometry {
            PreviewGeometry::Target(target) => point(target.point),
            PreviewGeometry::Drag { from, to } => c
                .text(ReviewVector)
                .replace("{from}", &point(from))
                .replace("{to}", &point(to)),
        });
    }
    let mut lines = Vec::new();
    if !context.is_empty() {
        lines.push(context.join("  ·  "));
    }
    if let Some(effect) = d.effect.as_deref().map(line).filter(|s| !s.is_empty()) {
        lines.push(c.text(ReviewEffect).replace("{effect}", &effect));
    }
    lines.push(c.text(ReviewClickHint).to_owned());
    (title, lines.join("\n"))
}

/// Global face, local controls. Layout, paint and native input use the same pixels.
#[derive(Debug, Clone)]
pub struct PillLayout {
    pub bounds: Rect,
    pub scale: f32,
    pub orb: Rect,
    pub editor: Option<Rect>,
    pub stop: Option<Rect>,
    pub resume: Option<Rect>,
    pub confirm: Option<Rect>,
    pub cancel: Option<Rect>,
    pub(super) card: Option<CardLayout>,
    pub(super) permission: Option<(u64, AgentPermissionRequest)>,
    pub(super) status: Rect,
    pub(super) host: Rect,
    pub(super) locale: Locale,
    pub(super) muted: bool,
    pub(super) recording: Option<RecordingMark>,
    live_width: u32,
    /// The Jupie face replaces the Pill (`HudStyle::Jupie`).
    pub(super) jupie: Option<super::jupie::JupieLayout>,
}

#[derive(Debug, Clone)]
pub(super) struct RecordingMark {
    pub elapsed: String,
    pub paused: bool,
}

pub(super) fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right =
        a.x.saturating_add_unsigned(a.width)
            .min(b.x.saturating_add_unsigned(b.width));
    let bottom =
        a.y.saturating_add_unsigned(a.height)
            .min(b.y.saturating_add_unsigned(b.height));
    (right > x && bottom > y).then(|| Rect {
        x,
        y,
        width: right.abs_diff(x),
        height: bottom.abs_diff(y),
    })
}

impl InputShape {
    pub(super) fn contains(self, x: i32, y: i32) -> bool {
        let b = self.rect;
        if !b.contains(x, y) {
            return false;
        }
        let r = self.radius_px.min(b.width / 2).min(b.height / 2) as f32;
        let dx = (x - b.x) as f32 + 0.5;
        let dy = (y - b.y) as f32 + 0.5;
        let dx = dx - dx.clamp(r, b.width as f32 - r);
        let dy = dy - dy.clamp(r, b.height as f32 - r);
        dx * dx + dy * dy <= r * r
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct InteractiveLayout {
    bounds: Rect,
    editor: Option<Rect>,
    resume: Option<Rect>,
    orb: Rect,
    pub stop: Option<(Rect, Rect)>,
    pub confirm: Option<(Rect, Rect)>,
    cancel: Option<Rect>,
    pub permission_id: Option<u64>,
    pub review: Option<(u64, u64)>,
}

impl InteractiveLayout {
    /// Resume, or Start on a stopped Pill, in local pixels.
    pub fn resume(&self) -> Option<Rect> {
        self.resume
    }
}

pub const DEFAULT_TOP_OFFSET: u32 = 18;

// Pill geometry in layout units. Trailing controls sit concentric with the
// capsule: a 32 LU circle inset 6 LU inside a 44 LU capsule.
pub(super) const PILL_HEIGHT: u32 = 44;
const INSET: u32 = 6;
const BUTTON: u32 = 32;
const BUTTON_GAP: u32 = 4;
const LABEL_X: u32 = 40;
const LABEL_GAP: u32 = 10;
/// The Start capsule: inset, play glyph, gap, label, inset.
const GLYPH: u32 = 10;
const START_PAD: u32 = 13;
const START_GAP: u32 = 6;

/// The control under the pointer, for hover and pressed feedback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PillPart {
    Body,
    Edit,
    Resume,
    Stop,
    Confirm,
    Cancel,
}

fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
    Rect {
        x: x as i32,
        y: y as i32,
        width,
        height,
    }
}

impl PillLayout {
    pub fn new(scene: &Scene, host: Rect) -> Self {
        Self::with_top_offset(scene, host, DEFAULT_TOP_OFFSET)
    }

    pub fn with_top_offset(scene: &Scene, host: Rect, top_offset: u32) -> Self {
        Self::with_options(
            scene,
            host,
            HudOptions {
                top_offset,
                ..Default::default()
            },
        )
    }

    pub fn with_options(scene: &Scene, host: Rect, options: HudOptions) -> Self {
        Self::live(scene, host, options, &HudPresentation::None)
    }

    pub(super) fn live(
        scene: &Scene,
        host: Rect,
        options: HudOptions,
        presentation: &HudPresentation,
    ) -> Self {
        Self::live_with_fonts(
            scene,
            host,
            options,
            presentation,
            &mut render::font_system(),
        )
    }

    pub(super) fn live_with_fonts(
        scene: &Scene,
        host: Rect,
        options: HudOptions,
        presentation: &HudPresentation,
        fonts: &mut FontSystem,
    ) -> Self {
        Self::layout(scene, host, options, presentation, fonts, true)
    }

    pub(super) fn layout(
        scene: &Scene,
        host: Rect,
        options: HudOptions,
        presentation: &HudPresentation,
        fonts: &mut FontSystem,
        can_edit: bool,
    ) -> Self {
        let c = I18nCatalog::new(options.locale);
        let state = &scene.pill;
        let trusted = matches!(presentation, HudPresentation::Trusted(_))
            || matches!(state, PillState::Reviewing(_));
        let requested = options
            .scale
            .filter(|s| s.is_finite())
            .unwrap_or(1.)
            .clamp(0.5, 3.);
        let s = requested
            .min(host.width.max(1) as f32 / if trusted { 280. } else { 204. })
            .min(host.height.max(1) as f32 / if trusted { 200. } else { 44. });
        let px = |n: u32| (s * n as f32).round() as u32;
        let empty = rect(0, 0, 0, 0);
        let mut l = Self {
            bounds: empty,
            scale: s,
            host,
            orb: empty,
            status: empty,
            editor: None,
            stop: None,
            resume: None,
            confirm: None,
            cancel: None,
            card: None,
            permission: None,
            locale: options.locale,
            muted: false,
            recording: None,
            live_width: 0,
            jupie: None,
        };
        // The card keeps a 32 LU circular Stop in its header.
        let stop_w = BUTTON;
        if trusted {
            l.trusted_card(state, presentation, fonts, px(stop_w));
        } else {
            use MsgKey::*;
            let label_width = |fonts: &mut FontSystem, key| {
                (render::label_width(fonts, c.text(key), s, Weight::SEMIBOLD) as f32 / s).ceil()
                    as u32
            };
            let stopped = *state == PillState::Terminated;
            let editing = *state == PillState::Editing;
            let paused = *state == PillState::Paused;
            // Reserve the longest live label so the Pill keeps one width while
            // its state changes. A label added later still fits, ellipsized.
            let longest = [
                StatusReady,
                StatusListening,
                StatusMicMuted,
                StatusRunning,
                StatusPausedShort,
                CliLabelError,
            ]
            .into_iter()
            .chain(HudPhase::ALL.map(|phase| render::phase_label(Some(phase))))
            .map(|k| label_width(fonts, k))
            .max()
            .unwrap()
            .max(64);
            let available = (host.width as f32 / s).floor() as u32;
            let pair = INSET + BUTTON + BUTTON_GAP + BUTTON;
            let secondary = (can_edit || paused) && LABEL_X + longest + LABEL_GAP + pair <= available;
            let reserved = LABEL_X + LABEL_GAP + if secondary { pair } else { INSET + BUTTON };
            let live_w = (reserved + longest).min(available);
            let start_w = START_PAD + GLYPH + START_GAP + label_width(fonts, BtnStart) + START_PAD;
            let w = if editing {
                448.min(available)
            } else if stopped {
                (LABEL_X + label_width(fonts, StatusStopped) + LABEL_GAP + start_w + INSET)
                    .max(live_w)
                    .min(available)
            } else {
                live_w
            };
            let h = PILL_HEIGHT;
            l.bounds = rect(0, 0, px(w), px(h));
            l.live_width = px(live_w);
            let control = |x: u32, width: u32| {
                rect(
                    px(x),
                    px((h - BUTTON) / 2),
                    px(x + width) - px(x),
                    px((h + BUTTON) / 2) - px((h - BUTTON) / 2),
                )
            };
            l.orb = control(INSET, BUTTON);
            let label_end = if stopped {
                let x = w.saturating_sub(INSET + start_w).max(LABEL_X);
                l.resume = Some(control(x, start_w.min(w - INSET - x)));
                x
            } else {
                let x = w - INSET - BUTTON;
                l.stop = Some(control(x, BUTTON));
                if editing {
                    l.editor = Some(control(LABEL_X, x - LABEL_GAP - LABEL_X));
                    x
                } else if secondary {
                    let action = control(x - BUTTON_GAP - BUTTON, BUTTON);
                    if paused {
                        l.resume = Some(action);
                    } else {
                        l.editor = Some(action);
                    }
                    x - BUTTON_GAP - BUTTON
                } else {
                    x
                }
            };
            l.status = rect(
                px(LABEL_X),
                0,
                px(label_end.saturating_sub(LABEL_GAP).max(LABEL_X)) - px(LABEL_X),
                px(h),
            );
        }
        let (w, h) = (l.bounds.width, l.bounds.height);
        let room = host.height.saturating_sub(h);
        let fraction = |f: f32, room: u32| (f.clamp(0., 1.) * room as f32).round() as u32;
        let position = options.position.as_ref();
        let left = if trusted {
            position.map_or(host.width.saturating_sub(w) / 2, |p| {
                fraction(p.x, host.width.saturating_sub(w))
            })
        } else {
            // The position belongs to the live Pill. Wider states (typing,
            // speech, Start) keep its right edge, so Stop never moves.
            let live = l.live_width.min(host.width);
            let room_x = host.width.saturating_sub(live);
            let live_left = position.map_or(room_x / 2, |p| fraction(p.x, room_x));
            (live_left + live)
                .saturating_sub(w)
                .min(host.width.saturating_sub(w))
        };
        l.bounds.x = host.x.saturating_add_unsigned(left);
        let top = position.map_or(options.top_offset.min(room), |p| fraction(p.y, room));
        l.bounds.y = host.y.saturating_add_unsigned(top);
        if let HudPresentation::Trusted(TrustedPresentation::DesktopReview {
            preview: Some(preview),
            ..
        }) = presentation
        {
            let covered = |(x, y)| l.bounds.contains(x, y);
            if match preview.geometry {
                PreviewGeometry::Target(t) => covered(t.point),
                PreviewGeometry::Drag { from, to } => covered(from) || covered(to),
            } {
                l.bounds.y = host.y.saturating_add_unsigned(if top < room / 2 {
                    room.saturating_sub(top)
                } else {
                    0
                });
            }
        }
        l
    }

    /// Speech grows toward the cap. The HUD calls `widen_to` directly.
    #[cfg(test)]
    pub(super) fn speech_width(&mut self, fraction: f32) -> bool {
        self.widen_to(u32::MAX, fraction)
    }

    /// The width a notice needs after `label`, in device pixels. Wider than
    /// the speech cap, it ends in an ellipsis there.
    pub(super) fn notice_width(&self, fonts: &mut FontSystem, label: &str, notice: &str) -> u32 {
        let s = self.scale;
        let text = render::label_width(fonts, label, s, Weight::SEMIBOLD)
            + (render::NOTICE_GAP * s).round() as u32
            + render::label_width(fonts, notice, s, Weight::NORMAL)
            // Rounding slack, so a notice that fits is not ellipsized.
            + (2. * s).ceil() as u32;
        // The label area at the live width, whatever this layout grew to.
        let status = self
            .status
            .width
            .saturating_sub(self.bounds.width.saturating_sub(self.live_width));
        self.live_width + text.saturating_sub(status)
    }

    /// The width speech grows to, in device pixels: the cap, or less where
    /// the display ends first.
    pub(super) fn speech_cap(&self) -> u32 {
        let available = self.bounds.x.abs_diff(self.host.x) + self.bounds.width;
        ((448. * self.scale).round() as u32)
            .min(available)
            .max(self.live_width)
    }

    /// The Pill's width with a caption widened by `fraction`.
    pub(super) fn caption_width(&self, fraction: f32) -> u32 {
        let cap = self.speech_cap();
        self.live_width + ((cap - self.live_width) as f32 * fraction.clamp(0., 1.)).round() as u32
    }

    /// Grow into the usable space to the left of Stop, from the live width
    /// toward `want` (at most the speech cap) by `fraction`, keeping the right
    /// edge. Translate the local controls by exactly the same physical
    /// pixels, even at fractional DPI. False once fully grown.
    pub(super) fn widen_to(&mut self, want: u32, fraction: f32) -> bool {
        let available = self.bounds.x.abs_diff(self.host.x) + self.bounds.width;
        let cap = ((448. * self.scale).round() as u32)
            .min(available)
            .min(want.max(self.live_width));
        let extra = cap.saturating_sub(self.live_width);
        let width = self.live_width + (extra as f32 * fraction).round() as u32;
        let delta = width as i32 - self.bounds.width as i32;
        self.bounds.x -= delta;
        self.bounds.width = width;
        self.status.width = self.status.width.saturating_add_signed(delta);
        for control in self.editor.iter_mut().chain(&mut self.resume).chain(&mut self.stop) {
            control.x += delta;
        }
        width < cap
    }

    pub(super) fn update_recording(&mut self, recording: &RecordingStatus) {
        self.recording = recording.is_active().then(|| RecordingMark {
            elapsed: recording.formatted_elapsed(),
            paused: recording.state == RecordingState::ProtectedPaused,
        });
    }

    pub(super) fn reserve_recording(&mut self, state: &PillState) {
        let px = |n: f32| (self.scale * n).round() as u32;
        if let Some(card) = &mut self.card {
            // Keep the original viewport and footer. Additional wrapped lines
            // are reachable through the card's existing scroll region.
            card.overflow += card
                .recording_summary
                .height
                .saturating_sub(card.summary.height);
            card.summary = card.recording_summary;
            return;
        }
        // Use a second baseline in the leading zone. Neither the desktop
        // bounds nor the local action targets depend on the elapsed digits.
        self.status.height = self.bounds.height.saturating_sub(px(16.));
        if *state == PillState::Editing
            && let Some(field) = &mut self.editor
        {
            field.y = px(2.) as i32;
            field.height = px(24.);
        }
    }

    pub(super) fn radius(&self) -> u32 {
        if let Some(j) = &self.jupie {
            return j.radius();
        }
        (if self.card.is_some() { 18. } else { 22. } * self.scale).round() as u32
    }

    pub(super) fn contains(&self, x: i32, y: i32) -> bool {
        if let Some(j) = &self.jupie {
            return j.hits(x, y);
        }
        InputShape {
            rect: rect(0, 0, self.bounds.width, self.bounds.height),
            radius_px: self.radius(),
        }
        .contains(x, y)
    }
    fn trusted_card(
        &mut self,
        state: &PillState,
        presentation: &HudPresentation,
        fonts: &mut FontSystem,
        stop_w: u32,
    ) {
        use MsgKey::*;
        let c = I18nCatalog::new(self.locale);
        let s = self.scale;
        let px = |n: u32| (s * n as f32).round() as u32;
        let (title, detail, accept, decline, allow) =
            if let HudPresentation::Trusted(TrustedPresentation::AgentPermission {
                presentation_id,
                uplink_name,
                request,
            }) = presentation
            {
                self.permission = Some((*presentation_id, request.clone()));
                let title = c.text(ReviewUplink).replace("{name}", &line(uplink_name));
                let mut detail = line(&request.title);
                if detail.is_empty() {
                    detail = c.text(ReviewRequestUntitled).into();
                }
                (
                    title,
                    detail,
                    BtnAllowOnce,
                    BtnDeny,
                    request.allow_once.as_ref().is_some_and(|id| {
                        !id.trim().is_empty() && Some(id) != request.reject_once.as_ref()
                    }),
                )
            } else {
                let (prompt, preview) = match presentation {
                    HudPresentation::Trusted(TrustedPresentation::DesktopReview {
                        prompt,
                        preview,
                    }) => (prompt, preview.as_ref()),
                    _ => {
                        let PillState::Reviewing(prompt) = state else {
                            unreachable!()
                        };
                        (prompt, None)
                    }
                };
                let (title, detail) = review_text(c, &prompt.details, preview);
                (title, detail, BtnConfirm, BtnCancel, true)
            };
        let (accept, decline) = (c.text(accept), c.text(decline));
        let margin = px(18);
        let gap = px(8);
        let header_scale = s * 16. / 14.;
        let natural = render::measure_text(fonts, &title, None, header_scale, Weight::SEMIBOLD).0;
        let w = (natural + 2 * margin + stop_w + px(12))
            .clamp(px(432), px(504))
            .min(self.host.width);
        let inner = w.saturating_sub(2 * margin);
        let right = w - margin;
        let title_w = inner.saturating_sub(stop_w + px(12));
        let title_h =
            render::measure_text(fonts, &title, Some(title_w), header_scale, Weight::SEMIBOLD).1;
        let head_h = title_h.max(px(32));
        let mut button_w =
            |t| (render::measure_text(fonts, t, None, s, Weight::SEMIBOLD).0 + px(28)).max(px(80));
        let (yes, no) = (button_w(accept), button_w(decline));
        let stack = allow && yes + gap + no > inner;
        let buttons = if allow { yes + gap + no } else { no };
        let row_h = px(36);
        let timer_w = if self.permission.is_none() {
            let seconds = state
                .review_seconds(Instant::now())
                .unwrap_or_default()
                .max(99);
            render::measure_text(
                fonts,
                &c.format_auto_cancel(seconds),
                None,
                s * 13. / 14.,
                Weight::MEDIUM,
            )
            .0 + px(4)
        } else {
            0
        };
        let separate = timer_w > 0 && buttons + px(12) + timer_w > inner;
        let footer =
            row_h + if stack { row_h + gap } else { 0 } + if separate { px(26) } else { 0 };
        let body = px(14) + head_h + px(4);
        let mut summary = |width| {
            let height = render::measure_text(fonts, &detail, Some(width), s, Weight::NORMAL).1;
            rect(margin, body, width, height)
        };
        let full_summary = summary(inner);
        // Leave space for the dot, HH:MM:SS and a gap, even in the first minute.
        let recording_summary = summary(inner.saturating_sub(px(84)));
        let detail_h = full_summary.height;
        let height = (body + detail_h + px(28) + footer).min(self.host.height);
        let bottom = height.saturating_sub(px(14) + row_h);
        let start = height.saturating_sub(px(14) + footer);
        let viewport = start.saturating_sub(px(14));
        self.bounds = rect(0, 0, w, height);
        self.status = rect(margin, px(14) + (head_h - title_h) / 2, title_w, title_h);
        self.stop = Some(rect(right - stop_w, px(14), stop_w, px(32)));
        self.confirm = allow.then(|| {
            if stack {
                rect(margin, bottom, inner, row_h)
            } else {
                rect(right - yes, bottom, yes, row_h)
            }
        });
        self.cancel = Some(if stack {
            rect(margin, bottom - row_h - gap, inner, row_h)
        } else {
            rect(right - buttons, bottom, no, row_h)
        });
        let timer = (timer_w > 0).then(|| {
            rect(
                margin,
                if separate { start } else { bottom + px(8) },
                timer_w,
                px(20),
            )
        });
        self.card = Some(CardLayout {
            title,
            detail,
            summary: full_summary,
            recording_summary,
            timer,
            accept,
            decline,
            scroll: 0,
            overflow: (body + detail_h).saturating_sub(viewport),
        });
    }

    pub(super) fn badge(&self, fonts: &mut FontSystem, text: &str) -> Rect {
        let scale = self.scale;
        let gap = (10. * scale).round() as i32;
        let (width, height) = render::label_size(fonts, text, scale, self.host, false);
        let b = self.bounds;
        let max_x = self.host.x.saturating_add_unsigned(self.host.width - width);
        let max_y = self
            .host
            .y
            .saturating_add_unsigned(self.host.height - height);
        let x =
            b.x.saturating_add((b.width as i32 - width as i32) / 2)
                .clamp(self.host.x, max_x);
        let below_edge = b.y.saturating_add_unsigned(b.height);
        let above = b.y.saturating_sub_unsigned(height).saturating_sub(gap);
        let y = if below_edge.saturating_add(gap) <= max_y {
            below_edge.saturating_add(gap)
        } else if below_edge <= max_y {
            max_y
        } else if above >= self.host.y {
            above
        } else if b.y.saturating_sub_unsigned(height) >= self.host.y {
            self.host.y
        } else {
            above.max(self.host.y)
        };
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    pub(super) fn interactive(&self, state: &PillState) -> InteractiveLayout {
        let local_and_screen = |r: Rect| {
            (
                r,
                Rect {
                    x: self.bounds.x.saturating_add(r.x),
                    y: self.bounds.y.saturating_add(r.y),
                    ..r
                },
            )
        };
        InteractiveLayout {
            bounds: self.bounds,
            editor: self.editor,
            resume: self.resume,
            orb: self.orb,
            stop: self.stop.map(local_and_screen),
            confirm: self.confirm.map(local_and_screen),
            cancel: self.cancel,
            permission_id: self.permission.as_ref().map(|(id, _)| *id),
            review: match state {
                PillState::Reviewing(p) => Some((p.review_id, p.presentation_id)),
                _ => None,
            },
        }
    }

    pub fn hit_test(
        &self,
        state: &PillState,
        x: i32,
        y: i32,
        now: Instant,
        source: crate::desktop::InputSource,
    ) -> Option<OverlayEvent> {
        use OverlayEvent::*;
        if !self.contains(x, y) {
            return None;
        }
        let hit = |r: Option<Rect>| r.is_some_and(|rect| rect.contains(x, y));
        if hit(self.stop) {
            return Some(StopClicked);
        }
        if let Some((presentation_id, request)) = &self.permission {
            if source != crate::desktop::InputSource::Physical {
                return None;
            }
            let decision = if hit(self.confirm) {
                AgentPermissionDecision::AllowOnce {
                    option_id: request.allow_once.clone()?,
                }
            } else if hit(self.cancel) {
                request
                    .reject_once
                    .as_ref()
                    .filter(|id| !id.trim().is_empty())
                    .map_or(AgentPermissionDecision::Cancelled, |id| {
                        AgentPermissionDecision::RejectOnce {
                            option_id: id.clone(),
                        }
                    })
            } else {
                return None;
            };
            return Some(AgentPermissionDecided {
                presentation_id: *presentation_id,
                decision,
            });
        }
        if let PillState::Reviewing(p) = state {
            if hit(self.cancel) || (hit(self.confirm) && p.deadline <= now) {
                return (source == crate::desktop::InputSource::Physical)
                    .then_some(CancelClicked(p.review_id));
            }
            if hit(self.confirm) {
                return Some(ConfirmClicked(ReviewActivation {
                    review_id: p.review_id,
                    presentation_id: p.presentation_id,
                    verified_origin: source == crate::desktop::InputSource::Physical,
                }));
            }
            return None;
        }
        // The compact surface clears every control, so it reaches neither.
        // A stopped Pill has no Stop, only Start, which shares ResumeClicked.
        if hit(self.resume) {
            return Some(ResumeClicked);
        }
        if *state != PillState::Editing && hit(self.editor) {
            return Some(BeginEdit);
        }
        None
    }

    /// The control under a local point. Hover and pressed tints only.
    pub(super) fn part_at(&self, state: &PillState, x: i32, y: i32) -> Option<PillPart> {
        if !self.contains(x, y) {
            return None;
        }
        let hit = |r: Option<Rect>| r.is_some_and(|rect| rect.contains(x, y));
        Some(if hit(self.stop) {
            PillPart::Stop
        } else if hit(self.confirm) {
            PillPart::Confirm
        } else if hit(self.cancel) {
            PillPart::Cancel
        } else if hit(self.resume) {
            PillPart::Resume
        } else if *state != PillState::Editing && hit(self.editor) {
            PillPart::Edit
        } else {
            PillPart::Body
        })
    }

    /// Width of the resting live Pill, which a stored position refers to.
    pub(super) fn live_width(&self) -> u32 {
        self.live_width
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> Scene {
        Scene {
            revision: 0,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1512,
                height: 982,
            },
            shapes: vec![],
            pill: PillState::Ready,
        }
    }

    #[test]
    fn top_offset_moves_the_pill_below_a_notch() {
        let workspace = Rect {
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
        };
        assert_eq!(PillLayout::new(&scene(), workspace).bounds.y, 18);
        // ~32pt notch at 2x plus a small gap.
        assert_eq!(
            PillLayout::with_top_offset(&scene(), workspace, 72)
                .bounds
                .y,
            72
        );
    }

    #[test]
    fn pill_docks_on_the_host_display_not_the_virtual_desktop() {
        // A 1920x1080 primary beside a taller portrait display: the union
        // is 3000x1920, but the Pill must stay on the primary even with a
        // large offset, never in the dead space below it.
        let host = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let layout = PillLayout::with_top_offset(&scene(), host, 10_000);
        assert_eq!(layout.bounds.y + layout.bounds.height as i32, 1080);
        assert!(layout.bounds.x >= host.x);
        assert!(layout.bounds.x + layout.bounds.width as i32 <= host.x + host.width as i32);
    }

    #[test]
    fn top_offset_is_clamped_inside_the_workspace() {
        let workspace = Rect {
            x: 10,
            y: 20,
            width: 800,
            height: 100,
        };
        let layout = PillLayout::with_top_offset(&scene(), workspace, 10_000);
        assert_eq!(layout.bounds.y + layout.bounds.height as i32, 120);
    }

    #[test]
    fn fractional_edges_and_safe_area_stay_in_backing_pixels() {
        let now = Instant::now();
        for scale in [0.5, 0.75, 1., 1.25, 1.5, 2., 2.5, 3.] {
            for width in [160, 280, 320, 511, 2560] {
                let host = Rect {
                    x: -2800,
                    y: 430,
                    width,
                    height: 1440,
                };
                let options = HudOptions {
                    top_offset: 76 + 18,
                    scale: Some(scale),
                    ..Default::default()
                };
                for pill in [
                    PillState::Running,
                    PillState::Editing,
                    PillState::Paused,
                    PillState::Reviewing(ReviewPrompt {
                        review_id: 1,
                        presentation_id: 2,
                        details: ReviewDetails::from_summary(""),
                        deadline: now,
                    }),
                ] {
                    let s = Scene { pill, ..scene() };
                    let l = PillLayout::with_options(&s, host, options.clone());
                    assert_eq!(l.bounds.y, 524);
                    assert!(
                        l.bounds.x >= host.x
                            && l.bounds.x + l.bounds.width as i32 <= host.x + width as i32
                    );
                    let mut regions = Vec::new();
                    for r in [l.editor, l.resume, l.confirm, l.cancel, l.stop]
                        .into_iter()
                        .flatten()
                    {
                        assert!(r.x >= 0 && r.width > 0 && r.x as u32 + r.width <= l.bounds.width);
                        assert!(
                            regions
                                .iter()
                                .all(|other| intersection(*other, r).is_none())
                        );
                        regions.push(r);
                    }
                    let r = l.stop.unwrap();
                    let edge = r.x + r.width as i32;
                    assert_eq!(
                        l.hit_test(
                            &s.pill,
                            edge - 1,
                            r.y + r.height as i32 / 2,
                            now,
                            crate::desktop::InputSource::Physical
                        ),
                        Some(OverlayEvent::StopClicked)
                    );
                    assert_eq!(
                        l.hit_test(
                            &s.pill,
                            edge,
                            r.y + r.height as i32 / 2,
                            now,
                            crate::desktop::InputSource::Physical
                        ),
                        None
                    );
                }
            }
        }
    }

    #[test]
    fn unit_scale_keeps_stop_fixed_through_live_states_and_expands_only_for_typing() {
        let mut edge = None;
        for pill in [
            PillState::Ready,
            PillState::Listening,
            PillState::Running,
            PillState::Paused,
            PillState::Editing,
        ] {
            let scene = Scene { pill, ..scene() };
            let l = PillLayout::new(&scene, scene.bounds);
            let stop = l.stop.unwrap();
            assert_eq!(l.bounds.height, 44);
            assert_eq!(
                *edge.get_or_insert(l.bounds.x + stop.x),
                l.bounds.x + stop.x
            );
            if scene.pill == PillState::Editing {
                assert_eq!(l.bounds.width, 448);
            } else {
                assert!((180..260).contains(&l.bounds.width), "{}", l.bounds.width);
                assert!(l.editor.or(l.resume).is_some());
            }
        }
    }

    #[test]
    fn stopped_pill_has_start_instead_of_stop_and_keeps_the_right_edge() {
        let mut fonts = FontSystem::new();
        for locale in crate::i18n::Locale::ALL {
            for scale in [1., 2.] {
                let options = HudOptions {
                    locale,
                    scale: Some(scale),
                    ..Default::default()
                };
                let make = |pill, fonts: &mut FontSystem| {
                    let scene = Scene { pill, ..scene() };
                    PillLayout::live_with_fonts(
                        &scene,
                        scene.bounds,
                        options.clone(),
                        &HudPresentation::None,
                        fonts,
                    )
                };
                let live = make(PillState::Ready, &mut fonts);
                let l = make(PillState::Terminated, &mut fonts);
                assert!(l.stop.is_none() && l.editor.is_none());
                let start = l.resume.unwrap();
                assert!(start.x > l.status.x + l.status.width as i32);
                assert!(start.x as u32 + start.width < l.bounds.width);
                assert_eq!(
                    l.bounds.x + l.bounds.width as i32,
                    live.bounds.x + live.bounds.width as i32
                );
                let (x, y) = (start.x + start.width as i32 / 2, start.y + start.height as i32 / 2);
                let state = PillState::Terminated;
                assert_eq!(
                    l.hit_test(&state, x, y, Instant::now(), crate::desktop::InputSource::Physical),
                    Some(OverlayEvent::ResumeClicked)
                );
                assert_eq!(l.part_at(&state, x, y), Some(PillPart::Resume));
                let body = (l.status.x + 4, l.bounds.height as i32 / 2);
                assert_eq!(l.part_at(&state, body.0, body.1), Some(PillPart::Body));
                assert_eq!(
                    l.hit_test(&state, body.0, body.1, Instant::now(), crate::desktop::InputSource::Physical),
                    None
                );
                // The Start label fits its capsule.
                let label = crate::i18n::I18nCatalog::new(locale).text(MsgKey::BtnStart);
                let room = start.width as f32 - (29. + 13.) * scale;
                assert!(render::label_width(&mut fonts, label, scale, Weight::SEMIBOLD) as f32 <= room + 1.);
            }
        }
    }

    #[test]
    fn every_phase_label_fits_the_running_pill_without_moving_stop() {
        let mut fonts = FontSystem::new();
        for locale in crate::i18n::Locale::ALL {
            let options = HudOptions {
                locale,
                ..Default::default()
            };
            let scene = Scene {
                pill: PillState::Running,
                ..scene()
            };
            let l = PillLayout::live_with_fonts(
                &scene,
                scene.bounds,
                options,
                &HudPresentation::None,
                &mut fonts,
            );
            let catalog = crate::i18n::I18nCatalog::new(locale);
            for phase in HudPhase::ALL.map(Some).into_iter().chain([None]) {
                let text = catalog.text(render::phase_label(phase));
                let width = render::label_width(&mut fonts, text, 1., Weight::SEMIBOLD);
                assert!(width <= l.status.width, "{locale:?} {text:?} {width} > {:?}", l.status);
            }
        }
    }

    #[test]
    fn narrow_review_uses_seconds_and_badge_moves_above_bottom_dock() {
        let now = Instant::now();
        let pill = PillState::Reviewing(ReviewPrompt {
            review_id: 1,
            presentation_id: 2,
            details: ReviewDetails::from_summary(""),
            deadline: now + std::time::Duration::from_millis(4200),
        });
        let host = Rect {
            x: -470,
            y: 200,
            width: 280,
            height: 460,
        };
        let s = Scene { pill, ..scene() };
        let layout = PillLayout::live(
            &s,
            host,
            HudOptions {
                top_offset: u32::MAX,
                scale: Some(1.),
                ..Default::default()
            },
            &HudPresentation::None,
        );
        assert_eq!(layout.bounds.width, 280);
        assert_eq!(s.pill.review_timer(now, true).as_deref(), Some("5s"));
        let b = layout.badge(
            &mut render::font_system(),
            "Ctrl+Alt+Shift+VeryLongShortcut",
        );
        assert!(b.x >= host.x && b.x + b.width as i32 <= host.x + host.width as i32);
        assert!(b.y >= host.y && b.y + (b.height as i32) < layout.bounds.y);
    }

    #[test]
    fn high_scale_badge_shrinks_gap_instead_of_overlapping_pill_when_space_remains_below() {
        let host = Rect {
            x: 0,
            y: 0,
            width: 840,
            height: 480,
        };
        let s = Scene {
            pill: PillState::Running,
            bounds: host,
            ..scene()
        };
        let layout = PillLayout::live(
            &s,
            host,
            HudOptions {
                top_offset: 0,
                scale: Some(3.),
                ..Default::default()
            },
            &HudPresentation::None,
        );
        let b = layout.badge(&mut render::font_system(), "Ctrl+A");
        assert!(b.x >= host.x && b.x + b.width as i32 <= host.x + host.width as i32);
        assert!(b.y >= layout.bounds.y + layout.bounds.height as i32);
        assert!(b.y + b.height as i32 <= host.y + host.height as i32);
    }
}
