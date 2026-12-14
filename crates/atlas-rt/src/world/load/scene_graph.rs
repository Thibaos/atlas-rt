use std::ops::Mul;

use dot_vox::{DotVoxData, Rotation, SceneNode, Voxel};
use glam::{IVec3, UVec3};

use crate::world::grid;

pub(crate) type PlacedModel<'scene> = (IVec3, Rotation, UVec3, &'scene [Voxel]);

pub(crate) fn placements(scene: &DotVoxData) -> Vec<PlacedModel<'_>> {
    if scene.scenes.is_empty() {
        return scene
            .models
            .iter()
            .filter(|model| !model.voxels.is_empty())
            .map(|model| {
                let size = UVec3::new(model.size.x, model.size.y, model.size.z);

                (
                    IVec3::new(size.x as i32 / 2, size.y as i32 / 2 - 1, size.z as i32 / 2),
                    Rotation::IDENTITY,
                    size,
                    model.voxels.as_slice(),
                )
            })
            .collect();
    }

    let mut placed = Vec::new();

    collect(scene, 0, IVec3::ZERO, Rotation::IDENTITY, &mut placed);

    placed
}

fn collect<'scene>(
    scene: &'scene DotVoxData,
    node: u32,
    translation: IVec3,
    rotation: Rotation,
    placed: &mut Vec<PlacedModel<'scene>>,
) {
    let Some(node) = scene.scenes.get(node as usize) else {
        panic!("scene node {node} out of range");
    };

    match node {
        SceneNode::Transform { frames, child, .. } => {
            let [frame] = &frames[..] else {
                panic!(
                    "transform node must have exactly one frame, got {}",
                    frames.len()
                );
            };

            let translation =
                translation.saturating_add(frame.position().map_or(IVec3::ZERO, |position| {
                    IVec3::new(position.x, position.y, position.z)
                }));
            let rotation = rotation.mul(frame.orientation().unwrap_or(Rotation::IDENTITY));

            collect(scene, *child, translation, rotation, placed);
        }
        SceneNode::Group { children, .. } => {
            for child in children {
                collect(scene, *child, translation, rotation, placed);
            }
        }
        SceneNode::Shape { models, .. } => {
            let [shape_model] = models.as_slice() else {
                panic!(
                    "shape node must have exactly one model, got {}",
                    models.len()
                );
            };

            let model = scene
                .models
                .get(shape_model.model_id as usize)
                .unwrap_or_else(|| panic!("shape model {} out of range", shape_model.model_id));

            if model.voxels.is_empty() {
                return;
            }

            let size = model.size;

            placed.push((
                translation,
                rotation,
                UVec3::new(size.x, size.y, size.z),
                model.voxels.as_slice(),
            ));
        }
    }
}

pub struct VoxelPlacement {
    rows: [IVec3; 3],
    translation: IVec3,
    center: IVec3,
    size: UVec3,
}

impl VoxelPlacement {
    pub fn new(translation: IVec3, rotation: Rotation, size: UVec3) -> Self {
        let columns = rotation.to_cols_array_2d();
        let mut model_rows = [IVec3::ZERO; 3];

        for (column, values) in columns.iter().enumerate() {
            for (row, value) in values.iter().enumerate() {
                if *value == 0.0 {
                    continue;
                }

                assert!(
                    model_rows[row] == IVec3::ZERO && value.abs() == 1.0,
                    "rotation is not a signed permutation"
                );

                let mut unit = [0; 3];
                unit[column] = if *value > 0.0 { 1 } else { -1 };
                model_rows[row] = IVec3::from_array(unit);
            }
        }

        assert!(
            model_rows.iter().all(|row| *row != IVec3::ZERO),
            "rotation is not a signed permutation"
        );

        let determinant = model_rows[0].dot(model_rows[1].cross(model_rows[2]));

        Self {
            rows: [model_rows[0], model_rows[2], model_rows[1]],
            translation: IVec3::new(translation.x, translation.z, translation.y),
            center: IVec3::new(
                half_center(size.x, determinant),
                half_center(size.y, determinant),
                half_center(size.z, determinant),
            ),
            size,
        }
    }

    pub fn misses_lattice(&self) -> bool {
        let (min, max) = self.projected_bounds();
        let half = grid::LATTICE_HALF_EXTENT.cast_signed();

        min.cmpge(IVec3::splat(half)).any() || max.cmplt(IVec3::splat(-half)).any()
    }

    pub fn in_lattice_capacity(&self, voxels: u64) -> u64 {
        let (min, max) = self.projected_bounds();
        let half = grid::LATTICE_HALF_EXTENT.cast_signed();

        let span = |lo: i32, hi: i32| -> u64 {
            let lo = lo.max(-half);
            let hi = hi.min(half - 1);

            if hi < lo {
                return 0;
            }

            (hi - lo + 1) as u64
        };

        span(min.x, max.x)
            .saturating_mul(span(min.y, max.y))
            .saturating_mul(span(min.z, max.z))
            .min(voxels)
    }

    fn projected_bounds(&self) -> (IVec3, IVec3) {
        let corner = |extent: u32| extent.min(256).saturating_sub(1) as i32;
        let low = self.project(0, 0, 0);
        let high = self.project(
            corner(self.size.x),
            corner(self.size.y),
            corner(self.size.z),
        );

        (low.min(high), low.max(high))
    }

    pub fn place(&self, voxel: Voxel) -> IVec3 {
        self.project(i32::from(voxel.x), i32::from(voxel.y), i32::from(voxel.z))
    }

    fn project(&self, x: i32, y: i32, z: i32) -> IVec3 {
        let shifted = IVec3::new(
            x.wrapping_sub(self.center.x),
            y.wrapping_add(1).wrapping_sub(self.center.y),
            z.wrapping_sub(self.center.z),
        );

        IVec3::new(
            self.translation.x.saturating_add(self.rows[0].dot(shifted)),
            self.translation.y.saturating_add(self.rows[1].dot(shifted)),
            self.translation.z.saturating_add(self.rows[2].dot(shifted)),
        )
    }
}

fn half_center(size: u32, determinant: i32) -> i32 {
    let half = size / 2 + if determinant < 0 { size & 1 } else { 0 };

    i32::try_from(half)
        .unwrap_or_else(|_| panic!("model size {size} too large for integer placement"))
}

#[cfg(test)]
mod tests {
    use dot_vox::{Rotation, Voxel};
    use glam::{IVec3, UVec3};

    use super::VoxelPlacement;
    use crate::world::{
        grid,
        test_support::{Rng, rotation_bytes},
    };

    fn placement(translation: [i32; 3], rotation: u8, size: (u32, u32, u32)) -> VoxelPlacement {
        VoxelPlacement::new(
            IVec3::new(translation[0], translation[1], translation[2]),
            Rotation::from_byte(rotation),
            UVec3::new(size.0, size.1, size.2),
        )
    }

    fn corner_aabb(placement: &VoxelPlacement) -> (IVec3, IVec3) {
        let corner = |extent: u32| i32::try_from(extent - 1).unwrap_or(i32::MAX);
        let low = placement.project(0, 0, 0);
        let high = placement.project(
            corner(placement.size.x),
            corner(placement.size.y),
            corner(placement.size.z),
        );

        (low.min(high), low.max(high))
    }

    fn brute_force_capacity(placement: &VoxelPlacement) -> u64 {
        let (min, max) = corner_aabb(placement);
        let half = grid::LATTICE_HALF_EXTENT.cast_signed();
        let neg_half = half.wrapping_neg();

        let span = |lo: i32, hi: i32| -> u64 {
            let lo = lo.max(neg_half);
            let hi = hi.min(half - 1);

            if hi < lo {
                return 0;
            }

            (hi - lo + 1) as u64
        };

        span(min.x, max.x) * span(min.y, max.y) * span(min.z, max.z)
    }

    fn dense_in_lattice(translation: [i32; 3], rotation: u8, size: (u32, u32, u32)) -> u64 {
        let placement = placement(translation, rotation, size);
        let mut count = 0u64;

        for x in 0..size.0 {
            for y in 0..size.1 {
                for z in 0..size.2 {
                    let voxel = Voxel {
                        x: x as u8,
                        y: y as u8,
                        z: z as u8,
                        i: 0,
                    };

                    if grid::in_lattice(placement.place(voxel)) {
                        count += 1;
                    }
                }
            }
        }

        count
    }

    fn sample_distinct_voxels(rng: &mut Rng, size: (u32, u32, u32), count: u64) -> Vec<Voxel> {
        let volume = u64::from(size.0) * u64::from(size.1) * u64::from(size.2);
        let mut cells: Vec<u32> = (0..volume as u32).collect();

        for index in 0..count as usize {
            let swap = index + rng.below(volume - index as u64) as usize;
            cells.swap(index, swap);
        }

        cells[..count as usize]
            .iter()
            .map(|&cell| {
                let x = cell % size.0;
                let y = (cell / size.0) % size.1;
                let z = cell / (size.0 * size.1);
                Voxel {
                    x: x as u8,
                    y: y as u8,
                    z: z as u8,
                    i: 0,
                }
            })
            .collect()
    }

    #[test]
    fn known_legacy_example_reserves_one_slot() {
        let placement = placement([5, 7, 9], 0b0001, (1, 1, 1));

        assert_eq!(
            placement.place(Voxel {
                x: 0,
                y: 0,
                z: 0,
                i: 0
            }),
            IVec3::new(5, 8, 6)
        );
        assert_eq!(placement.in_lattice_capacity(1), 1);
    }

    #[test]
    fn capacity_matches_dense_ground_truth_for_all_rotations() {
        let size = (3u32, 2u32, 4u32);
        let attempts = 24u64;
        let translations = [
            [0, 0, 0],
            [10, -10, 7],
            [2044, -2044, 0],
            [2047, -2048, 1],
            [-3000, 3000, 5],
            [100_000, -100_000, 0],
        ];

        for rotation in rotation_bytes() {
            for translation in translations {
                let placement = placement(translation, rotation, size);
                let expected = dense_in_lattice(translation, rotation, size);

                assert_eq!(
                    placement.in_lattice_capacity(attempts),
                    expected,
                    "rotation {rotation:#010b} at {translation:?}"
                );
                assert_eq!(
                    placement.in_lattice_capacity(u64::MAX),
                    brute_force_capacity(&placement),
                    "rotation {rotation:#010b} at {translation:?}"
                );
            }
        }
    }

    #[test]
    fn fully_inside_models_reserve_the_full_attempt_count() {
        for size in [
            (1u32, 1u32, 1u32),
            (2, 2, 2),
            (3, 5, 7),
            (8, 8, 8),
            (255, 1, 2),
        ] {
            let volume = u64::from(size.0) * u64::from(size.1) * u64::from(size.2);

            for rotation in [0b000_0100u8, 0b0001] {
                for translation in [[0, 0, 0], [10, -20, 30], [1500, -1500, 1500]] {
                    let placement = placement(translation, rotation, size);

                    assert_eq!(
                        placement.in_lattice_capacity(volume),
                        volume,
                        "size {size:?}, rotation {rotation:#010b}, at {translation:?}"
                    );
                    assert_eq!(
                        placement.in_lattice_capacity(volume + 7),
                        volume,
                        "the box never exceeds its own volume"
                    );
                }
            }
        }
    }

    #[test]
    fn straddling_translations_clip_per_axis() {
        for (translation, expected) in [
            ([2046, 0, 0], 64u64),
            ([2047, 0, 0], 48),
            ([2048, 0, 0], 32),
            ([2049, 0, 0], 16),
            ([2050, 0, 0], 0),
            ([-2046, 0, 0], 64),
            ([-2047, 0, 0], 48),
            ([-2048, 0, 0], 32),
            ([-2049, 0, 0], 16),
            ([-2050, 0, 0], 0),
        ] {
            let placement = placement(translation, 0b000_0100, (4, 4, 4));

            assert_eq!(
                placement.in_lattice_capacity(64),
                expected,
                "{translation:?}"
            );

            assert_eq!(placement.misses_lattice(), expected == 0, "{translation:?}");
        }
    }

    #[test]
    fn the_y_plus_one_shift_is_respected_on_straddle() {
        let high = placement([0, 2047, 0], 0b000_0100, (2, 4, 4));

        assert_eq!(high.in_lattice_capacity(32), 16);

        let low = placement([0, -2047, 0], 0b000_0100, (2, 4, 4));

        assert_eq!(low.in_lattice_capacity(32), 32);
    }

    #[test]
    fn sparse_models_cap_the_capacity_at_the_attempt_count() {
        let placement = placement([0, 0, 0], 0b000_0100, (5, 5, 5));

        assert_eq!(placement.in_lattice_capacity(10), 10);
        assert_eq!(placement.in_lattice_capacity(124), 124);
        assert_eq!(placement.in_lattice_capacity(125), 125);
        assert_eq!(placement.in_lattice_capacity(126), 125);
        assert_eq!(placement.in_lattice_capacity(u64::MAX), 125);
    }

    #[test]
    fn random_placements_bound_the_landed_attempts() {
        let mut rng = Rng::new(0x5EED_0707);
        let rotations = rotation_bytes();

        for _ in 0..128 {
            let size = (
                1 + rng.below(32) as u32,
                1 + rng.below(32) as u32,
                1 + rng.below(32) as u32,
            );
            let volume = u64::from(size.0) * u64::from(size.1) * u64::from(size.2);
            let attempts = 1 + rng.below(volume);
            let rotation = rotations[rng.below(rotations.len() as u64) as usize];
            let translation = [
                (rng.below(8_000) as i64 - 4_000) as i32,
                (rng.below(8_000) as i64 - 4_000) as i32,
                (rng.below(8_000) as i64 - 4_000) as i32,
            ];
            let placement = placement(translation, rotation, size);
            let voxels = sample_distinct_voxels(&mut rng, size, attempts);
            let landed = voxels
                .iter()
                .filter(|voxel| grid::in_lattice(placement.place(**voxel)))
                .count() as u64;

            let capacity = placement.in_lattice_capacity(attempts);

            assert!(
                capacity <= attempts,
                "rotation {rotation:#010b}, {translation:?}"
            );
            assert!(
                landed <= capacity,
                "the reserve must cover every landed attempt: {landed} > {capacity}"
            );
            assert_eq!(
                capacity,
                brute_force_capacity(&placement).min(attempts),
                "rotation {rotation:#010b}, {translation:?}"
            );
            assert_eq!(
                placement.in_lattice_capacity(volume),
                dense_in_lattice(translation, rotation, size),
                "the dense box count must match the cell-by-cell ground truth"
            );

            let (min, max) = corner_aabb(&placement);
            let half = grid::LATTICE_HALF_EXTENT.cast_signed();
            let inside = |lo: i32, hi: i32| lo >= -half && hi < half;

            if inside(min.x, max.x) && inside(min.y, max.y) && inside(min.z, max.z) {
                assert_eq!(capacity, attempts, "fully inside: {translation:?}");
            }
        }
    }
}
