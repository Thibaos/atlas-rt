use glam::IVec3;

use super::{
    World,
    grid::{LATTICE_EXTENT, LATTICE_HALF_EXTENT, MICRO_CHUNK_LENGTH, chunks_across},
    load::progress::Progress,
    micro::{MICRO_AREA, MICRO_EDGE, MicroChunk},
    vocabulary::Material,
};

pub const HEIGHT: i32 = -LATTICE_HALF_EXTENT.cast_signed();

pub const SURFACE: i32 = HEIGHT + 1;

pub fn write(world: &mut World, progress: &Progress, total: usize) -> usize {
    let edge = MICRO_CHUNK_LENGTH.cast_signed();
    let half = LATTICE_HALF_EXTENT.cast_signed();
    let mut written = 0usize;

    for z in (-half..half).step_by(edge as usize) {
        for x in (-half..half).step_by(edge as usize) {
            write_micro_chunk(world, IVec3::new(x, HEIGHT, z));

            written += 1;
            progress.count_generated(total, written);
        }
    }

    written
}

fn write_micro_chunk(world: &mut World, origin: IVec3) {
    let mut chunk = MicroChunk::empty();

    for z in 0..MICRO_EDGE {
        for x in 0..MICRO_EDGE {
            chunk.set(x + z * MICRO_AREA, Material::Bedrock.index());
        }
    }

    world.write_chunk(origin, chunk);
}

pub fn chunks() -> usize {
    let across = chunks_across(LATTICE_EXTENT.cast_signed());

    across * across
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_floor_chunk_is_one_bedrock_layer_under_every_column() {
        assert_eq!(HEIGHT, -2048);
        assert_eq!(SURFACE, -2047);
        assert_eq!(chunks(), 512 * 512);

        for origin in [
            IVec3::new(-2048, HEIGHT, -2048),
            IVec3::new(0, HEIGHT, 0),
            IVec3::new(2040, HEIGHT, 2040),
        ] {
            let mut world = World::default();

            write_micro_chunk(&mut world, origin);

            for z in 0..MICRO_EDGE {
                for x in 0..MICRO_EDGE {
                    let floor_cell = origin + IVec3::new(x as i32, 0, z as i32);

                    assert_eq!(
                        world.get_voxel(&floor_cell),
                        Some(Material::Bedrock.index())
                    );
                    assert_eq!(world.get_voxel(&(floor_cell + IVec3::Y)), None);
                }
            }

            assert_eq!(world.voxel_count(), MICRO_AREA);
        }
    }
}
