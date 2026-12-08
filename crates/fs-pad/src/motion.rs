//! A complementary filter over a controller's IMU. Its axes match the
//! model's: x right, y up, z toward the player.

use crate::math::{self, Quat, Vec3};

/// Fraction of the gap to the accelerometer's tilt closed per second. Low
/// enough that a shake does not yank the model around, high enough to undo
/// gyro drift in pitch and roll within a few seconds. Yaw has no reference
/// and drifts until the next recenter.
const TILT_GAIN: f32 = 0.6;
/// Below this rate (deg/s) and near 1 g the pad counts as resting, and the
/// gyro reading feeds the bias estimate.
const REST_RATE: f32 = 3.0;
const BIAS_GAIN: f32 = 0.02;
const UP: Vec3 = [0.0, 1.0, 0.0];

pub struct Fusion {
    pub orientation: Quat,
    bias: Vec3,
    last_us: Option<u32>,
}

impl Default for Fusion {
    fn default() -> Self {
        Self { orientation: Quat::IDENTITY, bias: [0.0; 3], last_us: None }
    }
}

impl Fusion {
    /// Level the model with the current gravity reading and zero its yaw.
    pub fn recenter(&mut self, accel: Vec3) {
        self.orientation = if math::dot(accel, accel) > 0.25 { Quat::from_rotation_arc(math::normalize(accel), UP) } else { Quat::IDENTITY };
    }

    /// `gyro` in deg/s, `accel` in g, `timestamp_us` off the sensor's own
    /// clock.
    pub fn update(&mut self, gyro: Vec3, accel: Vec3, timestamp_us: u32) {
        let Some(last) = self.last_us.replace(timestamp_us) else { return };
        let dt = timestamp_us.wrapping_sub(last) as f32 * 1e-6;
        if !(0.0..0.1).contains(&dt) {
            return;
        }

        let resting = math::length(math::sub(gyro, self.bias)) < REST_RATE && (math::length(accel) - 1.0).abs() < 0.05;
        if resting {
            self.bias = math::lerp(self.bias, gyro, BIAS_GAIN);
        }

        let rate = math::scale(math::sub(gyro, self.bias), std::f32::consts::PI / 180.0);
        let angle = math::length(rate) * dt;
        if angle > 0.0 {
            self.orientation = (self.orientation * Quat::from_axis_angle(rate, angle)).normalize();
        }

        let g = math::length(accel);
        if (0.7..1.3).contains(&g) {
            let measured_up = self.orientation.rotate(math::scale(accel, 1.0 / g));
            let correction = Quat::from_rotation_arc(measured_up, UP);
            let step = Quat::IDENTITY.slerp(correction, (TILT_GAIN * dt).min(1.0));
            self.orientation = (step * self.orientation).normalize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_steady_turn_integrates_to_its_angle() {
        let mut f = Fusion::default();
        f.recenter([0.0, 1.0, 0.0]);
        // 90 deg/s about y for one second at 250 Hz, gravity straight up.
        for i in 0..=250u32 {
            f.update([0.0, 90.0, 0.0], [0.0, 1.0, 0.0], i * 4000);
        }
        let ahead = f.orientation.rotate([0.0, 0.0, 1.0]);
        assert!((ahead[0] - 1.0).abs() < 0.05, "facing +x after a quarter turn: {ahead:?}");
    }

    #[test]
    fn recentering_levels_a_tilted_pad() {
        let mut f = Fusion::default();
        f.recenter(math::normalize([0.5, 1.0, 0.0]));
        let up = f.orientation.rotate(math::normalize([0.5, 1.0, 0.0]));
        assert!(math::length(math::sub(up, UP)) < 1e-4);
    }
}
