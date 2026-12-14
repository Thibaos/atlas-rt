use glam::IVec3;

use super::{
    World, floor,
    generation::GeneratedWorld,
    grid::{MICRO_CHUNK_LENGTH, chunks_across, grid_origin},
    load::progress::Progress,
    micro::{self, MICRO_CELLS, MicroChunk},
    vocabulary::Material,
};

const RADIUS: i32 = 256;

const PLATE_CLEARANCE: i32 = 1024;

const PLATE_HEIGHT: i32 = floor::HEIGHT + PLATE_CLEARANCE;

const HOLE_STRIDE: i32 = 8;

const EMIT_INTERVAL: u64 = 2;

const GRAINS_PER_TICK: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Emitter {
    pub cells: Vec<IVec3>,
    pub interval: u64,
    pub per_tick: usize,
}

pub fn build(progress: &Progress) -> (GeneratedWorld, Emitter) {
    let mut world = World::default();
    let mut holes = Vec::new();

    fill(&mut world, progress, &mut holes);

    let built = GeneratedWorld::finish(world, Vec::new(), progress);
    let emitter = Emitter {
        cells: holes,
        interval: EMIT_INTERVAL,
        per_tick: GRAINS_PER_TICK,
    };

    (built, emitter)
}

fn fill(world: &mut World, progress: &Progress, holes: &mut Vec<IVec3>) {
    let total = floor::chunks().saturating_add(plate_chunks());
    let mut filled = floor::write(world, progress, total);

    write_plate(world, progress, total, &mut filled, holes);
}

fn write_plate(
    world: &mut World,
    progress: &Progress,
    total: usize,
    filled: &mut usize,
    holes: &mut Vec<IVec3>,
) {
    let edge = MICRO_CHUNK_LENGTH.cast_signed();
    let (lower, upper) = plate_bounds();

    for z in (lower.z..upper.z).step_by(edge as usize) {
        for x in (lower.x..upper.x).step_by(edge as usize) {
            let origin = IVec3::new(x, lower.y, z);

            if write_plate_micro_chunk(world, origin, holes) {
                *filled += 1;
            }

            progress.count_generated(total, *filled);
        }
    }
}

fn write_plate_micro_chunk(world: &mut World, origin: IVec3, holes: &mut Vec<IVec3>) -> bool {
    let mut chunk = MicroChunk::empty();

    for index in 0..MICRO_CELLS {
        let position = origin + micro::cell_offset(index);

        if position.y != PLATE_HEIGHT || !in_disc(position.x, position.z) {
            continue;
        }

        if is_hole(position.x, position.z) {
            holes.push(position);

            continue;
        }

        chunk.set(index, Material::Bedrock.index());
    }

    world.write_chunk(origin, chunk)
}

fn plate_bounds() -> (IVec3, IVec3) {
    let edge = MICRO_CHUNK_LENGTH.cast_signed();
    let lower = grid_origin(
        IVec3::new(-RADIUS, PLATE_HEIGHT, -RADIUS),
        MICRO_CHUNK_LENGTH,
    );
    let upper = grid_origin(IVec3::new(RADIUS, PLATE_HEIGHT, RADIUS), MICRO_CHUNK_LENGTH)
        + IVec3::splat(edge);

    (lower, upper)
}

fn plate_chunks() -> usize {
    let (lower, upper) = plate_bounds();
    let span = upper - lower;

    chunks_across(span.x) * chunks_across(span.z)
}

const fn in_disc(x: i32, z: i32) -> bool {
    x * x + z * z <= RADIUS * RADIUS
}

const fn is_hole(x: i32, z: i32) -> bool {
    x.rem_euclid(HOLE_STRIDE) == 0 && z.rem_euclid(HOLE_STRIDE) == 0
}
