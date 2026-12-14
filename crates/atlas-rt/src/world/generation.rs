use glam::IVec3;

use super::{
    World,
    grid::{LATTICE_EXTENT, LATTICE_HALF_EXTENT, MICRO_CHUNK_LENGTH, chunks_across},
    load::progress::Progress,
    material::{PhysicalMaterialTable, Rule},
    micro::{self, MicroChunk},
    vocabulary::Material,
};

const SURFACE_FLOOR: i32 = -32;
const SURFACE_CEILING: i32 = 32;
const GROUND_LEVEL: i32 = 0;
const BEDROCK: i32 = -64;
const SOIL_DEPTH: i32 = 4;
const OCTAVES: u32 = 4;
const BASE_SPACING: i32 = 512;
const FADE_BITS: u32 = 16;
const ONE: i64 = 1 << FADE_BITS;
const DIAGONAL: i64 = 46_341;
const HEIGHT_SCALE: i64 = 25;
const TERRAIN_TAG: u64 = 0x9E37_79B9_7F4A_7C15;
const GRADIENTS: [[i64; 2]; 8] = [
    [ONE, 0],
    [-ONE, 0],
    [0, ONE],
    [0, -ONE],
    [DIAGONAL, DIAGONAL],
    [-DIAGONAL, DIAGONAL],
    [DIAGONAL, -DIAGONAL],
    [-DIAGONAL, -DIAGONAL],
];

const GRADIENT_MASK: u64 = GRADIENTS.len() as u64 - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenerationParams {
    pub seed: u64,
    pub extent: IVec3,
}

impl GenerationParams {
    pub const fn new(seed: u64, extent: IVec3) -> Self {
        Self { seed, extent }
    }

    pub const fn full_lattice(seed: u64) -> Self {
        Self {
            seed,
            extent: IVec3::splat(LATTICE_EXTENT.cast_signed()),
        }
    }
}

pub struct GeneratedWorld {
    pub world: World,
    pub palette: [glam::Vec4; 256],
    pub materials: PhysicalMaterialTable,
    pub granular_cells: Vec<IVec3>,
}

impl GeneratedWorld {
    pub(crate) fn finish(world: World, granular_cells: Vec<IVec3>, progress: &Progress) -> Self {
        progress.end_generate();

        Self {
            world,
            palette: Material::Bedrock.palette(),
            materials: Material::Bedrock.materials(),
            granular_cells,
        }
    }
}

pub fn generate(progress: &Progress, params: GenerationParams) -> Result<GeneratedWorld, String> {
    if params.extent.cmplt(IVec3::ZERO).any() {
        return Err(format!(
            "the extent {} has a negative component",
            params.extent
        ));
    }

    let mut world = World::default();
    let mut granular_cells = Vec::new();

    fill(&mut world, progress, params, &mut granular_cells);

    Ok(GeneratedWorld::finish(world, granular_cells, progress))
}

fn fill(
    world: &mut World,
    progress: &Progress,
    params: GenerationParams,
    granular_cells: &mut Vec<IVec3>,
) {
    let half = LATTICE_HALF_EXTENT.cast_signed();
    let lower = IVec3::splat(half.saturating_neg());
    let upper = lower.saturating_add(params.extent).min(IVec3::splat(half));

    if upper.x <= lower.x || upper.z <= lower.z {
        return;
    }

    let edge = MICRO_CHUNK_LENGTH as i32;
    let total = chunks_across(upper.x - lower.x)
        .saturating_mul(chunks_across(upper.z - lower.z))
        .saturating_mul(((SURFACE_CEILING - BEDROCK) / edge + 1) as usize);
    let mut filled = 0usize;

    for z in (lower.z..upper.z).step_by(edge as usize) {
        for x in (lower.x..upper.x).step_by(edge as usize) {
            let origin = IVec3::new(x, 0, z);
            let surfaces = column_surfaces(origin, params.seed);

            for y in (BEDROCK..=SURFACE_CEILING).step_by(edge as usize) {
                if surfaces.iter().any(|surface| *surface >= y) {
                    write_micro_chunk(
                        world,
                        IVec3::new(origin.x, y, origin.z),
                        upper,
                        &surfaces,
                        granular_cells,
                    );

                    filled += 1;
                }
            }

            progress.count_generated(total, filled);
        }
    }
}

fn write_micro_chunk(
    world: &mut World,
    origin: IVec3,
    upper: IVec3,
    surfaces: &[i32; 64],
    granular_cells: &mut Vec<IVec3>,
) {
    let mut chunk = MicroChunk::empty();

    for index in 0..512usize {
        let offset = micro::cell_offset(index);
        let position = origin + offset;

        if position.x >= upper.x || position.z >= upper.z {
            continue;
        }

        let surface = surfaces[(offset.x + offset.z * MICRO_CHUNK_LENGTH as i32) as usize];

        if position.y > surface || position.y < BEDROCK {
            continue;
        }

        let material = if position.y == BEDROCK {
            Material::Bedrock
        } else {
            match surface - position.y {
                0 if position.y < GROUND_LEVEL => Material::Sand,
                0 => Material::Grass,
                1..=SOIL_DEPTH if position.y < GROUND_LEVEL - SOIL_DEPTH => Material::Stone,
                1..=SOIL_DEPTH => Material::Dirt,
                _ => Material::Stone,
            }
        };

        chunk.set(index, material.index());

        if material.physical().rule == Rule::FallingGranular {
            granular_cells.push(position);
        }
    }

    world.write_chunk(origin, chunk);
}

fn column_surfaces(origin: IVec3, seed: u64) -> [i32; 64] {
    std::array::from_fn(|slot| {
        surface_level(
            seed,
            origin.x + (slot % MICRO_CHUNK_LENGTH as usize) as i32,
            origin.z + (slot / MICRO_CHUNK_LENGTH as usize) as i32,
        )
    })
}

fn surface_level(seed: u64, x: i32, z: i32) -> i32 {
    let tag = TERRAIN_TAG;
    let mut value = 0i64;

    for octave in 0..OCTAVES {
        let spacing = BASE_SPACING >> octave;
        let offset_shift = FADE_BITS - spacing.trailing_zeros();
        let cell_x = x.div_euclid(spacing);
        let cell_z = z.div_euclid(spacing);
        let fx = i64::from(x.rem_euclid(spacing)) << offset_shift;
        let fz = i64::from(z.rem_euclid(spacing)) << offset_shift;

        let corners = [
            (cell_x, cell_z, fx, fz),
            (cell_x + 1, cell_z, fx - ONE, fz),
            (cell_x, cell_z + 1, fx, fz - ONE),
            (cell_x + 1, cell_z + 1, fx - ONE, fz - ONE),
        ];
        let [n00, n10, n01, n11] = corners.map(|(cx, cz, ox, oz)| {
            let [gx, gz] = gradient(seed, tag, octave, cx, cz);

            gx.wrapping_mul(ox).wrapping_add(gz.wrapping_mul(oz)) >> FADE_BITS
        });

        let u = fade(fx);
        let v = fade(fz);
        let octave_value = lerp(lerp(n00, n10, u), lerp(n01, n11, u), v);

        value = value.wrapping_add(octave_value >> octave);
    }

    ((value.wrapping_mul(HEIGHT_SCALE) >> FADE_BITS) as i32).clamp(SURFACE_FLOOR, SURFACE_CEILING)
}

fn gradient(seed: u64, tag: u64, octave: u32, cell_x: i32, cell_z: i32) -> [i64; 2] {
    let mut hash = seed;

    for value in [
        tag,
        u64::from(octave),
        u64::from(cell_x.cast_unsigned()),
        u64::from(cell_z.cast_unsigned()),
    ] {
        hash = splitmix64(hash ^ value.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    }

    GRADIENTS[(hash & GRADIENT_MASK) as usize]
}

const fn fade(t: i64) -> i64 {
    let t3 = t.wrapping_mul(t) >> FADE_BITS;
    let t4 = t3.wrapping_mul(t) >> FADE_BITS;
    let t5 = t4.wrapping_mul(t) >> FADE_BITS;

    (6i64.wrapping_mul(t5))
        .wrapping_sub(15i64.wrapping_mul(t4))
        .wrapping_add(10i64.wrapping_mul(t3))
}

const fn lerp(a: i64, b: i64, w: i64) -> i64 {
    a.wrapping_add(
        b.wrapping_sub(a)
            .wrapping_mul(w)
            .wrapping_add(1i64 << (FADE_BITS - 1))
            >> FADE_BITS,
    )
}

const fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::load::progress::Progress;

    const SEED: u64 = 0x5EED;

    fn generated(extent: IVec3) -> GeneratedWorld {
        generate(
            &Progress::generate_path(),
            GenerationParams::new(SEED, extent),
        )
        .unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn the_granular_cells_are_the_worlds_falling_granular_cells() {
        let generated = generated(IVec3::splat(64));

        let mut expected: Vec<IVec3> = generated
            .world
            .iter_voxels()
            .filter(|(_, voxel)| generated.materials.get(*voxel).rule == Rule::FallingGranular)
            .map(|(position, _)| position)
            .collect();

        expected.sort_unstable_by_key(|cell| cell.to_array());

        let mut actual = generated.granular_cells;
        actual.sort_unstable_by_key(|cell| cell.to_array());

        assert!(
            !expected.is_empty(),
            "the surface dips below ground level somewhere"
        );
        assert_eq!(actual, expected, "the list is exactly the granular cells");
    }

    #[test]
    fn the_same_seed_and_extent_are_deterministic() {
        let a = generated(IVec3::splat(16));
        let b = generated(IVec3::splat(16));

        assert_eq!(
            a.world.iter_voxels().collect::<Vec<_>>(),
            b.world.iter_voxels().collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_fill_is_solid_from_bedrock_to_the_surface() {
        let world = generated(IVec3::splat(8)).world;
        let column = IVec3::new(-2048, 0, -2048);
        let surface = surface_level(SEED, column.x, column.z);

        for level in BEDROCK..=surface {
            assert!(
                world
                    .get_voxel(&IVec3::new(column.x, level, column.z))
                    .is_some(),
                "level {level} is filled"
            );
        }

        assert_eq!(
            world.get_voxel(&IVec3::new(column.x, BEDROCK, column.z)),
            Some(Material::Bedrock.index()),
            "Bedrock floors the fill"
        );
        assert!(
            world
                .get_voxel(&IVec3::new(column.x, surface + 1, column.z))
                .is_none(),
            "the surface is the top of the fill"
        );
        assert!(
            world
                .get_voxel(&IVec3::new(column.x, BEDROCK - 1, column.z))
                .is_none(),
            "nothing is generated below Bedrock"
        );
    }

    #[test]
    fn the_surface_stays_within_the_range() {
        let world = generated(IVec3::splat(64)).world;
        let start = LATTICE_HALF_EXTENT.cast_signed().saturating_neg();

        for x in start..start + 64 {
            for z in start..start + 64 {
                let surface = surface_level(SEED, x, z);

                assert!(
                    (SURFACE_FLOOR..=SURFACE_CEILING).contains(&surface),
                    "the surface at ({x}, {z}) is {surface}, outside the range"
                );
                assert!(
                    world.get_voxel(&IVec3::new(x, surface, z)).is_some(),
                    "the surface is filled at ({x}, {z})"
                );
                assert!(
                    world.get_voxel(&IVec3::new(x, surface + 1, z)).is_none(),
                    "nothing is filled above the surface at ({x}, {z})"
                );
            }
        }
    }

    #[test]
    fn the_material_layers_follow_depth_below_the_surface() {
        let world = generated(IVec3::splat(64)).world;
        let start = LATTICE_HALF_EXTENT.cast_signed().saturating_neg();
        let column = IVec3::new(start, 0, start);
        let surface = surface_level(SEED, column.x, column.z);
        let surface_material = world
            .get_voxel(&IVec3::new(column.x, surface, column.z))
            .unwrap_or_else(|| panic!("the surface is filled"));

        assert_eq!(
            world.get_voxel(&IVec3::new(column.x, surface - SOIL_DEPTH - 1, column.z)),
            Some(Material::Stone.index()),
            "below the soil is stone"
        );

        for depth in 1..=SOIL_DEPTH {
            let material = world
                .get_voxel(&IVec3::new(column.x, surface - depth, column.z))
                .unwrap_or_else(|| panic!("depth {depth} is filled"));

            assert_ne!(
                material, surface_material,
                "the subsurface differs from the surface at depth {depth}"
            );
        }
    }

    #[test]
    fn nothing_is_generated_outside_the_extent() {
        let world = generated(IVec3::splat(8)).world;
        let start = LATTICE_HALF_EXTENT.cast_signed().saturating_neg();
        let surface = surface_level(SEED, start + 7, start + 7);

        assert!(world.get_voxel(&IVec3::new(start + 8, 0, start)).is_none());
        assert!(world.get_voxel(&IVec3::new(start, 0, start + 8)).is_none());
        assert!(
            world
                .get_voxel(&IVec3::new(start + 7, surface, start + 7))
                .is_some(),
            "the last in-extent column is generated"
        );
        assert!(world.voxel_count() > 0, "the in-extent columns fill");
    }

    #[test]
    fn a_negative_extent_is_refused() {
        let refused = generate(
            &Progress::generate_path(),
            GenerationParams::new(0x5EED, IVec3::new(0, -1, 0)),
        );

        assert!(refused.is_err());
    }

    #[test]
    fn progress_advances_during_the_generate_stage() {
        let progress = Progress::generate_path();
        let mut world = World::default();
        let mut granular_cells = Vec::new();

        fill(
            &mut world,
            &progress,
            GenerationParams::new(0x5EED, IVec3::splat(64)),
            &mut granular_cells,
        );

        let filled = progress.load();

        assert!(
            filled >= 0.53,
            "the fill advances through the Generate span, reaching {filled}"
        );
        assert!(world.voxel_count() > 0, "the fill wrote a World");

        progress.end_generate();

        assert!(
            (progress.load() - 0.829).abs() < 1e-6,
            "the Generate stage ends at its measured share"
        );
    }

    #[test]
    fn a_generation_reads_no_cell_budget() {
        let _budget = crate::world::budget::set_cell_budget(0);

        let generated = generated(IVec3::splat(8));

        assert!(
            generated.world.voxel_count() > 0,
            "a Generation past the cell budget still succeeds"
        );
    }

    #[test]
    #[ignore = "measure: cargo test -p atlas-rt --release --lib the_surface_distribution -- --ignored --nocapture"]
    fn the_surface_distribution_chooses_the_height_scale() {
        let edge = 512i32;
        let start = LATTICE_HALF_EXTENT.cast_signed().saturating_neg();
        let mut min = i32::MAX;
        let mut max = i32::MIN;
        let mut sum = 0i64;
        let mut squares = 0i64;
        let mut at_floor = 0usize;
        let mut at_ceiling = 0usize;
        let mut below_ground = 0usize;
        let mut steps = 0i64;
        let mut step_pairs = 0usize;
        let mut previous: Vec<i32> = Vec::new();

        for lz in 0..edge {
            let row: Vec<i32> = (0..edge)
                .map(|lx| surface_level(SEED, start.saturating_add(lx), start.saturating_add(lz)))
                .collect();

            for surface in &row {
                min = min.min(*surface);
                max = max.max(*surface);
                sum = sum.saturating_add(i64::from(*surface));
                squares =
                    squares.saturating_add(i64::from(*surface).wrapping_mul(i64::from(*surface)));
                at_floor = at_floor.saturating_add(usize::from(*surface == SURFACE_FLOOR));
                at_ceiling = at_ceiling.saturating_add(usize::from(*surface == SURFACE_CEILING));
                below_ground = below_ground.saturating_add(usize::from(*surface < GROUND_LEVEL));
            }

            for (left, right) in row.iter().zip(row.iter().skip(1)) {
                steps = steps.saturating_add(i64::from(left.abs_diff(*right)));
                step_pairs = step_pairs.saturating_add(1);
            }

            for (here, above) in row.iter().zip(previous.iter()) {
                steps = steps.saturating_add(i64::from(here.abs_diff(*above)));
                step_pairs = step_pairs.saturating_add(1);
            }

            previous = row;
        }

        let columns = f64::from(edge) * f64::from(edge);
        let mean = sum as f64 / columns;
        let deviation = mean
            .mul_add(-mean, squares as f64 / columns)
            .max(0.0)
            .sqrt();
        let share = |count: usize| 100.0 * count as f64 / columns;

        println!("height scale    {HEIGHT_SCALE}");
        println!("columns         {}", edge.saturating_mul(edge));
        println!("min             {min}");
        println!("max             {max}");
        println!("mean            {mean:.3}");
        println!("std dev         {deviation:.3}");
        println!("at floor        {at_floor} ({:.3}%)", share(at_floor));
        println!("at ceiling      {at_ceiling} ({:.3}%)", share(at_ceiling));
        println!(
            "mean step       {:.3}",
            steps as f64 / step_pairs.max(1) as f64
        );
        println!(
            "below ground    {below_ground} ({:.1}%)",
            share(below_ground)
        );
    }
}
