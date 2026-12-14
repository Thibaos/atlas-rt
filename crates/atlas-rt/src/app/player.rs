use core::f32;
use std::{
    f64::consts::{FRAC_PI_2, TAU},
    time::Duration,
};

use glam::{Mat4, Quat, Vec3, vec3};

use crate::app::input::Input;

pub struct PlayerController {
    pub speed: f32,
    pub sensitivity: f64,
    pub translation: Vec3,

    yaw: f64,
    pitch: f64,
}

impl Default for PlayerController {
    fn default() -> Self {
        let translation = Vec3::new(0.0, 300.0, 500.0);

        Self {
            speed: 64.0,
            sensitivity: 0.001,
            translation,
            yaw: 0.0,
            pitch: 0.0,
        }
    }
}

impl PlayerController {
    const MAX_PITCH: f64 = FRAC_PI_2 - 0.01;
    const MIN_PITCH: f64 = -Self::MAX_PITCH;

    pub fn view(&self) -> Mat4 {
        let rot = Quat::from_rotation_y(self.yaw as f32) * Quat::from_rotation_x(self.pitch as f32);
        let forward = rot * Vec3::NEG_Z;
        let up = rot * Vec3::Y;

        glam::camera::lh::view::look_at_mat4(self.translation, self.translation + forward, up)
    }

    pub fn fly_movement(&mut self, delta_time: Duration, input: &Input) {
        if input.scroll_delta > 0.0 {
            self.speed *= 1.5;
        } else if input.scroll_delta < 0.0 {
            self.speed /= 1.5;
        }

        let view_inverse = self.view().inverse();
        let absolute_forward = view_inverse.transform_vector3(Vec3::Z);
        let forward = vec3(absolute_forward.x, 0.0, absolute_forward.z).normalize();
        let right = view_inverse.transform_vector3(-Vec3::X);

        let axes = input.axes();
        let velocity =
            (forward * axes.forward - right * axes.strafe + Vec3::Y * axes.up).normalize_or_zero();

        self.translation += velocity * delta_time.as_secs_f32() * self.speed;
    }

    pub fn rotate(&mut self, delta: (f64, f64)) {
        self.yaw += delta.0 * self.sensitivity;
        self.pitch -= delta.1 * self.sensitivity;

        self.yaw = self.yaw.rem_euclid(TAU);

        self.pitch = self.pitch.clamp(Self::MIN_PITCH, Self::MAX_PITCH);
    }

    #[allow(clippy::cast_possible_truncation)]
    #[must_use]
    pub const fn yaw(&self) -> f32 {
        self.yaw as f32
    }

    pub fn place_eye(&mut self, feet: Vec3, eye_offset: f32) {
        self.translation = feet + Vec3::Y * eye_offset;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::input::InputKey;

    fn input_with(down: &[InputKey]) -> Input {
        let mut input = Input::default();
        for &key in down {
            input.down.insert(key);
        }
        input
    }

    #[test]
    fn forward_moves_along_look_axis() {
        let mut player = PlayerController::default();
        let base_translation = player.translation;

        let input = input_with(&[InputKey::Forward]);

        player.fly_movement(Duration::from_secs(1), &input);

        assert_eq!(
            player.translation,
            base_translation + Vec3::new(0.0, 0.0, -64.0)
        );
    }

    #[test]
    fn held_keys_drive_velocity() {
        let cases: &[(InputKey, Vec3)] = &[
            (InputKey::Forward, Vec3::new(0.0, 0.0, -1.0)),
            (InputKey::Backward, Vec3::new(0.0, 0.0, 1.0)),
            (InputKey::Left, Vec3::new(1.0, 0.0, 0.0)),
            (InputKey::Right, Vec3::new(-1.0, 0.0, 0.0)),
            (InputKey::Up, Vec3::new(0.0, 1.0, 0.0)),
            (InputKey::Down, Vec3::new(0.0, -1.0, 0.0)),
        ];

        for &(key, direction) in cases {
            let mut player = PlayerController::default();
            let start = player.translation;
            let input = input_with(&[key]);

            player.fly_movement(Duration::from_secs(1), &input);

            assert_eq!(
                player.translation - start,
                direction * player.speed,
                "holding {key:?} should move {direction:?} * speed"
            );
        }
    }

    #[test]
    fn place_eye_composes_the_view_from_feet_plus_the_offset() {
        let mut player = PlayerController::default();
        let feet = Vec3::new(4.0, 10.0, -6.0);

        player.place_eye(feet, 1.62);

        let eye = player.view().inverse().transform_point3(Vec3::ZERO);

        assert!(
            (eye - (feet + Vec3::Y * 1.62)).length() < 1.0e-6,
            "the view origin sits on feet plus the eye offset: {eye:?}"
        );
    }

    #[test]
    fn yaw_follows_the_mouse_turn() {
        let mut player = PlayerController::default();

        player.rotate((0.5, 0.0));

        assert!(
            (f64::from(player.yaw()) - 0.5 * player.sensitivity).abs() < 1.0e-9,
            "yaw reports the angle rotate stored: {}",
            player.yaw()
        );
    }

    #[test]
    fn scroll_delta_changes_speed() {
        let mut player = PlayerController::default();

        let mut up = Input::default();
        up.down.insert(InputKey::Forward);
        up.scroll_delta = 1.0;
        let start = player.translation;
        player.fly_movement(Duration::from_secs(1), &up);
        assert!(64.0f32.mul_add(-1.5, player.speed).abs() < 0.0001);
        assert_eq!(player.translation - start, Vec3::new(0.0, 0.0, -96.0));

        let mut down = Input::default();
        down.down.insert(InputKey::Forward);
        down.scroll_delta = -1.0;
        let start = player.translation;
        player.fly_movement(Duration::from_secs(1), &down);
        assert!((player.speed - 64.0).abs() < 0.0001);
        assert_eq!(player.translation - start, Vec3::new(0.0, 0.0, -64.0));
    }
}
