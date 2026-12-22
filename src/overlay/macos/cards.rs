//! Card windows on macOS: one borderless panel per card, with the Pill's own
//! material behind the card's pixels.
//!
//! The card thread sends the latest frames; the main thread applies only the
//! newest set. A frame that moves a card changes its window frame and alpha
//! and nothing else: pixels cross to the main thread only when a card is
//! repainted (new content, hover, press, selection), never per animation
//! frame. Windows ignore the mouse except while the pointer is over an
//! option of an armed prompt; physical clicks there go back to the card
//! thread, synthetic ones are dropped.
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{c_char, c_void},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use core_graphics::{
    display::{CGPoint, CGRect, CGSize},
    event::EventField,
    sys::CGEventRef,
};

use super::appkit::{self, Display, Panel};
use crate::desktop::Rect;
use crate::desktop::macos::{
    Screen, marker,
    objc::{Id, NO, ObjcBool, YES, class, msg, rgba_bitmap, sel_registerName},
};
use crate::overlay::NativeOverlay;
use crate::overlay::cards::{
    Attach, CardError, CardFrame, CardOverlay, Indicator, Screen as CardScreen,
    runtime::{CardInput, CardSurfaces, publish_indicator, publish_screens, send_input},
};

unsafe extern "C" {
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn objc_disposeClassPair(class: Id);
    fn class_addMethod(
        class: Id,
        selector: Id,
        imp: *const c_void,
        types: *const c_char,
    ) -> ObjcBool;
}

#[repr(C)]
struct NSEdgeInsets {
    top: f64,
    left: f64,
    bottom: f64,
    right: f64,
}

/// Screens as the HUD last saw them, for mapping pixels to window frames on
/// the main thread and clicks back to pixels.
static SCREENS: Mutex<Vec<Screen>> = Mutex::new(Vec::new());
/// Window numbers of the card windows, for capture exclusion and the
/// intervention monitor (see the wiring notes in the module report).
static WINDOW_IDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// The newest frames not yet applied, and whether a task is queued for them.
static LATEST: Mutex<Option<Vec<CardFrame>>> = Mutex::new(None);
static QUEUED: AtomicBool = AtomicBool::new(false);
static REDUCE_MOTION: AtomicBool = AtomicBool::new(false);

/// Called by the HUD after every frame it hands to AppKit: the displays,
/// and the Pill with its open Quick Panel as the indicator cards attach to.
pub(super) fn observe(displays: &[Display], dock: &Display, pill: Rect, panel: Option<Rect>) {
    *SCREENS.lock().unwrap() = displays.iter().map(|d| d.screen).collect();
    publish_screens(
        displays
            .iter()
            .map(|d| CardScreen {
                id: d.screen.id.to_string(),
                bounds: d.screen.pixels,
                usable: d.usable,
                scale: d.scale as f32,
            })
            .collect(),
        Some(dock.screen.id.to_string()),
    );
    publish_indicator((pill.width > 1 || pill.height > 1).then(|| Indicator {
        body: pill,
        occupied: panel.into_iter().collect(),
        attach: Attach::Below,
    }));
}

/// Window numbers of the cards on screen now.
pub(crate) fn window_ids() -> Vec<u32> {
    WINDOW_IDS.lock().unwrap().clone()
}

/// Start the card thread, if AppKit runs on the main thread.
pub(crate) fn start() -> Option<CardOverlay> {
    // Probe the main thread once; without it nothing could ever draw.
    if !NativeOverlay::dispatch_appkit(|| {
        REDUCE_MOTION.store(appkit::reduce_motion(), Ordering::Relaxed)
    }) {
        return None;
    }
    CardOverlay::start(MacCards).ok()
}

struct MacCards;

/// Run on the main thread and wait for the answer.
fn call<T: Send + 'static>(task: impl FnOnce() -> T + Send + 'static) -> Result<T, CardError> {
    let (tx, rx) = mpsc::channel();
    if !NativeOverlay::dispatch_appkit(move || {
        let _ = tx.send(task());
    }) {
        return Err(CardError::Unavailable("run_with_appkit".into()));
    }
    rx.recv_timeout(Duration::from_secs(2))
        .map_err(|_| CardError::Unavailable("AppKit main thread".into()))
}

impl CardSurfaces for MacCards {
    fn present(&mut self, frames: &[CardFrame]) -> Result<(), CardError> {
        *LATEST.lock().unwrap() = Some(frames.to_vec());
        if QUEUED.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        if !NativeOverlay::dispatch_appkit(|| {
            QUEUED.store(false, Ordering::Release);
            if let Some(frames) = LATEST.lock().unwrap().take() {
                HOST.with(|host| host.borrow_mut().present(&frames));
            }
        }) {
            QUEUED.store(false, Ordering::Release);
            return Err(CardError::Unavailable("run_with_appkit".into()));
        }
        Ok(())
    }

    fn set_hidden(&mut self, hidden: bool) -> Result<(), CardError> {
        // Apply pending frames first, so nothing reappears after the hide.
        call(move || {
            HOST.with(|host| {
                let mut host = host.borrow_mut();
                if let Some(frames) = LATEST.lock().unwrap().take() {
                    host.present(&frames);
                }
                host.set_hidden(hidden);
            })
        })
    }

    fn pointer(&mut self) -> Option<(i32, i32)> {
        crate::desktop::macos::hud_pointer().ok().flatten()
    }

    fn reduce_motion(&mut self) -> bool {
        // Refresh in the background; the setting rarely changes.
        NativeOverlay::dispatch_appkit(|| {
            REDUCE_MOTION.store(appkit::reduce_motion(), Ordering::Relaxed)
        });
        REDUCE_MOTION.load(Ordering::Relaxed)
    }

    fn material(&self) -> bool {
        true
    }
}

thread_local! {
    static HOST: RefCell<Host> = RefCell::new(Host::default());
}

#[derive(Default)]
struct Host {
    windows: HashMap<u64, Window>,
    hidden: bool,
}

struct Window {
    panel: Panel,
    image: Id,
    rep: Id,
    size: (u32, u32),
    revision: u64,
    frame: CGRect,
    alpha: f64,
    ignoring: bool,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect::new(&CGPoint::new(x, y), &CGSize::new(w, h))
}

/// The AppKit frame (bottom-left points) for global physical pixels.
fn appkit_frame(
    screens: &[Screen],
    screen_id: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> Option<CGRect> {
    let screen = screens.iter().find(|s| s.id.to_string() == screen_id)?;
    let primary = screens
        .iter()
        .find(|s| s.points.origin.x == 0. && s.points.origin.y == 0.)
        .or(screens.first())?;
    let scale = screen.scale;
    let left = screen.points.origin.x + (f64::from(x) - f64::from(screen.pixels.x)) / scale;
    let top = screen.points.origin.y + (f64::from(y) - f64::from(screen.pixels.y)) / scale;
    let (width, height) = (f64::from(w) / scale, f64::from(h) / scale);
    let bottom =
        crate::overlay::layout::appkit_geometry::flip_y(primary.points.size.height, top, height);
    Some(rect(left, bottom, width, height))
}

/// Global top-left points to physical pixels.
fn global_pixels(p: CGPoint) -> Option<(i32, i32)> {
    let screens = SCREENS.lock().unwrap();
    let s = screens.iter().find(|s| s.points.contains(&p))?;
    Some((
        s.pixels.x + ((p.x - s.points.origin.x) * s.scale).floor() as i32,
        s.pixels.y + ((p.y - s.points.origin.y) * s.scale).floor() as i32,
    ))
}

impl Host {
    fn present(&mut self, frames: &[CardFrame]) {
        let screens = SCREENS.lock().unwrap().clone();
        self.windows
            .retain(|key, _| frames.iter().any(|f| f.key == *key));
        for f in frames {
            let Some(frame) = appkit_frame(&screens, &f.screen, f.x, f.y, f.w, f.h) else {
                continue;
            };
            let scale = screens
                .iter()
                .find(|s| s.id.to_string() == f.screen)
                .map_or(1., |s| s.scale);
            let size = (f.pixels.width(), f.pixels.height());
            let stale = self.windows.get(&f.key).is_some_and(|w| w.size != size);
            if stale {
                self.windows.remove(&f.key);
            }
            if let std::collections::hash_map::Entry::Vacant(slot) = self.windows.entry(f.key) {
                match Window::new(f, scale) {
                    Ok(window) => {
                        slot.insert(window);
                    }
                    Err(error) => {
                        tracing::debug!(%error, "cards: window");
                        continue;
                    }
                }
            }
            let hidden = self.hidden;
            let window = self.windows.get_mut(&f.key).expect("inserted");
            window.update(f, frame, hidden);
        }
        *WINDOW_IDS.lock().unwrap() = self.windows.values().map(|w| w.panel.id()).collect();
    }

    fn set_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
        for window in self.windows.values_mut() {
            window.panel.order(!hidden && window.alpha > 0.);
        }
    }
}

impl Window {
    fn new(f: &CardFrame, scale: f64) -> Result<Self, CardError> {
        let unavailable = |what: &str| CardError::Unavailable(what.into());
        let (w, h) = (f.pixels.width(), f.pixels.height());
        let size = CGSize::new(f64::from(w) / scale, f64::from(h) / scale);
        let panel = Panel::new(true, false).map_err(|e| CardError::Unavailable(e.to_string()))?;
        unsafe {
            let content = msg!(msg!(card_view_class()?, c"alloc", Id), c"initWithFrame:", Id,
                CGRect => rect(0., 0., size.width, size.height));
            if content.is_null() {
                return Err(unavailable("DeskDiveCardView"));
            }
            msg!(content, c"autorelease", Id);
            msg!(content, c"setAutoresizesSubviews:", (), ObjcBool => YES);
            let mask = crate::overlay::render::surface_mask(w, h, f.radius_px)
                .ok_or_else(|| unavailable("card mask"))?;
            let material = appkit::material_view(size, &mask)
                .map_err(|e| CardError::Unavailable(e.to_string()))?;
            // Keep the corners as the window scales during the pop.
            let image = msg!(material, c"maskImage", Id);
            if !image.is_null() {
                let r = f64::from(f.radius_px) / scale + 2.;
                msg!(image, c"setCapInsets:", (), NSEdgeInsets => NSEdgeInsets { top: r, left: r, bottom: r, right: r });
                msg!(image, c"setResizingMode:", (), isize => 1); // stretch
            }
            msg!(material, c"setAutoresizingMask:", (), usize => 18); // width and height
            msg!(content, c"addSubview:", (), Id => material);
            let rep = rgba_bitmap(w, h);
            if rep.is_null() {
                return Err(unavailable("NSBitmapImageRep"));
            }
            msg!(rep, c"setSize:", (), CGSize => size);
            let picture =
                msg!(msg!(class(c"NSImage"), c"alloc", Id), c"initWithSize:", Id, CGSize => size);
            msg!(picture, c"autorelease", Id);
            msg!(picture, c"setCacheMode:", (), usize => 3); // never: the rep changes in place
            msg!(picture, c"addRepresentation:", (), Id => rep);
            msg!(rep, c"release", ());
            let image = msg!(msg!(class(c"NSImageView"), c"alloc", Id), c"initWithFrame:", Id,
                CGRect => rect(0., 0., size.width, size.height));
            if image.is_null() {
                return Err(unavailable("NSImageView"));
            }
            msg!(image, c"autorelease", Id);
            msg!(image, c"setImageScaling:", (), usize => 1); // axes independently
            msg!(image, c"setImage:", (), Id => picture);
            msg!(image, c"setAutoresizingMask:", (), usize => 18);
            msg!(content, c"addSubview:", (), Id => image);
            msg!(panel.0, c"setContentView:", (), Id => content);
            msg!(panel.0, c"setHasShadow:", (), ObjcBool => YES);
            msg!(panel.0, c"setAlphaValue:", (), f64 => 0.);
            let window = Self {
                panel,
                image,
                rep,
                size: (w, h),
                revision: 0,
                frame: CGRect::default(),
                alpha: 0.,
                ignoring: true,
            };
            Ok(window)
        }
    }

    fn update(&mut self, f: &CardFrame, frame: CGRect, hidden: bool) {
        unsafe {
            if f.revision != self.revision {
                let dst = msg!(self.rep, c"bitmapData", *mut u8);
                if !dst.is_null()
                    && f.pixels.data().len() == (self.size.0 * self.size.1 * 4) as usize
                {
                    std::ptr::copy_nonoverlapping(
                        f.pixels.data().as_ptr(),
                        dst,
                        f.pixels.data().len(),
                    );
                    msg!(self.image, c"setNeedsDisplay:", (), ObjcBool => YES);
                    msg!(self.panel.0, c"invalidateShadow", ());
                }
                self.revision = f.revision;
            }
            let key = |r: CGRect| (r.origin.x, r.origin.y, r.size.width, r.size.height);
            if key(frame) != key(self.frame) {
                msg!(self.panel.0, c"setFrame:display:", (), CGRect => frame, ObjcBool => NO);
                self.frame = frame;
            }
            let alpha = f64::from(f.opacity);
            if (alpha - self.alpha).abs() > 1e-3 {
                msg!(self.panel.0, c"setAlphaValue:", (), f64 => alpha);
                if (self.alpha == 0.) != (alpha == 0.) || !hidden && alpha > 0. {
                    self.panel.order(!hidden && alpha > 0.);
                }
                self.alpha = alpha;
            }
            let ignoring = !f.interactive;
            if ignoring != self.ignoring {
                msg!(self.panel.0, c"setIgnoresMouseEvents:", (), ObjcBool => if ignoring { YES } else { NO });
                self.ignoring = ignoring;
            }
        }
    }
}

/// The content view: takes every click inside the card (the window decides
/// whether clicks reach it at all) and forwards physical ones.
fn card_view_class() -> Result<Id, CardError> {
    extern "C" fn hit_test(this: Id, _: Id, _: CGPoint) -> Id {
        this
    }
    extern "C" fn first_mouse(_: Id, _: Id, _: Id) -> ObjcBool {
        YES
    }
    extern "C" fn mouse_down(_: Id, _: Id, event: Id) {
        forward(event, true);
    }
    extern "C" fn mouse_up(_: Id, _: Id, event: Id) {
        forward(event, false);
    }
    let name = c"DeskDiveCardView";
    let existing = class(name);
    if !existing.is_null() {
        return Ok(existing);
    }
    let boolean = if cfg!(target_arch = "aarch64") {
        c"B@:@"
    } else {
        c"c@:@"
    };
    unsafe {
        let cls = objc_allocateClassPair(class(c"NSView"), name.as_ptr(), 0);
        let methods: [(&std::ffi::CStr, *const c_void, &std::ffi::CStr); 4] = [
            (c"hitTest:", hit_test as *const c_void, c"@@:{CGPoint=dd}"),
            (c"acceptsFirstMouse:", first_mouse as *const c_void, boolean),
            (c"mouseDown:", mouse_down as *const c_void, c"v@:@"),
            (c"mouseUp:", mouse_up as *const c_void, c"v@:@"),
        ];
        if cls.is_null()
            || methods.iter().any(|(selector, imp, types)| {
                class_addMethod(
                    cls,
                    sel_registerName(selector.as_ptr()),
                    *imp,
                    types.as_ptr(),
                ) == NO
            })
        {
            if !cls.is_null() {
                objc_disposeClassPair(cls);
            }
            return Err(CardError::Unavailable(
                "objc_allocateClassPair (NSView)".into(),
            ));
        }
        objc_registerClassPair(cls);
        Ok(cls)
    }
}

fn forward(event: Id, down: bool) {
    unsafe {
        let cg = msg!(event, c"CGEvent", CGEventRef);
        if cg.is_null() {
            return;
        }
        let source = (
            CGEventGetIntegerValueField(cg, EventField::EVENT_SOURCE_UNIX_PROCESS_ID),
            CGEventGetIntegerValueField(cg, EventField::EVENT_SOURCE_USER_DATA),
        );
        if !crate::overlay::native::appkit_physical_click(Some(source), marker()) {
            return;
        }
        let Some((x, y)) = global_pixels(CGEventGetLocation(cg)) else {
            return;
        };
        send_input(if down {
            CardInput::Press(x, y)
        } else {
            CardInput::Release(x, y)
        });
    }
}
