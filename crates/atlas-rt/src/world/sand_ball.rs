use glam::IVec3;

use super::{
    World, floor,
    generation::GeneratedWorld,
    grid::{MICRO_CHUNK_LENGTH, chunks_across, grid_origin},
    load::progress::Progress,
    micro::{self, MICRO_CELLS, MicroChunk},
    vocabulary::Material,
};

const RADIUS: i32 = 64;

const FLOOR_CLEARANCE: i32 = 128;

const CENTRE_HEIGHT: i32 = floor::SURFACE + FLOOR_CLEARANCE + RADIUS;

pub fn build(progress: &Progress) -> GeneratedWorld {
    let mut world = World::default();
    let mut granular_cells = Vec::new();

    fill(&mut world, progress, &mut granular_cells);

    GeneratedWorld::finish(world, granular_cells, progress)
}

const fn centre() -> IVec3 {
    IVec3::new(0, CENTRE_HEIGHT, 0)
}

fn fill(world: &mut World, progress: &Progress, granular_cells: &mut Vec<IVec3>) {
    let edge = MICRO_CHUNK_LENGTH.cast_signed();
    let lower = grid_origin(centre() - IVec3::splat(RADIUS), MICRO_CHUNK_LENGTH);
    let upper =
        grid_origin(centre() + IVec3::splat(RADIUS), MICRO_CHUNK_LENGTH) + IVec3::splat(edge);
    let total = floor::chunks()
        + chunks_across(upper.x - lower.x)
            * chunks_across(upper.z - lower.z)
            * chunks_across(upper.y - lower.y);
    let mut filled = floor::write(world, progress, total);

    for z in (lower.z..upper.z).step_by(edge as usize) {
        for x in (lower.x..upper.x).step_by(edge as usize) {
            for y in (lower.y..upper.y).step_by(edge as usize) {
                if write_micro_chunk(world, IVec3::new(x, y, z), granular_cells) {
                    filled += 1;
                }
            }

            progress.count_generated(total, filled);
        }
    }
}

fn write_micro_chunk(world: &mut World, origin: IVec3, granular_cells: &mut Vec<IVec3>) -> bool {
    let mut chunk = MicroChunk::empty();

    for index in 0..MICRO_CELLS {
        let position = origin + micro::cell_offset(index);

        if !inside(position) {
            continue;
        }

        chunk.set(index, Material::Sand.index());
        granular_cells.push(position);
    }

    world.write_chunk(origin, chunk)
}

fn inside(position: IVec3) -> bool {
    (position - centre()).length_squared() <= RADIUS * RADIUS
}
