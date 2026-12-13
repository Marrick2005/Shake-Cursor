//! Shake recognition lives entirely in the raw mouse's coordinate system.
//! Positions used for drawing, including pointer acceleration, never feed back here.
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tuning {
    pub scale_tenths: u32,
    pub sensitivity: u32,
    pub window_ms: u32,
    pub reversals: u32,
    pub grow_ms: u32,
    pub hold_ms: u32,
    pub shrink_ms: u32,
    pub cooldown_ms: u32,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            scale_tenths: 40,
            sensitivity: 60,
            window_ms: 450,
            reversals: 3,
            grow_ms: 100,
            hold_ms: 400,
            shrink_ms: 250,
            cooldown_ms: 250,
        }
    }
}

/// The editor and the on-disk parser share a single set of limits.
pub struct Slider {
    pub key: &'static str,
    pub label: &'static str,
    pub min: u32,
    pub max: u32,
    pub get: fn(&Tuning) -> u32,
    pub set: fn(&mut Tuning, u32),
}

macro_rules! slider {
    ($field:ident, $label:literal, $min:literal, $max:literal) => {
        Slider {
            key: stringify!($field),
            label: $label,
            min: $min,
            max: $max,
            get: |s| s.$field,
            set: |s, v| s.$field = v.clamp($min, $max),
        }
    };
}

pub const SLIDERS: [Slider; 8] = [
    slider!(scale_tenths, "最大倍率", 15, 80),
    slider!(sensitivity, "摇晃灵敏度", 1, 100),
    slider!(window_ms, "识别时间窗口", 200, 1000),
    slider!(reversals, "最少反向次数", 2, 8),
    slider!(grow_ms, "放大时间", 30, 500),
    slider!(hold_ms, "保持时间", 0, 3000),
    slider!(shrink_ms, "缩回时间", 50, 1000),
    slider!(cooldown_ms, "触发冷却", 0, 1500),
];

impl Tuning {
    pub fn max_scale(self) -> f32 {
        self.scale_tenths as f32 / 10.0
    }
}

#[derive(Default, Clone, Copy, Debug)]
struct Sample {
    t: u64,
    x: f32,
    y: f32,
}

const BIN_MS: u64 = 4;
const MAX_BINS: usize = 1000 / BIN_MS as usize + 1;

pub struct Detector {
    samples: VecDeque<Sample>,
    last_pulse: Option<u64>,
}

impl Default for Detector {
    fn default() -> Self {
        Self {
            samples: VecDeque::with_capacity(MAX_BINS),
            last_pulse: None,
        }
    }
}

impl Detector {
    pub fn reset(&mut self) {
        self.samples.clear();
        self.last_pulse = None;
    }

    /// Insert a relative packet. One returned pulse corresponds to one new stroke,
    /// not a frame or a packet. The bins keep the cost bounded even at 8000 Hz.
    pub fn push(&mut self, now: u64, dx: i32, dy: i32, cfg: Tuning) -> bool {
        if (dx, dy) == (0, 0) {
            return false;
        }
        if let Some(last) = self.samples.back_mut() {
            let gap = now.saturating_sub(last.t);
            if gap < BIN_MS {
                last.x += dx as f32;
                last.y += dy as f32;
                return false;
            }
            if gap > (cfg.window_ms as u64 / 2).min(160) {
                self.reset();
            }
        }
        while self
            .samples
            .front()
            .is_some_and(|s| now.saturating_sub(s.t) > cfg.window_ms as u64)
        {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample {
            t: now,
            x: dx as f32,
            y: dy as f32,
        });
        if self.samples.len() < (cfg.reversals as usize + 1) * 2
            || self.last_pulse.is_some_and(|t| now.saturating_sub(t) < 16)
        {
            return false;
        }
        if let Some(turn) = self.analyse(cfg)
            && self.last_pulse.is_none_or(|t| turn > t)
        {
            self.last_pulse = Some(now);
            return true;
        }
        false
    }

    fn analyse(&self, cfg: Tuning) -> Option<u64> {
        // The principal direction uses length-weighted unit vectors. Opposite
        // directions reinforce one another, perpendicular directions cancel.
        let (mut xx_yy, mut xy2, mut length, mut x, mut y) = (0., 0., 0., 0., 0.);
        let (mut signed_area, mut absolute_area) = (0_f32, 0_f32);
        let (mut left, mut right, mut top, mut bottom) = (0_f32, 0_f32, 0_f32, 0_f32);
        for d in &self.samples {
            let len = (d.x * d.x + d.y * d.y).sqrt();
            if len < 1.0 {
                continue;
            }
            xx_yy += (d.x * d.x - d.y * d.y) / len;
            xy2 += 2.0 * d.x * d.y / len;
            length += len;
            let area = x * d.y - y * d.x;
            signed_area += area;
            absolute_area += area.abs();
            x += d.x;
            y += d.y;
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
        }
        // At the default sensitivity a committed stroke is 80 raw counts.
        let required = 24.0 + 1.4 * (100 - cfg.sensitivity) as f32;
        let strokes = (cfg.reversals + 1) as f32;
        if length < required * strokes || x * x + y * y > (0.35 * length).powi(2) {
            return None;
        }
        let coherence = (xx_yy * xx_yy + xy2 * xy2).sqrt() / length;
        if (1.0 + coherence) * 0.5 < 0.85 {
            return None;
        }
        // A very flat ellipse may still have a strong principal direction.
        // Reject sustained rotation with significant enclosed area.
        let span = (right - left).hypot(bottom - top);
        if signed_area.abs() > 0.72 * absolute_area && signed_area.abs() > 0.10 * length * span {
            return None;
        }

        let (sy, sx) = (0.5 * xy2.atan2(xx_yy)).sin_cos();
        let mut pos = 0_f32;
        let (mut high, mut low) = (0_f32, 0_f32);
        let (mut high_time, mut low_time) = (self.samples.front()?.t, self.samples.front()?.t);
        let (mut sign, mut count, mut last_turn) = (0_i8, 0, 0);
        for d in &self.samples {
            pos += sx * d.x + sy * d.y;
            if pos > high {
                high = pos;
                high_time = d.t;
            }
            if pos < low {
                low = pos;
                low_time = d.t;
            }
            // Hysteresis: a sub-threshold wiggle never counts as a reversal.
            if sign <= 0 && pos - low >= required {
                sign = 1;
                count += 1;
                last_turn = low_time;
                high = pos;
                high_time = d.t;
            } else if sign >= 0 && high - pos >= required {
                sign = -1;
                count += 1;
                last_turn = high_time;
                low = pos;
                low_time = d.t;
            }
        }
        (count > cfg.reversals).then_some(last_turn)
    }
}

#[derive(Default)]
pub struct Animation {
    grow_start: u64,
    from: f32,
    target: f32,
    ready_at: u64,
}

impl Animation {
    pub fn active(&self) -> bool {
        self.target > 1.0
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn pulse(&mut self, now: u64, cfg: Tuning) -> bool {
        if now < self.ready_at {
            return false;
        }
        let from = self.value(now, cfg);
        self.grow_start = now;
        self.from = from.max(1.0);
        self.target = if self.active() {
            self.target + 0.5
        } else {
            2.0
        }
        .min(cfg.max_scale());
        true
    }

    pub fn preview(&mut self, now: u64, cfg: Tuning) {
        *self = Self {
            from: 1.0,
            target: cfg.max_scale(),
            grow_start: now,
            ready_at: 0,
        };
    }

    pub fn value(&self, now: u64, cfg: Tuning) -> f32 {
        if !self.active() {
            return 1.0;
        }
        let age = now.saturating_sub(self.grow_start);
        let grow = cfg.grow_ms as u64;
        let hold_end = grow + cfg.hold_ms as u64;
        let peak = self.target.min(cfg.max_scale());
        if age < grow {
            // Ease out rapidly, then settle without overshoot.
            let t = age as f32 / grow as f32;
            peak - (peak - self.from) * (1.0 - t).powi(3)
        } else if age < hold_end {
            peak
        } else {
            let t = ((age - hold_end) as f32 / cfg.shrink_ms as f32).min(1.0);
            peak + (1.0 - peak) * t * t * (3.0 - 2.0 * t)
        }
    }

    /// The renderer calls this on each frame. None means no further frames.
    pub fn frame(&mut self, now: u64, cfg: Tuning) -> Option<f32> {
        let end = cfg.grow_ms + cfg.hold_ms + cfg.shrink_ms;
        if !self.active() {
            return None;
        }
        if now.saturating_sub(self.grow_start) >= end as u64 {
            self.target = 0.0;
            self.ready_at = now + cfg.cooldown_ms as u64;
            return None;
        }
        Some(self.value(now, cfg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::{PI, TAU};

    fn replay(hz: u32, duration: u32, cfg: Tuning, point: impl Fn(f32) -> (f32, f32)) -> usize {
        let mut detector = Detector::default();
        let (x, y) = point(0.0);
        let mut prev = (x.round() as i32, y.round() as i32);
        let mut pulses = 0;
        for i in 1..=duration * hz / 1000 {
            let (x, y) = point(i as f32 / hz as f32);
            let p = (x.round() as i32, y.round() as i32);
            pulses +=
                detector.push((1000 * i / hz) as u64, p.0 - prev.0, p.1 - prev.1, cfg) as usize;
            prev = p;
        }
        assert!(detector.samples.len() <= MAX_BINS);
        pulses
    }

    #[test]
    fn recognises_twenty_angles_across_poll_rates() {
        for hz in [125, 1000, 8000] {
            for i in 0..20 {
                let (sy, sx) = (PI * i as f32 / 20.).sin_cos();
                let n = replay(hz, 520, Tuning::default(), |t| {
                    let x = 120. * (TAU * 6.0 * t).cos();
                    let y = 8. * (TAU * 10.5 * t).sin() + t * 40.;
                    (x * sx - y * sy, x * sy + y * sx)
                });
                assert!((2..=4).contains(&n), "rate={hz}, angle={i}, pulses={n}");
            }
        }
    }

    #[test]
    fn rejects_flicks_circles_ellipses_and_jitter() {
        for hz in [125, 1000, 8000] {
            for i in 0..25 {
                let f = TAU * (2.0 + i as f32 * 0.4);
                for (a, b) in [(180., 180.), (230., 70.), (22., 0.)] {
                    let n = replay(hz, 1100, Tuning::default(), |t| {
                        (a * (f * t).cos(), b * (f * t).sin())
                    });
                    assert_eq!(n, 0, "hz={hz}, f={f}, a={a}, b={b}");
                }
                assert_eq!(
                    replay(hz, 600, Tuning::default(), |t| {
                        (
                            3000. * t + (f * t).sin() * 65.0,
                            300. * t + (t * f).cos() * 20.,
                        )
                    }),
                    0
                );
            }
        }
    }

    #[test]
    fn sensitivity_and_reversal_limits_have_an_effect() {
        let p = |t: f32| (35.0 * (6.0 * TAU * t).cos(), 0.0);
        assert_eq!(replay(1000, 500, Tuning::default(), p), 0);
        let tuned = Tuning {
            sensitivity: 90,
            ..Default::default()
        };
        assert!(replay(1000, 500, tuned, p) > 0);
        assert_eq!(
            replay(
                1000,
                500,
                Tuning {
                    reversals: 8,
                    ..tuned
                },
                p
            ),
            0
        );
    }

    #[test]
    fn uneven_strokes_and_drifting_loops_are_distinguishable() {
        // Vary initial phase, angle, eccentricity, lateral noise, stroke length
        // and instantaneous speed. Keep the sequence deterministic on every run.
        for hz in [125, 1000, 8000] {
            let mut shakes = 0;
            let mut circles = 0;
            for i in 0..100 {
                let (sy, sx) = (TAU * (i * 37 % 100) as f32 / 100.).sin_cos();
                let phase = (i * 43 % 100) as f32 * TAU / 100.;
                let speed = 4.8 + (i * 19 % 100) as f32 / 23.;
                let radius = 90. + (i * 13 % 180) as f32;
                let narrow = 0.20 + (i * 31 % 81) as f32 / 100.;
                let angle = |t: f32| phase + TAU * speed * t + 0.22 * (t * 14.).sin();
                let rotate = |x, y| (sx * x - sy * y, sy * x + sx * y);
                let hit = replay(hz, 590, Tuning::default(), |t| {
                    let a = angle(t);
                    let x = radius * (1. + 0.17 * (t * 16.).sin()) * a.cos();
                    let y = radius * (0.075 * (1.61 * a).cos() + 0.036 * (2.3 * a).sin());
                    rotate(x + t * 42., y - t * 48.)
                });
                shakes += usize::from(hit != 0);
                let hit = replay(hz, 720, Tuning::default(), |t| {
                    let a = angle(t);
                    rotate(
                        radius * a.cos() + t * 57.,
                        radius * narrow * a.sin() - t * 40.,
                    )
                });
                circles += usize::from(hit != 0);
            }
            println!("{hz} Hz, uneven shakes {shakes}/100, drifting loops {circles}/100");
            assert!(shakes >= 95);
            assert_eq!(circles, 0);
        }
    }

    #[test]
    fn interrupted_gesture_cannot_resume() {
        let mut detector = Detector::default();
        for t in 0..40 {
            if t == 20 {
                detector.reset();
            }
            assert!(!detector.push(
                t * 8,
                if (t / 10) % 2 == 0 { 20 } else { -20 },
                0,
                Tuning::default()
            ));
        }
    }

    #[test]
    fn animation_is_continuous_limited_and_cools_down() {
        let cfg = Tuning::default();
        let mut a = Animation::default();
        assert!(a.pulse(0, cfg));
        assert_eq!(a.frame(100, cfg), Some(2.0));
        assert_eq!(a.frame(625, cfg), Some(1.5));
        assert!(a.pulse(625, cfg));
        assert_eq!(a.frame(625, cfg), Some(1.5));
        assert_eq!(a.frame(725, cfg), Some(2.5));
        for t in 1..10 {
            assert!(a.pulse(725 + 100 * t, cfg));
        }
        assert_eq!(a.frame(1725, cfg), Some(4.0));
        assert!(a.frame(2375, cfg).is_none());
        assert!(!a.pulse(2500, cfg));
        assert!(a.pulse(2625, cfg));
        a.reset();
        assert!(a.frame(2650, cfg).is_none());
    }
}
