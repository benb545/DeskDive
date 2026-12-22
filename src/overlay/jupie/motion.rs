//! The caption pill's and menu's motion, after the prototype's transitions.

use tokio::time::Instant;

/// A CSS `cubic-bezier(x1, y1, x2, y2)` timing function.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve(pub f32, pub f32, pub f32, pub f32);

/// The caption text width: `.34s cubic-bezier(.3,.8,.3,1)`.
pub const WIDTH: (f32, Curve) = (0.34, Curve(0.3, 0.8, 0.3, 1.));
/// The caption pill fading in and out: `.25s` with CSS `ease`.
pub const FADE: (f32, Curve) = (0.25, Curve(0.25, 0.1, 0.25, 1.));
/// The menu opening and closing: `.18s` with CSS `ease`, 6px of travel.
pub const MENU: (f32, Curve) = (0.18, Curve(0.25, 0.1, 0.25, 1.));
pub const MENU_TRAVEL: f32 = 6.;

impl Curve {
    /// The eased progress at `x` in [0, 1].
    pub fn at(self, x: f32) -> f32 {
        let Curve(x1, y1, x2, y2) = self;
        let x = x.clamp(0., 1.);
        if x == 0. || x == 1. {
            return x;
        }
        let bez = |t: f32, a: f32, b: f32| {
            let u = 1. - t;
            3. * u * u * t * a + 3. * u * t * t * b + t * t * t
        };
        // Solve x(t) = x by bisection: x(t) is monotonic for x1, x2 in [0, 1].
        let (mut lo, mut hi) = (0f32, 1f32);
        for _ in 0..30 {
            let mid = (lo + hi) / 2.;
            if bez(mid, x1, x2) < x {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        bez((lo + hi) / 2., y1, y2)
    }
}

/// A value moving to a target over a fixed time; retargeting starts from
/// wherever it is, like a CSS transition.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    timing: (f32, Curve),
}

impl Tween {
    pub fn rest(value: f32, now: Instant, timing: (f32, Curve)) -> Self {
        Self {
            from: value,
            to: value,
            start: now,
            timing,
        }
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// Move toward `to`; `instant` jumps there (Reduce motion).
    pub fn set(&mut self, to: f32, now: Instant, instant: bool) {
        if instant {
            *self = Self::rest(to, now, self.timing);
        } else if to != self.to {
            self.from = self.value(now);
            self.to = to;
            self.start = now;
        }
    }

    fn progress(&self, now: Instant) -> f32 {
        let (seconds, _) = self.timing;
        now.saturating_duration_since(self.start).as_secs_f32() / seconds
    }

    pub fn value(&self, now: Instant) -> f32 {
        let t = self.progress(now);
        if t >= 1. || self.from == self.to {
            return self.to;
        }
        self.from + (self.to - self.from) * self.timing.1.at(t)
    }

    pub fn moving(&self, now: Instant) -> bool {
        self.from != self.to && self.progress(now) < 1.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn curves_match_css() {
        let ease = FADE.1;
        assert_eq!(ease.at(0.), 0.);
        assert!((ease.at(1.) - 1.).abs() < 1e-4);
        // CSS ease at x = .5 is about .8024.
        assert!((ease.at(0.5) - 0.8024).abs() < 0.002, "{}", ease.at(0.5));
        // The width curve is a strong ease-out.
        let w = WIDTH.1;
        assert!(
            w.at(0.25) > 0.6 && w.at(0.5) > 0.9,
            "{} {}",
            w.at(0.25),
            w.at(0.5)
        );
        let mut last = 0.;
        for i in 0..=100 {
            let v = w.at(i as f32 / 100.);
            assert!(v >= last - 1e-5);
            last = v;
        }
    }

    #[test]
    fn tween_retargets_from_where_it_is() {
        let t0 = Instant::now();
        let mut t = Tween::rest(0., t0, WIDTH);
        assert!(!t.moving(t0));
        t.set(100., t0, false);
        let mid = t0 + Duration::from_millis(85);
        let v = t.value(mid);
        assert!(v > 30. && v < 100., "{v}");
        t.set(50., mid, false);
        assert_eq!(t.value(mid), v);
        assert!(t.moving(mid));
        let end = mid + Duration::from_millis(340);
        assert_eq!(t.value(end), 50.);
        assert!(!t.moving(end));
        t.set(10., end, true);
        assert_eq!(t.value(end), 10.);
        assert!(!t.moving(end));
    }
}
