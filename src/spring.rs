//! 弹簧：与 island-v3/src/main.cpp 的 Spring 逐行等价。
//!
//! 苹果 .bouncy / 面板展开：展开 response 0.35 ζ0.80，收起 response 0.28 ζ0.92。
//! 1ms 子步半隐式积分（先积分速度再积分位置），与 C++ 完全一致。

/// 一条弹簧的调参。
#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    pub response: f64,
    pub zeta: f64,
}

pub const OPEN_TUNING: Tuning = Tuning { response: 0.35, zeta: 0.80 };
pub const CLOSE_TUNING: Tuning = Tuning { response: 0.28, zeta: 0.92 };

#[derive(Clone, Copy, Debug, Default)]
pub struct Spring {
    pub value: f64,
    pub target: f64,
    pub velocity: f64,
    pub stiffness: f64,
    pub damping: f64,
    pub peak: f64,
}

impl Spring {
    pub fn new(tuning: Tuning) -> Self {
        let mut s = Spring { stiffness: 1.0, damping: 1.0, ..Default::default() };
        s.retune(tuning);
        s
    }

    /// omega = 2π / response；stiffness = ω²；damping = 2ζω。
    pub fn retune(&mut self, t: Tuning) {
        let omega = 2.0 * std::f64::consts::PI / t.response;
        self.stiffness = omega * omega;
        self.damping = 2.0 * t.zeta * omega;
    }

    pub fn restart(&mut self, goal: f64) {
        self.target = goal;
        self.peak = self.value;
    }

    /// 返回是否仍在运动。dt 上限 0.05s，子步固定 1ms。
    pub fn step(&mut self, dt: f64) -> bool {
        if dt <= 0.0 {
            return false;
        }
        let dt = if dt > 0.05 { 0.05 } else { dt };
        let steps = (dt / 0.001).ceil() as i32;
        let h = dt / steps as f64;
        for _ in 0..steps {
            let accel = -self.stiffness * (self.value - self.target) - self.damping * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
            if self.value > self.peak {
                self.peak = self.value;
            }
        }
        let moving = (self.target - self.value).abs() > 0.0015 || self.velocity.abs() > 0.02;
        if !moving {
            self.value = self.target;
            self.velocity = 0.0;
        }
        moving
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settles_on_target() {
        let mut s = Spring::new(OPEN_TUNING);
        s.restart(1.0);
        let mut moving = true;
        let mut n = 0;
        while moving && n < 5000 {
            moving = s.step(0.016);
            n += 1;
        }
        assert!(!moving);
        assert!((s.value - 1.0).abs() < 1e-6);
        assert_eq!(s.velocity, 0.0);
    }

    #[test]
    fn close_is_more_damped_than_open() {
        assert!(CLOSE_TUNING.zeta > OPEN_TUNING.zeta);
        assert!(CLOSE_TUNING.response < OPEN_TUNING.response);
    }
}
