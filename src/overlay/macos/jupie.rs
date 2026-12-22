//! Jupie on macOS: the prototype's character page in a transparent
//! WKWebView inside the Pill's panel, the system glass behind the caption
//! pill, and the quick panel's open and close motion.
//!
//! The web view is a subview of the Pill panel, so it is excluded from
//! Claude's screenshots with the rest of the overlay (by window number) and
//! shares the panel's input shape: the panel takes the mouse only inside
//! the orb circle and the overlay worker handles every click and drag. The
//! view itself never takes the mouse, never becomes first responder and
//! has no context menu. WebKit is loaded when Jupie first shows, not at
//! launch, and the page lives in a non-persistent data store with no
//! network: its content security policy allows only its own inline code.
//!
//! The panel's content view becomes a container holding, back to front,
//! the glass, the Pill's bitmap (the caption pill's tint, rim and text) and
//! the page. When the Pill rebuilds its bitmap the container adopts the new
//! one; the page is never reloaded for a move or resize.
use super::*;
use crate::overlay::jupie::{CharacterFrame, page};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::OnceLock, sync::atomic::AtomicU8, time::Duration};

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
}

/// Set from WebKit's callbacks, read on the next pass of the run loop.
static EVENTS: AtomicU8 = AtomicU8::new(0);
const LOADED: u8 = 1;
const CRASHED: u8 = 2;

/// Pointer updates while the eyes follow it.
const FOLLOW_EVERY: f64 = 1. / 15.;
/// The prototype's follow distance: full deflection 160 CSS pixels away.
const FOLLOW_REACH: f64 = 160.;
/// The prototype's menu motion: `opacity .18s, transform .18s`, 6 px.
const MENU_SECONDS: f64 = 0.18;
const MENU_TRAVEL: f64 = 6.;
/// A card's text area per character, in square points, for how long Jupie
/// speaks it: 13 pt text on 18 pt lines, about 7 pt a character.
const CARD_CHAR_AREA: f64 = 126.;
const CARD_PADDING: f64 = 14.;

#[cfg(target_arch = "aarch64")]
const BOOL_GETTER: &CStr = c"B@:";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_GETTER: &CStr = c"c@:";
#[cfg(target_arch = "aarch64")]
const BOOL_OF_EVENT: &CStr = c"B@:@";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_OF_EVENT: &CStr = c"c@:@";

type Methods<'a> = &'a [(&'a CStr, *const c_void, &'a CStr)];

fn subclass(parent: &CStr, name: &CStr, methods: Methods<'_>) -> Option<Id> {
    let existing = class(name);
    if !existing.is_null() {
        return Some(existing);
    }
    let parent = class(parent);
    if parent.is_null() {
        return None;
    }
    unsafe {
        let cls = objc_allocateClassPair(parent, name.as_ptr(), 0);
        if cls.is_null() {
            return None;
        }
        for &(selector, imp, types) in methods {
            if class_addMethod(cls, sel_registerName(selector.as_ptr()), imp, types.as_ptr()) == NO
            {
                objc_disposeClassPair(cls);
                return None;
            }
        }
        objc_registerClassPair(cls);
        Some(cls)
    }
}

/// A WKWebView that shows the page and nothing else: no mouse, no keys, no
/// menu, no cursor changes.
fn view_class() -> Option<Id> {
    extern "C" fn no_hit(_: Id, _: Id, _: CGPoint) -> Id {
        null_mut()
    }
    extern "C" fn refuse(_: Id, _: Id) -> ObjcBool {
        NO
    }
    extern "C" fn refuse_event(_: Id, _: Id, _: Id) -> ObjcBool {
        NO
    }
    extern "C" fn no_menu(_: Id, _: Id, _: Id) -> Id {
        null_mut()
    }
    extern "C" fn ignore(_: Id, _: Id, _: Id) {}
    subclass(
        c"WKWebView",
        c"DeskDiveCharacterView",
        &[
            (c"hitTest:", no_hit as *const c_void, c"@@:{CGPoint=dd}"),
            (c"acceptsFirstResponder", refuse as *const c_void, BOOL_GETTER),
            (c"becomeFirstResponder", refuse as *const c_void, BOOL_GETTER),
            (c"acceptsFirstMouse:", refuse_event as *const c_void, BOOL_OF_EVENT),
            (c"menuForEvent:", no_menu as *const c_void, c"@@:@"),
            (c"cursorUpdate:", ignore as *const c_void, c"v@:@"),
            (c"mouseMoved:", ignore as *const c_void, c"v@:@"),
        ],
    )
}

/// The page's navigation delegate and the follow timer's target.
fn delegate_class() -> Option<Id> {
    extern "C" fn finished(_: Id, _: Id, _: Id, _: Id) {
        EVENTS.fetch_or(LOADED, Ordering::AcqRel);
        post_wake();
    }
    extern "C" fn terminated(_: Id, _: Id, _: Id) {
        EVENTS.fetch_or(CRASHED, Ordering::AcqRel);
        post_wake();
    }
    extern "C" fn tick(_: Id, _: Id, _: Id) {
        post_wake();
    }
    subclass(
        c"NSObject",
        c"DeskDiveCharacterDelegate",
        &[
            (c"webView:didFinishNavigation:", finished as *const c_void, c"v@:@@"),
            (c"webViewWebContentProcessDidTerminate:", terminated as *const c_void, c"v@:@"),
            (c"deskdiveTick:", tick as *const c_void, c"v@:@"),
        ],
    )
}

/// WebKit can be loaded and the classes registered. Main thread.
pub(super) fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        if class(c"WKWebView").is_null() {
            // RTLD_LAZY: only when Jupie shows, so other styles never load WebKit.
            unsafe { dlopen(c"/System/Library/Frameworks/WebKit.framework/WebKit".as_ptr(), 1) };
        }
        !class(c"WKWebView").is_null() && view_class().is_some() && delegate_class().is_some()
    })
}

fn ns_string(text: &str) -> Id {
    unsafe {
        let s = msg!(class(c"NSString"), c"alloc", Id);
        let s = msg!(s, c"initWithBytes:length:encoding:", Id,
            *const c_void => text.as_ptr().cast(), usize => text.len(), usize => 4); // UTF-8
        msg!(s, c"autorelease", Id)
    }
}

/// A local pixel rectangle of the Pill surface in its content view's points.
fn view_rect(p: Placement, r: Rect) -> CGRect {
    let s = p.scale;
    let (cx, cy) = p.viewport.crop_offset;
    rect(
        f64::from(r.x - cx) / s,
        p.bounds.size.height - f64::from(r.y - cy + r.height as i32) / s,
        f64::from(r.width) / s,
        f64::from(r.height) / s,
    )
}

/// An image of `mask` at `scale`, for a visual effect view's mask.
fn mask_image(mask: &Pixmap, scale: f64) -> Result<Id, OverlayError> {
    unsafe {
        let size = CGSize::new(
            f64::from(mask.width()) / scale,
            f64::from(mask.height()) / scale,
        );
        let rep = require(rgba_bitmap(mask.width(), mask.height()), "NSBitmapImageRep")?;
        let dst = msg!(rep, c"bitmapData", *mut u8);
        if dst.is_null() {
            return Err(OverlayError::Backend("NSBitmapImageRep data".into()));
        }
        std::ptr::copy_nonoverlapping(mask.data().as_ptr(), dst, mask.data().len());
        msg!(rep, c"setSize:", (), CGSize => size);
        let image = msg!(msg!(class(c"NSImage"), c"alloc", Id), c"initWithSize:", Id, CGSize => size);
        let image = require(msg!(image, c"autorelease", Id), "NSImage")?;
        msg!(image, c"addRepresentation:", (), Id => rep);
        Ok(image)
    }
}

/// About how many characters a card window shows, from its size.
fn card_chars(window_number: u32) -> usize {
    unsafe {
        let window = msg!(NSApp, c"windowWithWindowNumber:", Id, isize => window_number as isize);
        if window.is_null() {
            return 0;
        }
        let frame: CGRect = screen_property(window, sel_registerName(c"frame".as_ptr()));
        let w = (frame.size.width - 2. * CARD_PADDING).max(0.);
        let h = (frame.size.height - 2. * CARD_PADDING).max(0.);
        ((w * h / CARD_CHAR_AREA) as usize).clamp(20, 600)
    }
}

/// The quick panel's motion while Jupie shows.
struct PanelMotion {
    /// The open panel sits above the orb: it slides from below.
    up: bool,
    /// Fading out until then, still ordered and published.
    closing: Option<Instant>,
    timer: Id,
}

pub(super) struct Host {
    /// The newest frame; its scripts have run.
    frame: Option<CharacterFrame>,
    root: Id,
    glass: Id,
    glass_key: Option<(u32, u32, u64)>,
    /// The Pill's bitmap view, adopted into `root`.
    bitmap: Id,
    web: Id,
    delegate: Id,
    loaded: bool,
    follow_timer: Id,
    look: Option<(f64, f64)>,
    look_at: Option<Instant>,
    /// Card windows on screen at the last look; None until Jupie shows.
    cards: Option<HashSet<u32>>,
    panel: PanelMotion,
}

impl Host {
    pub(super) fn new() -> Self {
        Self {
            frame: None,
            root: null_mut(),
            glass: null_mut(),
            glass_key: None,
            bitmap: null_mut(),
            web: null_mut(),
            delegate: null_mut(),
            loaded: false,
            follow_timer: null_mut(),
            look: None,
            look_at: None,
            cards: None,
            panel: PanelMotion {
                up: false,
                closing: None,
                timer: null_mut(),
            },
        }
    }

    /// Jupie shows in the Pill panel.
    pub(super) fn hosting(&self) -> bool {
        self.frame.as_ref().is_some_and(|f| f.shown)
    }

    /// A frame from the worker: keep it and run its scripts.
    pub(super) fn receive(&mut self, frame: Option<CharacterFrame>) {
        let Some(mut frame) = frame else {
            return;
        };
        let scripts = std::mem::take(&mut frame.scripts);
        self.frame = Some(frame);
        if !self.hosting() {
            self.hide();
        }
        // Before the page has loaded it shows the snapshot it was built
        // with, and the newest snapshot once it has: no script is needed.
        if self.loaded {
            for script in scripts {
                self.eval(&script);
            }
        }
    }

    fn eval(&self, script: &str) {
        if self.web.is_null() {
            return;
        }
        unsafe {
            msg!(self.web, c"evaluateJavaScript:completionHandler:", (),
                Id => ns_string(script), *const c_void => null());
        }
    }

    fn snapshot(&self) -> Option<Value> {
        self.frame.as_ref().map(|f| f.snapshot.clone())
    }

    fn hide(&mut self) {
        unsafe {
            for view in [self.web, self.glass] {
                if !view.is_null() {
                    msg!(view, c"setHidden:", (), ObjcBool => YES);
                }
            }
        }
        self.timer(false);
        self.cards = None;
    }

    /// Jupie left: give the Pill panel its own content view back.
    fn restore(&mut self, window: Id) {
        if self.bitmap.is_null() {
            return;
        }
        unsafe {
            let bitmap = msg!(self.bitmap, c"retain", Id);
            msg!(bitmap, c"removeFromSuperview", ());
            // The Pill kept drawing into this view unless it rebuilt its own.
            if msg!(window, c"contentView", Id) == self.root {
                msg!(window, c"setContentView:", (), Id => bitmap);
            }
            msg!(bitmap, c"release", ());
        }
        self.bitmap = null_mut();
    }

    /// After the Pill surface drew: put the page, glass and bitmap in place.
    pub(super) fn place(&mut self, pill: &Surface) -> Result<(), OverlayError> {
        let Some(frame) = self.frame.clone().filter(|f| f.shown) else {
            self.restore(pill.window.0);
            return Ok(());
        };
        let Some(p) = pill.placement else {
            return Ok(());
        };
        unsafe {
            if self.root.is_null() {
                self.build()?;
            }
            if self.web.is_null() {
                self.create(&frame.snapshot)?;
            }
            self.adopt(pill.window.0, p);
            // The orb's aura and the caption pill's shadow are drawn: no
            // window shadow around the character.
            msg!(pill.window.0, c"setHasShadow:", (), ObjcBool => NO);
            msg!(self.web, c"setFrame:", (), CGRect => view_rect(p, frame.orb));
            if self.loaded {
                msg!(self.web, c"setHidden:", (), ObjcBool => NO);
            }
            match frame.capsule {
                Some((r, opacity)) => {
                    let key = (r.width, r.height, p.scale.to_bits());
                    if self.glass_key != Some(key)
                        && let Some(mask) = crate::overlay::render::surface_mask(
                            r.width,
                            r.height,
                            r.height / 2,
                        )
                    {
                        msg!(self.glass, c"setMaskImage:", (), Id => mask_image(&mask, p.scale)?);
                        self.glass_key = Some(key);
                    }
                    msg!(self.glass, c"setFrame:", (), CGRect => view_rect(p, r));
                    msg!(self.glass, c"setAlphaValue:", (), f64 => f64::from(opacity));
                    msg!(self.glass, c"setHidden:", (), ObjcBool => NO);
                }
                None => msg!(self.glass, c"setHidden:", (), ObjcBool => YES),
            }
        }
        if self.cards.is_none() {
            // Cards already on screen when Jupie appears are not news.
            self.cards = Some(super::super::cards::window_ids().into_iter().collect());
        }
        Ok(())
    }

    /// The container and the glass, once.
    unsafe fn build(&mut self) -> Result<(), OverlayError> {
        unsafe {
            let root = msg!(msg!(class(c"NSView"), c"alloc", Id), c"initWithFrame:", Id,
                CGRect => rect(0., 0., 1., 1.));
            self.root = require(root, "NSView")?;
            let glass = msg!(msg!(class(c"NSVisualEffectView"), c"alloc", Id), c"initWithFrame:", Id,
                CGRect => rect(0., 0., 1., 1.));
            self.glass = require(glass, "NSVisualEffectView")?;
            // The Pill's material: HUD window glass, behind the window, dark.
            msg!(glass, c"setMaterial:", (), isize => 13);
            msg!(glass, c"setBlendingMode:", (), isize => 0);
            msg!(glass, c"setState:", (), isize => 1);
            let name = ns_string("NSAppearanceNameDarkAqua");
            let dark = msg!(class(c"NSAppearance"), c"appearanceNamed:", Id, Id => name);
            if !dark.is_null() {
                msg!(glass, c"setAppearance:", (), Id => dark);
            }
            msg!(glass, c"setHidden:", (), ObjcBool => YES);
            msg!(root, c"addSubview:", (), Id => glass);
        }
        Ok(())
    }

    /// The web view, loading the page with `snapshot` as its first state.
    unsafe fn create(&mut self, snapshot: &Value) -> Result<(), OverlayError> {
        let (Some(view), Some(delegate)) = (view_class(), delegate_class()) else {
            return Err(OverlayError::Unavailable("WKWebView".into()));
        };
        unsafe {
            let config = msg!(msg!(class(c"WKWebViewConfiguration"), c"alloc", Id), c"init", Id);
            let config = require(config, "WKWebViewConfiguration")?;
            // Nothing is kept: no cookies, storage or cache on disk.
            let store = msg!(class(c"WKWebsiteDataStore"), c"nonPersistentDataStore", Id);
            if !store.is_null() {
                msg!(config, c"setWebsiteDataStore:", (), Id => store);
            }
            // The first frame shows a drawn character, never a blank page.
            msg!(config, c"setSuppressesIncrementalRendering:", (), ObjcBool => YES);
            let web = msg!(msg!(view, c"alloc", Id), c"initWithFrame:configuration:", Id,
                CGRect => rect(0., 0., 1., 1.), Id => config);
            msg!(config, c"release", ());
            let web = require(web, "WKWebView")?;
            let responds = |selector: &CStr| {
                msg!(web, c"respondsToSelector:", ObjcBool,
                    Id => sel_registerName(selector.as_ptr())) != NO
            };
            // Transparent: the page draws the character on nothing.
            if responds(c"_setDrawsBackground:") || responds(c"setDrawsBackground:") {
                let no = msg!(class(c"NSNumber"), c"numberWithBool:", Id, ObjcBool => NO);
                msg!(web, c"setValue:forKey:", (), Id => no, Id => ns_string("drawsBackground"));
            }
            if responds(c"setUnderPageBackgroundColor:") {
                msg!(web, c"setUnderPageBackgroundColor:", (),
                    Id => msg!(class(c"NSColor"), c"clearColor", Id));
            }
            // WebKit's own mouse tracking: the overlay worker owns the mouse.
            let areas = msg!(web, c"trackingAreas", Id);
            if !areas.is_null() {
                let areas = msg!(areas, c"copy", Id);
                for i in 0..msg!(areas, c"count", usize) {
                    msg!(web, c"removeTrackingArea:", (), Id => msg!(areas, c"objectAtIndex:", Id, usize => i));
                }
                msg!(areas, c"release", ());
            }
            let delegate = require(msg!(msg!(delegate, c"alloc", Id), c"init", Id), "delegate")?;
            msg!(web, c"setNavigationDelegate:", (), Id => delegate);
            msg!(web, c"setHidden:", (), ObjcBool => YES);
            msg!(self.root, c"addSubview:", (), Id => web);
            self.web = web;
            self.delegate = delegate;
            self.load(snapshot);
        }
        Ok(())
    }

    fn load(&mut self, snapshot: &Value) {
        self.loaded = false;
        EVENTS.store(0, Ordering::Release);
        let html = page::html(&page::nonce(), snapshot);
        unsafe {
            msg!(self.web, c"setHidden:", (), ObjcBool => YES);
            msg!(self.web, c"loadHTMLString:baseURL:", Id, Id => ns_string(&html), Id => null_mut());
        }
    }

    /// Make `root` the panel's content view, holding the Pill's current bitmap
    /// between the glass and the page.
    unsafe fn adopt(&mut self, window: Id, p: Placement) {
        unsafe {
            let content = msg!(window, c"contentView", Id);
            if content == self.root {
                return;
            }
            if !self.bitmap.is_null() {
                msg!(self.bitmap, c"removeFromSuperview", ());
                self.bitmap = null_mut();
            }
            if !content.is_null() {
                msg!(content, c"retain", Id);
            }
            msg!(window, c"setContentView:", (), Id => self.root);
            if !content.is_null() {
                let size = p.bounds.size;
                msg!(content, c"setFrame:", (), CGRect => rect(0., 0., size.width, size.height));
                msg!(content, c"setAutoresizingMask:", (), usize => 2 | 16); // width, height
                msg!(self.root, c"addSubview:positioned:relativeTo:", (),
                    Id => content, isize => 1, Id => self.glass); // NSWindowAbove
                msg!(content, c"release", ());
                self.bitmap = content;
            }
        }
    }

    /// The page should run: the overlay is on screen.
    pub(super) fn set_visible(&mut self, visible: bool, panel: &mut Surface) {
        if self.hosting() && self.loaded {
            self.eval(&page::script(&json!({ "run": visible })));
        }
        if !visible {
            self.timer(false);
            self.end_close(panel);
        }
    }

    /// Once per pass of the run loop. True when the panel left the screen and
    /// the overlay should publish its windows again.
    pub(super) fn tick(&mut self, pill: &Surface, panel: &mut Surface, visible: bool) -> bool {
        let events = EVENTS.swap(0, Ordering::AcqRel);
        if !self.web.is_null() {
            if events & CRASHED != 0 {
                if let Some(snapshot) = self.snapshot() {
                    self.load(&snapshot);
                }
            } else if events & LOADED != 0 && !self.loaded {
                self.loaded = true;
                // Whatever changed while it loaded.
                if let Some(snapshot) = self.snapshot() {
                    self.eval(&page::script(&snapshot));
                }
                if !visible {
                    self.eval(&page::script(&json!({ "run": false })));
                }
                if self.hosting() {
                    unsafe { msg!(self.web, c"setHidden:", (), ObjcBool => NO) };
                }
            }
        }
        self.follow(pill, visible);
        self.panel.closing.is_some_and(|until| Instant::now() >= until) && self.end_close(panel)
    }

    /// The eyes follow the pointer while idle, as the prototype's stage does.
    fn follow(&mut self, pill: &Surface, visible: bool) {
        let on = visible && self.loaded && self.frame.as_ref().is_some_and(|f| f.shown && f.follow);
        self.timer(on);
        if !on {
            self.look = None;
            return;
        }
        let now = Instant::now();
        if self
            .look_at
            .is_some_and(|at| now < at + Duration::from_secs_f64(FOLLOW_EVERY * 0.8))
        {
            return;
        }
        let (Some(p), Some(frame), Some(pt)) = (
            pill.placement,
            self.frame.as_ref(),
            crate::desktop::macos::current_pointer(),
        ) else {
            return;
        };
        // Global top-left points, like the pointer.
        let (cx, cy) = frame.center;
        let ox = p.bounds.origin.x + f64::from(cx - p.viewport.crop_offset.0) / p.scale;
        let oy = p.bounds.origin.y + f64::from(cy - p.viewport.crop_offset.1) / p.scale;
        let (dx, dy) = (pt.x - ox, pt.y - oy);
        let d = dx.hypot(dy).max(1.);
        let f = (d / FOLLOW_REACH).min(1.);
        let round = |v: f64| (v * 100.).round() / 100.;
        let look = (round(dx / d * f), round(dy / d * f));
        self.look_at = Some(now);
        if self
            .look
            .is_some_and(|l| (l.0 - look.0).abs() < 0.02 && (l.1 - look.1).abs() < 0.02)
        {
            return;
        }
        self.look = Some(look);
        self.eval(&page::script(&json!({ "look": [look.0, look.1] })));
    }

    fn timer(&mut self, on: bool) {
        unsafe {
            if on && self.follow_timer.is_null() && !self.delegate.is_null() {
                let timer = msg!(class(c"NSTimer"), c"scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:", Id,
                    f64 => FOLLOW_EVERY, Id => self.delegate,
                    Id => sel_registerName(c"deskdiveTick:".as_ptr()), Id => null_mut(), ObjcBool => YES);
                if !timer.is_null() {
                    // Let the system coalesce the wakeups.
                    msg!(timer, c"setTolerance:", (), f64 => FOLLOW_EVERY / 3.);
                    self.follow_timer = msg!(timer, c"retain", Id);
                }
            } else if !on && !self.follow_timer.is_null() {
                msg!(self.follow_timer, c"invalidate", ());
                msg!(self.follow_timer, c"release", ());
                self.follow_timer = null_mut();
            }
        }
    }

    /// Message cards that appeared since the last look: Jupie tells them.
    pub(super) fn watch_cards(&mut self, events: &mut Vec<UiInput>) {
        let Some(seen) = self.cards.as_mut() else {
            return;
        };
        let now: HashSet<u32> = super::super::cards::window_ids().into_iter().collect();
        for &id in now.difference(seen) {
            let chars = card_chars(id);
            if chars > 0 {
                events.push(UiInput::CardShown(chars));
            }
        }
        *seen = now;
    }

    /// After the panel surface drew. `was_open` says whether it was placed
    /// before. True while a closing panel must stay ordered.
    pub(super) fn panel_moved(&mut self, panel: &mut Surface, was_open: bool) -> bool {
        let open = panel.placement.is_some();
        if !self.hosting() {
            if self.panel.closing.is_some() {
                self.end_close(panel);
            }
            return false;
        }
        let calm = reduce_motion();
        if open && !was_open {
            // Opening, from closed or from a close still fading.
            self.panel.closing = None;
            let up = self.frame.as_ref().is_some_and(|f| f.panel_up);
            self.panel.up = up;
            let window = panel.window.0;
            unsafe {
                let end = appkit_frame(window);
                let mut start = end;
                if !calm {
                    // From 6 px toward the orb, like `translateY(∓6px)`.
                    start.origin.y += if up { -MENU_TRAVEL } else { MENU_TRAVEL };
                }
                if !panel.ordered {
                    msg!(window, c"setAlphaValue:", (), f64 => 0.);
                    msg!(window, c"setFrame:display:", (), CGRect => start, ObjcBool => NO);
                }
                animate(window, 1., end);
            }
            return false;
        }
        if !open && was_open && panel.ordered {
            let window = panel.window.0;
            unsafe {
                let mut end = appkit_frame(window);
                if !calm {
                    end.origin.y += if self.panel.up { -MENU_TRAVEL } else { MENU_TRAVEL };
                }
                animate(window, 0., end);
            }
            self.panel.closing = Some(Instant::now() + Duration::from_secs_f64(MENU_SECONDS + 0.02));
            self.wake_after(MENU_SECONDS + 0.03);
            return true;
        }
        self.panel.closing.is_some() && !open
    }

    /// Finish a close: order the panel out and restore it for the next open.
    fn end_close(&mut self, panel: &mut Surface) -> bool {
        if self.panel.closing.take().is_none() {
            return false;
        }
        unsafe {
            if !self.panel.timer.is_null() {
                msg!(self.panel.timer, c"invalidate", ());
                msg!(self.panel.timer, c"release", ());
                self.panel.timer = null_mut();
            }
            if panel.placement.is_none() {
                panel.order(false);
            }
            msg!(panel.window.0, c"setAlphaValue:", (), f64 => 1.);
        }
        true
    }

    fn wake_after(&mut self, seconds: f64) {
        if self.delegate.is_null() {
            return;
        }
        unsafe {
            if !self.panel.timer.is_null() {
                msg!(self.panel.timer, c"invalidate", ());
                msg!(self.panel.timer, c"release", ());
            }
            let timer = msg!(class(c"NSTimer"), c"scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:", Id,
                f64 => seconds, Id => self.delegate,
                Id => sel_registerName(c"deskdiveTick:".as_ptr()), Id => null_mut(), ObjcBool => NO);
            self.panel.timer = if timer.is_null() { null_mut() } else { msg!(timer, c"retain", Id) };
        }
    }
}

/// A window's frame in AppKit's bottom-left points.
unsafe fn appkit_frame(window: Id) -> CGRect {
    unsafe { screen_property(window, sel_registerName(c"frame".as_ptr())) }
}

/// Fade a window to `alpha` while it moves to `frame`, with CSS `ease`.
unsafe fn animate(window: Id, alpha: f64, frame: CGRect) {
    unsafe {
        let context = class(c"NSAnimationContext");
        msg!(context, c"beginGrouping", ());
        let current = msg!(context, c"currentContext", Id);
        msg!(current, c"setDuration:", (), f64 => MENU_SECONDS);
        let ease = msg!(class(c"CAMediaTimingFunction"), c"functionWithControlPoints::::", Id,
            f32 => 0.25, f32 => 0.1, f32 => 0.25, f32 => 1.);
        if !ease.is_null() {
            msg!(current, c"setTimingFunction:", (), Id => ease);
        }
        let animator = msg!(window, c"animator", Id);
        msg!(animator, c"setAlphaValue:", (), f64 => alpha);
        msg!(animator, c"setFrame:display:", (), CGRect => frame, ObjcBool => YES);
        msg!(context, c"endGrouping", ());
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.timer(false);
        unsafe {
            if !self.panel.timer.is_null() {
                msg!(self.panel.timer, c"invalidate", ());
                msg!(self.panel.timer, c"release", ());
            }
            if !self.web.is_null() {
                msg!(self.web, c"setNavigationDelegate:", (), Id => null_mut());
                msg!(self.web, c"removeFromSuperview", ());
                msg!(self.web, c"release", ());
            }
            for object in [self.delegate, self.glass, self.root] {
                if !object.is_null() {
                    msg!(object, c"release", ());
                }
            }
        }
    }
}
