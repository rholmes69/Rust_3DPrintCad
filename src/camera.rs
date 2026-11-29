//! Orbit camera (Z-up) and per-frame projection helpers.

use eframe::egui::{pos2, Pos2, Rect};
use glam::{Mat4, Vec3};

pub const FOV: f32 = 0.785_398_2; // 45 degrees

pub struct Camera {
    pub target: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub dist: f32,
    pub ortho: bool,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            target: Vec3::new(0.0, 0.0, 0.0),
            yaw: (-62f32).to_radians(),
            pitch: 32f32.to_radians(),
            dist: 280.0,
            ortho: false,
        }
    }
}

impl Camera {
    pub fn eye(&self) -> Vec3 {
        self.target
            + self.dist
                * Vec3::new(
                    self.pitch.cos() * self.yaw.cos(),
                    self.pitch.cos() * self.yaw.sin(),
                    self.pitch.sin(),
                )
    }

    pub fn view(&self, rect: Rect) -> View {
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        let eye = self.eye();
        let v = Mat4::look_at_rh(eye, self.target, Vec3::Z);
        let p = if self.ortho {
            let hh = self.dist * (FOV * 0.5).tan();
            Mat4::orthographic_rh_gl(-hh * aspect, hh * aspect, -hh, hh, -self.dist * 20.0, self.dist * 20.0)
        } else {
            Mat4::perspective_rh_gl(FOV, aspect, (self.dist * 0.01).max(0.05), self.dist * 40.0 + 2000.0)
        };
        let vp = p * v;
        let fwd = (self.target - eye).normalize();
        let right = fwd.cross(Vec3::Z).normalize_or(Vec3::X);
        let up = right.cross(fwd);
        View { vp, inv: vp.inverse(), rect, eye, right, up, fwd }
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.yaw -= dx * 0.008;
        self.pitch = (self.pitch + dy * 0.008).clamp(-1.55, 1.55);
    }

    pub fn pan(&mut self, dx: f32, dy: f32, height_px: f32) {
        let scale = 2.0 * self.dist * (FOV * 0.5).tan() / height_px.max(1.0);
        let fwd = (self.target - self.eye()).normalize();
        let right = fwd.cross(Vec3::Z).normalize_or(Vec3::X);
        let up = right.cross(fwd);
        self.target += (-right * dx + up * dy) * scale;
    }

    pub fn zoom(&mut self, scroll: f32) {
        self.dist = (self.dist * (-scroll * 0.0015).exp()).clamp(2.0, 5000.0);
    }

    pub fn set_angles(&mut self, yaw_deg: f32, pitch_deg: f32) {
        self.yaw = yaw_deg.to_radians();
        self.pitch = pitch_deg.to_radians().clamp(-1.55, 1.55);
    }

    pub fn fit(&mut self, mn: Vec3, mx: Vec3) {
        self.target = (mn + mx) * 0.5;
        let r = ((mx - mn).length() * 0.5).max(5.0);
        self.dist = r / (FOV * 0.5).sin() * 1.1;
    }
}

#[derive(Clone, Copy)]
pub struct View {
    pub vp: Mat4,
    pub inv: Mat4,
    pub rect: Rect,
    pub eye: Vec3,
    pub right: Vec3,
    pub up: Vec3,
    pub fwd: Vec3,
}

impl View {
    pub fn project(&self, p: Vec3) -> Option<Pos2> {
        let c = self.vp * p.extend(1.0);
        if c.w <= 1e-6 {
            return None;
        }
        let n = c.truncate() / c.w;
        Some(pos2(
            self.rect.left() + (n.x * 0.5 + 0.5) * self.rect.width(),
            self.rect.top() + (0.5 - n.y * 0.5) * self.rect.height(),
        ))
    }

    /// World-space ray (origin, unit direction) through a screen point.
    pub fn ray(&self, p: Pos2) -> (Vec3, Vec3) {
        let nx = (p.x - self.rect.left()) / self.rect.width() * 2.0 - 1.0;
        let ny = 1.0 - (p.y - self.rect.top()) / self.rect.height() * 2.0;
        let a = self.inv.project_point3(Vec3::new(nx, ny, -1.0));
        let b = self.inv.project_point3(Vec3::new(nx, ny, 1.0));
        (a, (b - a).normalize())
    }
}

pub fn ray_plane(o: Vec3, d: Vec3, p0: Vec3, n: Vec3) -> Option<Vec3> {
    let denom = n.dot(d);
    if denom.abs() < 1e-6 {
        return None;
    }
    let t = n.dot(p0 - o) / denom;
    (t >= 0.0).then(|| o + d * t)
}

/// Parameter `s` along the line `p + s*u` of the point closest to the ray `o + t*d`.
pub fn closest_param(o: Vec3, d: Vec3, p: Vec3, u: Vec3) -> Option<f32> {
    let w0 = p - o;
    let a = u.dot(u);
    let b = u.dot(d);
    let c = d.dot(d);
    let dd = u.dot(w0);
    let e = d.dot(w0);
    let denom = a * c - b * b;
    if denom.abs() < 1e-8 {
        return None;
    }
    Some((b * e - c * dd) / denom)
}
