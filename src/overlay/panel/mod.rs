//! The local panel and tray may reveal a pending card, never authorize it.
use crate::{
    config::{HudAnchor, HudPosition, HudStyle, SkinId},
    control::{ActionPacing, ExecutionMode, SessionState},
    daemon::RuntimeSettings,
    desktop::Rect,
    i18n::{I18nCatalog, Locale, MsgKey},
};

mod render;
pub(super) use render::keeps_open;
pub use render::render;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelAction {
    TogglePanel,
    OpenConsole,
    Pause,
    Resume,
    Stop,
    ToggleMute,
    ResetSession,
    /// Replace the brain's conversation with a summary of itself.
    CompactConversation,
    ShowAgentPermission,
    SelectSkin(SkinId),
    SetLocale(Locale),
    SetHudStyle(HudStyle),
    SetHudAnchor(HudAnchor),
    /// The user dropped the dragged Pill here. The HUD has already moved.
    SetHudPosition(HudPosition),
    SetMode(ExecutionMode),
    SetPacing(ActionPacing),
    StartRecording,
    StopRecording,
    ReplayHistory {
        session_id: uuid::Uuid,
        timestamp_ms: u64,
    },
    Quit,
}

/// Read-only view. No credentials, permission options, or desktop handles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuickPanel {
    pub settings: RuntimeSettings,
    pub active_route: Option<String>,
    pub active_jobs: usize,
    pub permission_pending: bool,
    pub available_skins: Vec<SkinId>,
    pub last_trace: Option<(uuid::Uuid, u64)>,
    pub session_state: Option<SessionState>,
    pub recording: crate::recording::RecordingStatus,
    pub watch: crate::daemon::WatchStatus,
    pub uplink_progress: Option<String>,
    /// A compaction is replacing the brain's conversation. A local session's
    /// owner says so; a daemon's status does not, but the HUD shows the
    /// compaction as Running, which the panel treats the same way.
    pub compacting: bool,
}

impl QuickPanel {
    fn state(&self) -> SessionState {
        self.session_state.unwrap_or(SessionState::Ready)
    }

    pub fn status_label(&self) -> &'static str {
        use MsgKey::*;
        I18nCatalog::new(self.settings.locale).text(match self.state() {
            SessionState::Ready => StatusReady,
            SessionState::Listening => StatusListening,
            SessionState::Running => StatusRunning,
            SessionState::Paused => StatusPausedShort,
            SessionState::Editing => StatusEditing,
            SessionState::Reviewing => StatusReviewing,
            SessionState::Terminated => StatusStopped,
        })
    }

    fn route(&self) -> &str {
        self.active_route
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| I18nCatalog::new(self.settings.locale).text(MsgKey::PanelRouteNone))
    }

    fn jobs(&self) -> String {
        I18nCatalog::new(self.settings.locale)
            .text(MsgKey::PanelJobs)
            .replace("{count}", &self.active_jobs.to_string())
    }

    pub fn tray_tooltip(&self) -> String {
        let catalog = I18nCatalog::new(self.settings.locale);
        let mut parts = vec![self.status_label(), self.route()];
        let rec;
        if self.recording.is_active() {
            rec = catalog
                .text(MsgKey::RecActive)
                .replace("{elapsed}", &self.recording.formatted_elapsed());
            parts.push(&rec);
        }
        if self.settings.muted {
            parts.push(catalog.text(MsgKey::StatusMicMuted));
        }
        let jobs;
        if self.active_jobs > 0 || self.permission_pending {
            jobs = self.jobs();
            parts.push(&jobs);
        }
        parts.join(" · ")
    }

    /// A compaction starts between commands, one at a time, in a session
    /// that has not stopped.
    fn can_compact(&self) -> bool {
        !self.compacting
            && matches!(
                self.state(),
                SessionState::Ready | SessionState::Listening | SessionState::Paused
            )
    }

    fn replay_busy(&self) -> bool {
        self.permission_pending
            || !matches!(
                self.state(),
                SessionState::Ready | SessionState::Listening | SessionState::Paused
            )
    }

    pub fn replay_action(&self) -> Option<PanelAction> {
        let (session_id, timestamp_ms) = self.last_trace?;
        (!self.replay_busy()).then_some(PanelAction::ReplayHistory {
            session_id,
            timestamp_ms,
        })
    }
}

/// Only Action crosses the command boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelTarget {
    Action(PanelAction),
}

pub struct PanelView {
    pub pixels: tiny_skia::Pixmap,
    /// Desktop coordinates in physical pixels, including the monitor offset.
    pub bounds: Rect,
    pub radius_px: u32,
    hits: Vec<(Rect, PanelTarget)>,
}

impl PanelView {
    /// Only visible, enabled targets in local pixel coordinates.
    pub fn targets(&self) -> impl Iterator<Item = (Rect, &PanelTarget)> {
        self.hits.iter().map(|(rect, target)| (*rect, target))
    }

    fn target_at(&self, x: i32, y: i32) -> Option<&PanelTarget> {
        self.targets()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, target)| target)
    }

    pub fn hit_test(&self, x: i32, y: i32) -> Option<PanelAction> {
        match self.target_at(x, y)? {
            PanelTarget::Action(action) => Some(action.clone()),
        }
    }
}

#[derive(Default)]
pub(super) struct Popover {
    hovered: Option<PanelTarget>,
    pressed: Option<PanelTarget>,
    pub last_visible: HudStyle,
    /// A native material blurs the desktop behind the panel.
    pub material: bool,
    cache: Option<cosmic_text::SwashCache>,
}

impl Popover {
    pub fn reset(&mut self) {
        self.hovered = None;
        self.pressed = None;
    }

    /// Return whether the view changed and the single host command.
    pub fn click(&mut self, view: &PanelView, x: i32, y: i32) -> (bool, Option<PanelAction>) {
        let Some(target) = view.target_at(x, y) else {
            return (false, None);
        };
        self.pressed = Some(target.clone());
        let PanelTarget::Action(command) = target;
        (true, Some(command.clone()))
    }

    pub fn hover(&mut self, view: &PanelView, point: Option<(i32, i32)>) -> bool {
        let next = point.and_then(|(x, y)| view.target_at(x, y)).cloned();
        if self.hovered == next {
            return false;
        }
        if next.is_none() {
            self.pressed = None;
        }
        self.hovered = next;
        true
    }

    /// The panel never scrolls: every row fits.
    pub fn scroll(&mut self, _view: &PanelView, _rows: i32) -> bool {
        false
    }

    /// The pointer moved with the button down, or released it.
    pub fn drag(&mut self, _y: i32, end: bool) -> bool {
        end && self.pressed.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::render::font_system;
    use PanelAction::*;
    use PanelTarget::*;

    const SCREEN: Rect = Rect {
        x: -1920,
        y: 40,
        width: 1920,
        height: 1200,
    };
    const PILL: Rect = Rect {
        x: -1079,
        y: 58,
        width: 238,
        height: 44,
    };

    fn target(view: &PanelView, which: PanelTarget) -> Rect {
        view.targets()
            .find(|(_, hit)| **hit == which)
            .unwrap_or_else(|| panic!("missing {which:?}"))
            .0
    }

    fn activate(
        popover: &mut Popover,
        view: &PanelView,
        which: PanelTarget,
    ) -> Option<PanelAction> {
        let r = target(view, which);
        let (changed, action) =
            popover.click(view, r.x + r.width as i32 - 1, r.y + r.height as i32 / 2);
        assert!(changed);
        action
    }

    fn actions(view: &PanelView) -> Vec<PanelAction> {
        view.targets()
            .map(|(_, Action(action))| action.clone())
            .collect()
    }

    #[test]
    fn panel_keeps_status_route_session_controls_and_quit_only() {
        let mut model = QuickPanel {
            active_route: Some("claude/claude-sonnet-5-5".into()),
            active_jobs: 2,
            permission_pending: true,
            last_trace: Some((uuid::Uuid::from_u128(39), 77)),
            ..Default::default()
        };
        let mut fonts = font_system();
        for locale in Locale::ALL {
            model.settings.locale = locale;
            model.session_state = Some(SessionState::Listening);
            let view = render(&model, locale, PILL, SCREEN, 1., &mut fonts).unwrap();
            assert_eq!(
                actions(&view),
                [Pause, ToggleMute, Stop, ResetSession, CompactConversation, Quit],
                "{locale:?}"
            );
            for cmd in [Pause, ToggleMute, Stop, ResetSession, CompactConversation, Quit] {
                assert_eq!(
                    activate(&mut Popover::default(), &view, Action(cmd.clone())),
                    Some(cmd)
                );
            }
        }
        // The tray keeps its own replay and tooltip.
        assert!(model.tray_tooltip().contains("claude/claude-sonnet-5-5"));
    }

    #[test]
    fn paused_offers_resume_and_stopped_offers_start_without_pause() {
        let mut fonts = font_system();
        let mut model = QuickPanel {
            session_state: Some(SessionState::Paused),
            ..Default::default()
        };
        let paused = render(&model, Locale::En, PILL, SCREEN, 1., &mut fonts).unwrap();
        assert_eq!(
            actions(&paused),
            [Resume, ToggleMute, Stop, ResetSession, CompactConversation, Quit]
        );
        model.session_state = Some(SessionState::Terminated);
        let stopped = render(&model, Locale::En, PILL, SCREEN, 1., &mut fonts).unwrap();
        // Start reuses Resume; the disabled Pause tile has no target.
        assert_eq!(actions(&stopped), [ToggleMute, Resume, ResetSession, Quit]);
        let pause_tile = target(&paused, Action(Resume));
        assert_eq!(
            stopped.hit_test(pause_tile.x + 4, pause_tile.y + 4),
            None
        );
        let start = target(&stopped, Action(Resume));
        assert!(start.x > pause_tile.x + pause_tile.width as i32);
    }

    #[test]
    fn tiles_keep_the_panel_open_and_rows_close_it() {
        for action in [Pause, Resume, Stop, ToggleMute] {
            assert!(keeps_open(&action));
        }
        for action in [
            ResetSession,
            CompactConversation,
            Quit,
            OpenConsole,
            ShowAgentPermission,
        ] {
            assert!(!keeps_open(&action));
        }
    }

    #[test]
    fn compact_conversation_sits_between_new_conversation_and_quit_in_every_locale() {
        let mut fonts = font_system();
        let mut model = QuickPanel {
            session_state: Some(SessionState::Ready),
            ..Default::default()
        };
        for locale in Locale::ALL {
            model.settings.locale = locale;
            for scale in [1., 2.] {
                let view = render(&model, locale, PILL, SCREEN, scale, &mut fonts).unwrap();
                let new = target(&view, Action(ResetSession));
                let compact = target(&view, Action(CompactConversation));
                let quit = target(&view, Action(Quit));
                assert_eq!(compact.x, new.x);
                assert_eq!(compact.width, new.width);
                assert_eq!(compact.y, new.y + new.height as i32, "{locale:?}");
                assert!(quit.y > compact.y + compact.height as i32);
                // The label is translated and fits its row without an ellipsis.
                let label = I18nCatalog::new(locale).text(MsgKey::PanelCompactConversation);
                assert!(!label.trim().is_empty());
                if locale != Locale::En {
                    assert_ne!(label, "Compact conversation", "{locale:?}");
                }
                let room = compact.width - (46. * scale) as u32;
                let width = crate::overlay::render::text_width(
                    &mut fonts,
                    label,
                    13. * scale,
                    cosmic_text::Weight::NORMAL,
                );
                assert!(width < room, "{locale:?} {width} >= {room}");
                let mut popover = Popover::default();
                assert_eq!(
                    activate(&mut popover, &view, Action(CompactConversation)),
                    Some(CompactConversation)
                );
            }
        }
    }

    #[test]
    fn compact_conversation_is_dimmed_and_inert_while_compacting_running_or_stopped() {
        let mut fonts = font_system();
        let model = |state, compacting| QuickPanel {
            session_state: Some(state),
            compacting,
            ..Default::default()
        };
        let enabled = render(
            &model(SessionState::Ready, false),
            Locale::En,
            PILL,
            SCREEN,
            1.,
            &mut fonts,
        )
        .unwrap();
        let row = target(&enabled, Action(CompactConversation));
        // The brightest pixel of the row's label and glyph.
        let ink = |view: &PanelView| {
            (row.y..row.y + row.height as i32)
                .flat_map(|y| (row.x..row.x + 200).map(move |x| (x, y)))
                .map(|(x, y)| view.pixels.pixel(x as u32, y as u32).unwrap().red() as u32)
                .max()
                .unwrap()
        };
        for state in [SessionState::Ready, SessionState::Listening, SessionState::Paused] {
            let view = render(&model(state, false), Locale::En, PILL, SCREEN, 1., &mut fonts)
                .unwrap();
            assert!(actions(&view).contains(&CompactConversation), "{state:?}");
        }
        for (state, compacting) in [
            (SessionState::Ready, true),
            (SessionState::Listening, true),
            (SessionState::Paused, true),
            // The HUD shows a requested compaction as Running.
            (SessionState::Running, true),
            // A running command or a stopped session cannot compact either.
            (SessionState::Running, false),
            (SessionState::Terminated, false),
        ] {
            let view = render(
                &model(state, compacting),
                Locale::En,
                PILL,
                SCREEN,
                1.,
                &mut fonts,
            )
            .unwrap();
            assert!(
                !actions(&view).contains(&CompactConversation),
                "{state:?} {compacting}"
            );
            // Still drawn in place, dimmed, and a click there does nothing.
            assert_eq!(view.hit_test(row.x + 20, row.y + row.height as i32 / 2), None);
            assert!(
                (ink(&enabled) / 4..ink(&enabled) * 3 / 5).contains(&ink(&view)),
                "{state:?} {} vs {}",
                ink(&view),
                ink(&enabled)
            );
            assert_eq!(target(&view, Action(ResetSession)), target(&enabled, Action(ResetSession)));
            assert_eq!(target(&view, Action(Quit)), target(&enabled, Action(Quit)));
        }
    }

    #[test]
    fn hover_and_press_tint_only_their_target() {
        let mut fonts = font_system();
        let model = QuickPanel::default();
        let mut panel = Popover::default();
        let plain = panel
            .render(&model, HudStyle::Pill, PILL, SCREEN, 1., &mut fonts)
            .unwrap();
        let row = target(&plain, Action(ResetSession));
        assert!(panel.hover(&plain, Some((row.x + 4, row.y + 4))));
        assert!(!panel.hover(&plain, Some((row.x + 6, row.y + 6))));
        let hovered = panel
            .render(&model, HudStyle::Pill, PILL, SCREEN, 1., &mut fonts)
            .unwrap();
        let tint = |v: &PanelView| v.pixels.pixel(row.x as u32 + 4, row.y as u32 + 4).unwrap();
        assert!(tint(&hovered).red() > tint(&plain).red());
        let (changed, action) = panel.click(&hovered, row.x + 4, row.y + 4);
        assert!(changed && action == Some(ResetSession));
        let pressed = panel
            .render(&model, HudStyle::Pill, PILL, SCREEN, 1., &mut fonts)
            .unwrap();
        assert!(tint(&pressed).red() > tint(&hovered).red());
        assert!(panel.drag(0, true));
        assert!(!panel.drag(0, true));
        assert!(panel.hover(&pressed, None));
        let reset = panel
            .render(&model, HudStyle::Pill, PILL, SCREEN, 1., &mut fonts)
            .unwrap();
        assert!(reset.pixels.data() == plain.pixels.data());
    }

    #[test]
    fn scaled_views_stay_on_the_work_area_and_hit_only_visible_controls() {
        let mut fonts = font_system();
        let model = QuickPanel {
            active_route: Some("model".repeat(100)),
            ..Default::default()
        };
        for locale in Locale::ALL {
            for scale in [0.5, 1., 1.5, 2., 3.] {
                let view = render(&model, locale, PILL, SCREEN, scale, &mut fonts).unwrap();
                let b = view.bounds;
                assert!(SCREEN.contains(b.x, b.y));
                assert!(SCREEN.contains(b.x + b.width as i32 - 1, b.y + b.height as i32 - 1));
                assert_eq!(
                    b.y,
                    PILL.y + PILL.height as i32 + (8. * scale).round() as i32
                );
                // Continuous corners leave the corner pixel clear; the
                // middle of the top edge is the material.
                assert_eq!(view.pixels.pixel(0, 0).unwrap().alpha(), 0);
                assert_eq!(view.pixels.pixel(b.width / 2, 2).unwrap().alpha(), 242);
                let pause = target(&view, Action(Pause));
                assert!(view.hit_test(pause.x - 1, pause.y).is_none());
                assert_eq!(view.hit_test(pause.x, pause.y), Some(Pause));
                assert_eq!(view.hit_test(pause.x + pause.width as i32, pause.y), None);
                if locale == Locale::En && scale == 1. {
                    assert!((272..=340).contains(&b.width));
                    assert!(b.height < 300);
                }
            }
        }
    }
}
