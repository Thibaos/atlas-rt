use std::time::Instant;

use glam::{Quat, Vec2, Vec3};

#[derive(Clone, Copy, Debug, Default)]
pub struct InputSample {
    pub movement: Vec2,
    pub jump_edge: Option<Instant>,
}

impl InputSample {
    #[must_use]
    pub fn from_local(yaw: f32, strafe: f32, forward: f32, jump_edge: Option<Instant>) -> Self {
        let rotated = Quat::from_rotation_y(yaw).mul_vec3(Vec3::new(-strafe, 0.0, -forward));

        Self {
            movement: Vec2::new(rotated.x, rotated.z),
            jump_edge,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerState {
    pub feet: Vec3,
    pub grounded: bool,
}
