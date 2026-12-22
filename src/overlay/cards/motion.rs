//! Motion for cards: analytic springs and short fades, evaluated at any
//! instant so a frame drawn late lands where it should, and tests can step
//! time exactly. Nothing here asks for frames; the deck asks while any value
//! is still moving.
//!
//! The pop uses the response and damping of the Pill's caption words, so
//! cards and captions arrive with the same curve; a card starts nearer full
//! size than a word does.
use std::time::{Duration, Instant};

use crate::overlay::caption::{POP_DAMPING, POP_RESPONSE};

/// A spring by its response (seconds for one undamped period) and damping
/// fraction (1 settles without overshoot, below 1 overshoots a little).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub response: f32,
    pub damping: f32,
}

impl Spring {
    /// Cards making room for each other: quick and critically damped, so a
    /// move never passes its target and paths stay straight segments.
    pub const REFLOW: Spring = Spring {
        response: 0.42,
        damping: 1.,
    };
    /// A card arriving: the caption words' pop, a small overshoot past full
    /// size.
    pub const POP: Spring = Spring {
        response: POP_RESPONSE,
        damping: POP_DAMPING,
    };

    /// Displacement from the target and velocity after `t` seconds, starting
    /// from displacement `x0` and velocity `v0`.
    pub fn eval(self, x0: f32, v0: f32, t: f32) -> (f32, f32) {
        let w0 = std::f32::consts::TAU / self.response.max(0.01);
        let z = self.damping.max(0.);
        if z < 1. {
            let wd = w0 * (1. - z * z).sqrt();
            let a = x0;
            let b = (v0 + z * w0 * x0) / wd;
            let e = (-z * w0 * t).exp();
            let (s, c) = (wd * t).sin_cos();
            let x = e * (a * c + b * s);
            let v = e * ((b * wd - z * w0 * a) * c - (a * wd + z * w0 * b) * s);
            (x, v)
        } else {
            let a = x0;
            let b = v0 + w0 * x0;
            let e = (-w0 * t).exp();
            let x = e * (a + b * t);
            let v = e * (b - w0 * (a + b * t));
            (x, v)
        }
    }
}

/// One animated number that follows its target on a spring and keeps its
/// velocity when the target changes mid-flight.
#[derive(Clone, Copy, Debug)]
pub struct Animated {
    target: f32,
    x0: f32,
    v0: f32,
    start: Instant,
    spring: Spring,
    /// Below this displacement and velocity / 10 the value rests.
    epsilon: f32,
    resting: bool,
}

impl Animated {
    pub fn at(value: f32, epsilon: f32, now: Instant) -> Self {
        Self {
            target: value,
            x0: 0.,
            v0: 0.,
            start: now,
            spring: Spring::REFLOW,
            epsilon,
            resting: true,
        }
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    fn state(&self, now: Instant) -> (f32, f32) {
        if self.resting {
            return (0., 0.);
        }
        let t = now.saturating_duration_since(self.start).as_secs_f32();
        self.spring.eval(self.x0, self.v0, t)
    }

    pub fn value(&self, now: Instant) -> f32 {
        self.target + self.state(now).0
    }

    pub fn velocity(&self, now: Instant) -> f32 {
        self.state(now).1
    }

    /// Spring towards `target` from wherever the value is now.
    pub fn go(&mut self, target: f32, spring: Spring, now: Instant) {
        if target == self.target && (self.resting || spring == self.spring) {
            return;
        }
        let (x, v) = self.state(now);
        let value = self.target + x;
        self.x0 = value - target;
        self.v0 = v;
        self.target = target;
        self.spring = spring;
        self.start = now;
        self.resting = self.x0.abs() < self.epsilon && self.v0.abs() < self.epsilon * 10.;
    }

    /// Spring towards `target` from the value now, starting at rest. Cards
    /// moved together this way share one curve, so their relative paths are
    /// straight lines that can be checked for crossings.
    pub fn restart(&mut self, target: f32, spring: Spring, now: Instant) {
        let value = self.value(now);
        self.target = target;
        self.launch(value, spring, now);
    }

    /// Start from `from` at rest and spring to the current target.
    pub fn launch(&mut self, from: f32, spring: Spring, now: Instant) {
        self.x0 = from - self.target;
        self.v0 = 0.;
        self.spring = spring;
        self.start = now;
        self.resting = self.x0.abs() < self.epsilon;
    }

    pub fn jump(&mut self, value: f32) {
        self.target = value;
        self.x0 = 0.;
        self.v0 = 0.;
        self.resting = true;
    }

    /// Settle the value once it is within epsilon; true while it still moves.
    pub fn moving(&mut self, now: Instant) -> bool {
        if self.resting {
            return false;
        }
        let (x, v) = self.state(now);
        if x.abs() < self.epsilon && v.abs() < self.epsilon * 10. {
            self.resting = true;
            return false;
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    /// Fast start, gentle landing: things arriving.
    EaseOut,
    /// Gentle start, fast finish: things leaving.
    EaseIn,
}

/// A value that moves linearly in time through a curve, then rests.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
    curve: Curve,
}

impl Tween {
    pub fn rest(value: f32, now: Instant) -> Self {
        Self {
            from: value,
            to: value,
            start: now,
            duration: Duration::ZERO,
            curve: Curve::EaseOut,
        }
    }

    pub fn to(&self) -> f32 {
        self.to
    }

    /// Head for `to` from the current value. A later `start` delays it.
    pub fn go(&mut self, to: f32, duration: Duration, curve: Curve, now: Instant, start: Instant) {
        let from = self.value(now);
        *self = Self {
            from,
            to,
            start,
            duration,
            curve,
        };
    }

    pub fn value(&self, now: Instant) -> f32 {
        if now < self.start {
            return self.from;
        }
        if self.duration.is_zero() {
            return self.to;
        }
        let t =
            (now.duration_since(self.start).as_secs_f32() / self.duration.as_secs_f32()).min(1.);
        let k = match self.curve {
            Curve::EaseOut => 1. - (1. - t).powi(3),
            Curve::EaseIn => t * t,
        };
        self.from + (self.to - self.from) * k
    }

    pub fn moving(&self, now: Instant) -> bool {
        self.from != self.to && now < self.start + self.duration
    }

    pub fn done_at(&self) -> Instant {
        self.start + self.duration
    }
}

/// Timings, in one place so the reduced-motion path can swap them.
pub mod timing {
    use std::time::Duration;

    pub const FADE_IN: Duration = Duration::from_millis(180);
    pub const FADE_OUT: Duration = Duration::from_millis(200);
    /// Clear-all leaves newest first, a beat apart, capped.
    pub const STAGGER: Duration = Duration::from_millis(24);
    pub const STAGGER_MAX: Duration = Duration::from_millis(96);
    /// A pop starts at this scale and springs to 1.
    pub const POP_FROM: f32 = 0.9;
    /// A leaving card shrinks to this scale as it fades.
    pub const LEAVE_TO: f32 = 0.96;
    /// A chosen option stays visible this long before its prompt leaves.
    pub const SELECT_HOLD: Duration = Duration::from_millis(650);
    /// Clicks on a prompt count only after it has been fully visible this long.
    pub const ARM: Duration = Duration::from_millis(300);
    /// Reduce motion: dissolves instead of scaling and travel.
    pub const DISSOLVE: Duration = Duration::from_millis(150);
    pub const DISSOLVE_HALF: Duration = Duration::from_millis(110);
    /// One frame at 60 Hz.
    pub const FRAME: Duration = Duration::from_micros(16_667);
    /// Hover is sampled this often while a prompt is on screen.
    pub const POINTER_POLL: Duration = Duration::from_millis(33);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn springs_start_where_asked_and_settle_at_the_target() {
        for spring in [
            Spring::REFLOW,
            Spring::POP,
            Spring {
                response: 0.3,
                damping: 1.,
            },
        ] {
            let (x, v) = spring.eval(100., 0., 0.);
            assert!((x - 100.).abs() < 1e-3 && v.abs() < 1e-3);
            let (x, v) = spring.eval(100., 0., 2.);
            assert!(x.abs() < 0.01 && v.abs() < 0.1, "{spring:?}: {x} {v}");
        }
    }

    #[test]
    fn velocity_matches_the_derivative() {
        for spring in [
            Spring::REFLOW,
            Spring::POP,
            Spring {
                response: 0.5,
                damping: 1.,
            },
        ] {
            for t in [0.01f32, 0.1, 0.25] {
                let h = 1e-3;
                let (x1, _) = spring.eval(80., 300., t - h);
                let (x2, _) = spring.eval(80., 300., t + h);
                let (_, v) = spring.eval(80., 300., t);
                let numeric = (x2 - x1) / (2. * h);
                assert!(
                    (numeric - v).abs() < 2.,
                    "{spring:?} t={t}: {numeric} vs {v}"
                );
            }
        }
    }

    #[test]
    fn pop_overshoots_a_little_and_reflow_barely() {
        let peak = |spring: Spring| {
            (0..200)
                .map(|i| 1. + spring.eval(-0.1, 0., i as f32 / 200.).0)
                .fold(0f32, f32::max)
        };
        let pop = peak(Spring::POP);
        assert!(pop > 1.005 && pop < 1.03, "pop peaks at {pop}");
        let reflow = (0..200)
            .map(|i| Spring::REFLOW.eval(-100., 0., i as f32 / 200.).0)
            .fold(f32::MIN, f32::max);
        assert!(reflow < 1.5, "reflow overshoots {reflow} px of 100");
    }

    #[test]
    fn the_pop_is_the_caption_words_curve() {
        use crate::overlay::caption::{POP_FROM, pop_scale};
        for i in 0..60 {
            let t = i as f32 / 100.;
            let word = (1. - pop_scale(t)) / (1. - POP_FROM);
            let card = -Spring::POP.eval(timing::POP_FROM - 1., 0., t).0 / (1. - timing::POP_FROM);
            assert!((word - card).abs() < 1e-3, "t={t}: {word} vs {card}");
        }
    }

    #[test]
    fn retargeting_keeps_position_and_velocity() {
        let t0 = Instant::now();
        let mut a = Animated::at(0., 0.3, t0);
        a.go(100., Spring::REFLOW, t0);
        let mid = t0 + Duration::from_millis(80);
        let (p, v) = (a.value(mid), a.velocity(mid));
        a.go(40., Spring::REFLOW, mid);
        assert!((a.value(mid) - p).abs() < 1e-3);
        assert!((a.velocity(mid) - v).abs() < 1e-2);
        assert!(!a.moving(mid + Duration::from_secs(3)));
        assert_eq!(a.value(mid + Duration::from_secs(3)), 40.);
    }

    #[test]
    fn tweens_follow_their_curve_and_wait_for_a_delayed_start() {
        let t0 = Instant::now();
        let mut f = Tween::rest(1., t0);
        f.go(
            0.,
            Duration::from_millis(200),
            Curve::EaseIn,
            t0,
            t0 + Duration::from_millis(50),
        );
        assert_eq!(f.value(t0 + Duration::from_millis(40)), 1.);
        let half = f.value(t0 + Duration::from_millis(150));
        assert!((half - 0.75).abs() < 1e-3, "{half}");
        assert!(f.moving(t0 + Duration::from_millis(240)));
        assert!(!f.moving(t0 + Duration::from_millis(251)));
        assert_eq!(f.value(t0 + Duration::from_secs(1)), 0.);
    }
}
