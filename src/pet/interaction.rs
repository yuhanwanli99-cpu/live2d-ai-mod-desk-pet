//! 角色指针手势和目光跟随的纯计算。
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Pending,
    Drag,
    Record,
}

pub struct Press {
    began: Instant,
    action: Action,
}

impl Press {
    pub fn new(began: Instant) -> Self {
        Self {
            began,
            action: Action::Pending,
        }
    }

    pub fn moved(&mut self, x: i32, y: i32, dpi: u32) -> Action {
        if self.action == Action::Pending && self.beyond_threshold(x, y, dpi) {
            self.action = Action::Drag;
        }
        self.action
    }

    fn beyond_threshold(&self, x: i32, y: i32, dpi: u32) -> bool {
        i64::from(x.unsigned_abs().max(y.unsigned_abs())) * 96 > i64::from(dpi.max(96)) * 8
    }

    pub fn begin_recording(&mut self, now: Instant) -> bool {
        if self.action == Action::Pending
            && now.saturating_duration_since(self.began)
                >= Duration::from_millis(crate::pet::talk::HOLD_MS)
        {
            self.action = Action::Record;
            return true;
        }
        false
    }

    pub fn tap(&self, now: Instant) -> bool {
        self.action == Action::Pending
            && now.saturating_duration_since(self.began)
                < Duration::from_millis(crate::pet::talk::HOLD_MS)
    }
}

#[derive(Default)]
pub struct Gaze([f32; 2]);

impl Gaze {
    pub fn step(&mut self, target: Option<[f32; 2]>, elapsed: Duration) -> [f32; 2] {
        let ratio = 1.0 - (-elapsed.as_secs_f32() / 0.11).exp();
        for (current, target) in self.0.iter_mut().zip(target.unwrap_or_default()) {
            *current += (target.clamp(-0.75, 0.75) - *current) * ratio;
        }
        self.0
    }
}

/// 进入吸附区与离开边缘采用不同阈值。
pub fn snap_axis(
    point: i32,
    low: i32,
    high: i32,
    latched: Option<i32>,
    dpi: u32,
) -> (i32, Option<i32>) {
    let enter = super::bubble_layout::dpi_scale(10, dpi);
    let leave = super::bubble_layout::dpi_scale(24, dpi);
    let edge = latched
        .filter(|edge| (*edge - point).abs() <= leave)
        .or_else(|| {
            [low, high]
                .into_iter()
                .find(|edge| (*edge - point).abs() <= enter)
        });
    (edge.unwrap_or(point), edge)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_press_has_at_most_one_outcome() {
        let now = Instant::now();
        let mut press = Press::new(now);
        assert_eq!(press.moved(11, 0, 144), Action::Pending);
        assert!(press.tap(now));
        assert!(press.begin_recording(now + Duration::from_millis(300)));
        assert_eq!(press.moved(100, 0, 144), Action::Record);
        assert!(!press.tap(now));

        let mut press = Press::new(now);
        assert_eq!(press.moved(13, 0, 144), Action::Drag);
        assert!(!press.begin_recording(now + Duration::from_millis(300)));
    }

    #[test]
    fn gaze_moves_smoothly_and_returns_to_center() {
        let mut gaze = Gaze::default();
        let moved = gaze.step(Some([20., -20.]), Duration::from_millis(33));
        assert!(moved[0] > 0. && moved[0] < 0.75);
        assert_eq!(moved[0], -moved[1]);
        assert!(gaze.step(None, Duration::from_millis(33))[0] < moved[0]);
    }
}
