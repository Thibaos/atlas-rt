use glam::{IVec3, Vec3};

use crate::sim::input::PlayerState;
use crate::sim::profile::PlayerProfile;
use crate::world::{World, grid::LATTICE_HALF_EXTENT, material::PhysicalMaterialTable};

use super::contact::{footprint, grounded};
use super::field::Field;
use super::queue::UpdateQueue;

const FLOOR_FEET: Vec3 = Vec3::new(0.0, -(LATTICE_HALF_EXTENT as f32), 0.0);

pub const fn floor_pose() -> PlayerState {
    PlayerState {
        feet: FLOOR_FEET,
        grounded: true,
    }
}

pub fn pose(
    world: &World,
    profile: PlayerProfile,
    table: &PhysicalMaterialTable,
    queue: &UpdateQueue,
) -> PlayerState {
    let Some((min, max)) = world.voxel_bounds() else {
        return floor_pose();
    };

    let center = min + max + IVec3::ONE;
    let x = center.x.div_euclid(2);
    let z = center.z.div_euclid(2);
    let roofline = (min.y..=max.y)
        .rev()
        .find(|y| world.get_voxel(&IVec3::new(x, *y, z)).is_some())
        .unwrap_or(max.y)
        + 1;
    let ceiling = LATTICE_HALF_EXTENT as f32 - profile.body_height;
    let mut feet = Vec3::new(center.x as f32 * 0.5, 0.0, center.z as f32 * 0.5);

    feet.y = (roofline as f32).min(ceiling);

    let field = Field::new(world, table, queue);

    while footprint(feet, profile, 0.0, profile.body_height).any(|cell| field.blocks(cell))
        && feet.y + 1.0 <= ceiling
    {
        feet.y += 1.0;
    }

    PlayerState {
        feet,
        grounded: grounded(&field, feet, profile),
    }
}
