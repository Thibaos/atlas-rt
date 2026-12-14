use std::collections::HashSet;
use std::time::Instant;

use atlas_rt::sim::InputSample;
use winit::keyboard::{Key, NamedKey};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum InputKey {
    Forward,
    Backward,
    Left,
    Right,
    Up,
    Down,
    Close,
}

#[derive(Default)]
pub struct Input {
    pub down: HashSet<InputKey>,
    pub jump: bool,
    pub scroll_delta: f32,
    pub mouse_motion: (f64, f64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Axes {
    pub strafe: f32,
    pub forward: f32,
    pub up: f32,
}

impl Input {
    pub fn clear(&mut self) {
        self.jump = false;
        self.scroll_delta = 0.0;
        self.mouse_motion = (0.0, 0.0);
    }

    pub fn axes(&self) -> Axes {
        let held = |key| if self.down.contains(&key) { 1.0 } else { 0.0 };

        Axes {
            strafe: held(InputKey::Right) - held(InputKey::Left),
            forward: held(InputKey::Forward) - held(InputKey::Backward),
            up: held(InputKey::Up) - held(InputKey::Down),
        }
    }
}

pub fn sample(yaw: f32, input: &Input) -> InputSample {
    let axes = input.axes();
    let jump_edge = input.jump.then(Instant::now);

    InputSample::from_local(yaw, axes.strafe, axes.forward, jump_edge)
}

#[allow(clippy::wildcard_enum_match_arm)]
pub fn map_key(key: &Key) -> Option<InputKey> {
    match key {
        Key::Character(ch) => match ch.as_str() {
            "z" => Some(InputKey::Forward),
            "s" => Some(InputKey::Backward),
            "q" => Some(InputKey::Left),
            "d" => Some(InputKey::Right),
            _ => None,
        },
        Key::Named(NamedKey::Space) => Some(InputKey::Up),
        Key::Named(NamedKey::Control) => Some(InputKey::Down),
        Key::Named(NamedKey::Escape) => Some(InputKey::Close),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec2;
    use winit::keyboard::SmolStr;

    const EPSILON: f32 = 0.00001;

    #[test]
    fn end_frame_clears_per_frame_state() {
        let mut input = Input::default();
        input.down.insert(InputKey::Forward);
        input.jump = true;
        input.scroll_delta = 3.0;
        input.mouse_motion = (10.0, -5.0);

        input.clear();

        assert!(!input.jump);
        assert!(input.scroll_delta.abs() < EPSILON);
        assert_eq!(input.mouse_motion, (0.0, 0.0));

        assert!(input.down.contains(&InputKey::Forward));
    }

    #[test]
    fn sample_rotates_the_keys_by_yaw() {
        let mut input = Input::default();
        input.down.insert(InputKey::Right);
        input.down.insert(InputKey::Forward);

        assert_eq!(sample(0.0, &input).movement, Vec2::new(-1.0, -1.0));

        input.down.remove(&InputKey::Forward);

        let right = sample(std::f32::consts::FRAC_PI_2, &input).movement;

        assert!(
            right.x.abs() < 1.0e-6 && (right.y - 1.0).abs() < 1.0e-6,
            "strafe right turns with yaw: {right:?}"
        );
    }

    #[test]
    fn sample_sums_opposing_keys_to_zero_and_stamps_jump_once() {
        let mut input = Input::default();
        input.down.insert(InputKey::Left);
        input.down.insert(InputKey::Right);
        input.jump = true;

        let pressed = sample(0.0, &input);

        assert_eq!(pressed.movement, Vec2::ZERO);
        assert!(pressed.jump_edge.is_some());

        input.clear();

        let idle = sample(0.0, &input);

        assert_eq!(idle.movement, Vec2::ZERO);
        assert!(idle.jump_edge.is_none());
    }

    #[test]
    fn maps_winit_keys_to_actions() {
        let char_key = |s: &str| Key::Character(SmolStr::new(s));

        assert_eq!(map_key(&char_key("z")), Some(InputKey::Forward));
        assert_eq!(map_key(&char_key("s")), Some(InputKey::Backward));
        assert_eq!(map_key(&char_key("q")), Some(InputKey::Left));
        assert_eq!(map_key(&char_key("d")), Some(InputKey::Right));
        assert_eq!(map_key(&Key::Named(NamedKey::Space)), Some(InputKey::Up));
        assert_eq!(
            map_key(&Key::Named(NamedKey::Control)),
            Some(InputKey::Down)
        );
        assert_eq!(
            map_key(&Key::Named(NamedKey::Escape)),
            Some(InputKey::Close)
        );
        assert_eq!(map_key(&char_key("w")), None);
        assert_eq!(map_key(&Key::Named(NamedKey::Enter)), None);
    }
}
