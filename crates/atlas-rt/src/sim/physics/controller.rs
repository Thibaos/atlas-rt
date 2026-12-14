use std::time::Instant;

use glam::{IVec3, Vec2, Vec3};

use crate::sim::input::PlayerState;
use crate::sim::profile::PlayerProfile;

use super::contact::{self, Axis};
use super::field::Field;

pub(in crate::sim) struct Controller {
    velocity_y: f32,
    pending_jump: Option<Instant>,
}

impl Controller {
    pub(in crate::sim) const fn new() -> Self {
        Self {
            velocity_y: 0.0,
            pending_jump: None,
        }
    }

    pub(in crate::sim) const fn discard_jump(&mut self) {
        self.pending_jump = None;
    }

    pub(in crate::sim) fn buffer_jump(&mut self, edge: Instant) {
        self.pending_jump = Some(self.pending_jump.map_or(edge, |held| held.max(edge)));
    }

    pub(in crate::sim) fn advance(
        &mut self,
        field: &Field,
        player: &mut PlayerState,
        profile: PlayerProfile,
        movement: Vec2,
        now: Instant,
    ) {
        let dt = 1.0 / profile.tick_rate as f32;
        let fall = profile.gravity * dt;
        let mut feet = escape(field, player.feet, profile);
        let grounded = contact::grounded(field, feet, profile);
        let stale = self
            .pending_jump
            .is_some_and(|edge| now.saturating_duration_since(edge) > profile.jump_buffer);
        let launched = self.pending_jump.is_some() && !stale && grounded;

        if stale || launched {
            self.pending_jump = None;
        }

        self.velocity_y = if launched {
            profile.jump_velocity
        } else {
            self.velocity_y - fall
        };

        let movement = if movement.length_squared() > 1.0 {
            movement.normalize()
        } else {
            movement
        };
        let stride = movement * (profile.move_speed * dt);

        for (axis, delta) in [(Axis::X, stride.x), (Axis::Z, stride.y)] {
            let (swept, hit) = contact::sweep(field, feet, profile, axis, delta);

            feet = if let (Some(cell), true) = (hit, grounded) {
                step(field, feet, profile, axis, delta, cell).unwrap_or(swept)
            } else {
                swept
            };
        }

        let dy = self.velocity_y * dt;

        if dy < 0.0 && contact::grounded(field, feet, profile) {
            self.velocity_y = 0.0;
            feet.y = feet.y.round();
        } else {
            let (moved, landed) = contact::sweep(field, feet, profile, Axis::Y, dy);

            feet = moved;

            if landed.is_some() {
                self.velocity_y = 0.0;
            }
        }

        player.feet = feet;
        player.grounded = contact::grounded(field, feet, profile);
    }
}

fn step(
    field: &Field,
    feet: Vec3,
    profile: PlayerProfile,
    axis: Axis,
    delta: f32,
    cell: IVec3,
) -> Option<Vec3> {
    let rise = contact::step_rise(field, feet, profile, cell)?;
    let (min, max) = contact::bounds(feet, profile);
    let rise_min = Vec3::new(min.x, max.y, min.z);
    let rise_max = Vec3::new(max.x, max.y + rise, max.z);

    if contact::blocked(field, rise_min, rise_max) {
        return None;
    }

    let raised = Axis::Y.set(feet, feet.y + rise);
    let (dest_min, dest_max) = contact::bounds(raised, profile);
    let dest_min = axis.set(dest_min, axis.get(dest_min) + delta);
    let dest_max = axis.set(dest_max, axis.get(dest_max) + delta);

    if contact::blocked(field, dest_min, dest_max) {
        return None;
    }

    let (advanced, _) = contact::sweep(field, raised, profile, axis, delta);

    contact::grounded(field, advanced, profile).then_some(advanced)
}

fn escape(field: &Field, feet: Vec3, profile: PlayerProfile) -> Vec3 {
    let hits: Vec<IVec3> = contact::overlapping(field, feet, profile).collect();

    if hits.is_empty() {
        return feet;
    }

    let up = exit(Axis::Y, true, &hits, feet, profile);
    let mut sides = [
        (Axis::X, true),
        (Axis::X, false),
        (Axis::Z, true),
        (Axis::Z, false),
        (Axis::Y, false),
    ]
    .map(|(axis, positive)| exit(axis, positive, &hits, feet, profile));

    sides.sort_by(|a, b| a.1.abs().total_cmp(&b.1.abs()));

    std::iter::once(up)
        .chain(sides)
        .map(|(axis, offset)| axis.set(feet, axis.get(feet) + offset))
        .find(|moved| {
            contact::overlapping(field, *moved, profile)
                .next()
                .is_none()
        })
        .unwrap_or(feet)
}

fn exit(
    axis: Axis,
    positive: bool,
    hits: &[IVec3],
    feet: Vec3,
    profile: PlayerProfile,
) -> (Axis, f32) {
    let coordinates = hits.iter().map(|cell| axis.coordinate(*cell));
    let offset = if positive {
        let top = coordinates.fold(i32::MIN, i32::max);

        top.saturating_add(1) as f32 - axis.min(feet, profile)
    } else {
        let bottom = coordinates.fold(i32::MAX, i32::min);

        bottom as f32 - axis.max(feet, profile)
    };

    (axis, offset)
}
