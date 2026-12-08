//! The little vector and quaternion maths the gyro filter and the panel's
//! view need.

pub type Vec3 = [f32; 3];

pub fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn scale(a: Vec3, k: f32) -> Vec3 {
    [a[0] * k, a[1] * k, a[2] * k]
}

pub fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

pub fn length(a: Vec3) -> f32 {
    dot(a, a).sqrt()
}

pub fn normalize(a: Vec3) -> Vec3 {
    let l = length(a);
    if l > 0.0 { scale(a, 1.0 / l) } else { a }
}

pub fn lerp(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    add(a, scale(sub(b, a), t))
}

/// A unit quaternion, `w` first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub w: f32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Quat {
    pub const IDENTITY: Quat = Quat { w: 1.0, x: 0.0, y: 0.0, z: 0.0 };

    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Quat {
        let (s, c) = (angle * 0.5).sin_cos();
        let a = normalize(axis);
        Quat { w: c, x: a[0] * s, y: a[1] * s, z: a[2] * s }
    }

    /// The shortest rotation taking unit vector `from` onto unit vector `to`.
    pub fn from_rotation_arc(from: Vec3, to: Vec3) -> Quat {
        let d = dot(from, to);
        if d < -0.999_999 {
            let mut axis = cross([1.0, 0.0, 0.0], from);
            if length(axis) < 1e-6 {
                axis = cross([0.0, 1.0, 0.0], from);
            }
            return Quat::from_axis_angle(axis, std::f32::consts::PI);
        }
        let c = cross(from, to);
        Quat { w: 1.0 + d, x: c[0], y: c[1], z: c[2] }.normalize()
    }

    pub fn normalize(self) -> Quat {
        let n = (self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if n < 1e-9 { Quat::IDENTITY } else { Quat { w: self.w / n, x: self.x / n, y: self.y / n, z: self.z / n } }
    }

    pub fn rotate(self, v: Vec3) -> Vec3 {
        let u = [self.x, self.y, self.z];
        let t = scale(cross(u, v), 2.0);
        add(add(v, scale(t, self.w)), cross(u, t))
    }

    fn dot(self, b: Quat) -> f32 {
        self.w * b.w + self.x * b.x + self.y * b.y + self.z * b.z
    }

    /// `t` of the way to `b` along the shorter arc.
    pub fn slerp(self, b: Quat, t: f32) -> Quat {
        let mut d = self.dot(b);
        let b = if d < 0.0 {
            d = -d;
            Quat { w: -b.w, x: -b.x, y: -b.y, z: -b.z }
        } else {
            b
        };
        if d > 0.9995 {
            let l = |p: f32, q: f32| p + (q - p) * t;
            return Quat { w: l(self.w, b.w), x: l(self.x, b.x), y: l(self.y, b.y), z: l(self.z, b.z) }.normalize();
        }
        let theta = d.acos();
        let s = theta.sin();
        let (wa, wb) = (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s);
        Quat { w: self.w * wa + b.w * wb, x: self.x * wa + b.x * wb, y: self.y * wa + b.y * wb, z: self.z * wa + b.z * wb }.normalize()
    }

    /// The angle between two orientations, in degrees.
    pub fn apart_deg(self, b: Quat) -> f32 {
        2.0 * self.dot(b).abs().min(1.0).acos().to_degrees()
    }
}

impl std::ops::Mul for Quat {
    type Output = Quat;

    fn mul(self, b: Quat) -> Quat {
        let a = self;
        Quat {
            w: a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
            x: a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
            y: a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
            z: a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        length(sub(a, b)) < 1e-4
    }

    #[test]
    fn a_quarter_turn_about_y_takes_z_to_x() {
        let q = Quat::from_axis_angle([0.0, 1.0, 0.0], std::f32::consts::FRAC_PI_2);
        assert!(close(q.rotate([0.0, 0.0, 1.0]), [1.0, 0.0, 0.0]));
    }

    #[test]
    fn the_rotation_arc_lands_on_its_target() {
        let from = normalize([0.3, 0.9, -0.2]);
        let q = Quat::from_rotation_arc(from, [0.0, 1.0, 0.0]);
        assert!(close(q.rotate(from), [0.0, 1.0, 0.0]));
        let flip = Quat::from_rotation_arc([0.0, -1.0, 0.0], [0.0, 1.0, 0.0]);
        assert!(close(flip.rotate([0.0, -1.0, 0.0]), [0.0, 1.0, 0.0]));
    }

    #[test]
    fn slerp_goes_half_way() {
        let a = Quat::IDENTITY;
        let b = Quat::from_axis_angle([0.0, 0.0, 1.0], 1.0);
        assert!((a.slerp(b, 0.5).apart_deg(a) - 1.0f32.to_degrees() / 2.0).abs() < 0.01);
    }
}
