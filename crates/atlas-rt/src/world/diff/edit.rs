use std::{error::Error, fmt, fmt::Display};

use glam::IVec3;
use rustc_hash::FxHashMap;

use crate::world::{
    World,
    budget::cell_budget,
    diff::{
        batch::{Batch, TrackedCoords, plan_edit},
        snapshot::MicroChunkSnapshot,
    },
    grid::{MICRO_CHUNK_LENGTH, grid_origin, in_lattice},
    micro::{self, MICRO_BYTES, MICRO_CELLS, MicroChunk},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoxelChange {
    Set(u8),
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoxelEdit {
    pub position: IVec3,
    pub change: VoxelChange,
}

impl VoxelEdit {
    pub fn disagrees_with(&self, world: &World) -> bool {
        if !in_lattice(self.position) {
            return true;
        }

        let held = world.get_voxel(&self.position);

        match self.change {
            VoxelChange::Set(material) => held != Some(material),
            VoxelChange::Clear => held.is_some(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicroChunkEdit {
    pub origin: IVec3,
    pub chunk: MicroChunk,
}

impl MicroChunkEdit {
    pub fn diff(&self, world: &World) -> Result<Vec<VoxelEdit>, EditError> {
        let chunk = &self.chunk;

        if !in_lattice(self.origin) {
            return Err(EditError::rejected(self.origin, EditReason::OutsideLattice));
        }

        if grid_origin(self.origin, MICRO_CHUNK_LENGTH) != self.origin {
            return Err(EditError::rejected(self.origin, EditReason::NotChunkOrigin));
        }

        let mut edits = Vec::new();
        let mut next_material = 0usize;

        for index in 0..MICRO_CELLS {
            let occupied = micro::occupied_cell(chunk.mask(), index);

            let incoming = occupied.then(|| {
                let material = chunk.materials()[next_material];
                next_material += 1;
                material
            });

            let position = self.origin + micro::cell_offset(index);
            let current = world.get_voxel(&position);

            match (incoming, current) {
                (Some(material), Some(existing)) if material == existing => {}
                (Some(material), _) => edits.push(VoxelEdit {
                    position,
                    change: VoxelChange::Set(material),
                }),
                (None, Some(_)) => edits.push(VoxelEdit {
                    position,
                    change: VoxelChange::Clear,
                }),
                (None, None) => {}
            }
        }

        Ok(edits)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditReason {
    OutsideLattice,
    NotChunkOrigin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    Rejected { position: IVec3, reason: EditReason },
    OverBudget { count: usize, limit: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditError(Refusal);

impl EditError {
    const fn rejected(position: IVec3, reason: EditReason) -> Self {
        Self(Refusal::Rejected { position, reason })
    }

    const fn over_budget(count: usize, limit: usize) -> Self {
        Self(Refusal::OverBudget { count, limit })
    }
}

impl Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Refusal::Rejected { position, reason } => match reason {
                EditReason::OutsideLattice => write!(f, "voxel {position} is outside the lattice"),
                EditReason::NotChunkOrigin => {
                    write!(f, "voxel {position} is not a Micro-chunk origin")
                }
            },
            Refusal::OverBudget { count, limit } => write!(
                f,
                "the batch would leave {count} cells, above the cell budget of {limit}"
            ),
        }
    }
}

impl Error for EditError {}

pub fn edit_world(
    world: &mut World,
    edits: &[VoxelEdit],
    tracked: &TrackedCoords,
) -> Result<Batch, EditError> {
    if let Some(edit) = edits.iter().find(|edit| !in_lattice(edit.position)) {
        return Err(EditError::rejected(
            edit.position,
            EditReason::OutsideLattice,
        ));
    }

    let limit = cell_budget();

    if limit != usize::MAX {
        let projected = projected_count(world, edits);

        if projected > limit {
            return Err(EditError::over_budget(projected, limit));
        }
    }

    for edit in edits {
        match edit.change {
            VoxelChange::Set(material) => world.set_voxel(edit.position, material),
            VoxelChange::Clear => world.clear_voxel(edit.position),
        }
    }

    let mut touched: Vec<IVec3> = Vec::with_capacity(edits.len());

    for edit in edits {
        let origin = grid_origin(edit.position, MICRO_CHUNK_LENGTH);

        if !touched.contains(&origin) {
            touched.push(origin);
        }
    }

    let snapshots: Vec<MicroChunkSnapshot> = touched
        .into_iter()
        .map(|origin| {
            world.chunk_entry(origin).map_or_else(
                || MicroChunkSnapshot::cleared(origin),
                |chunk| MicroChunkSnapshot {
                    global_coords: origin,
                    chunk: chunk.clone(),
                },
            )
        })
        .collect();

    Ok(plan_edit(snapshots, tracked))
}

pub(crate) fn projected_count(world: &World, edits: &[VoxelEdit]) -> usize {
    let mut projected = world.voxel_count();
    let mut masks: FxHashMap<IVec3, [u8; MICRO_BYTES]> = FxHashMap::default();

    for edit in edits {
        let origin = grid_origin(edit.position, MICRO_CHUNK_LENGTH);
        let cell = micro::mask_index(edit.position - origin);
        let mask = masks.entry(origin).or_insert_with(|| {
            world
                .chunk_entry(origin)
                .map_or([0; MICRO_BYTES], |chunk| *chunk.mask())
        });

        micro::set_cell(mask, cell, matches!(edit.change, VoxelChange::Set(_)));
    }

    for (origin, mask) in &masks {
        let before = world
            .chunk_entry(*origin)
            .map_or(0, |chunk| chunk.materials().len());

        projected = projected - before + micro::occupied_count(mask);
    }

    projected
}

#[cfg(test)]
mod tests {
    use glam::{IVec3, UVec3};

    use crate::world::{
        World,
        budget::set_cell_budget,
        diff::{
            batch::TrackedCoords,
            snapshot::{MicroChunkSnapshot, emit_snapshots, tests::random_world},
        },
        grid::{MICRO_CHUNK_LENGTH, grid_origin},
        micro::{self, MICRO_AREA, MICRO_EDGE, MicroChunk},
        test_support::{Rng, u8_below},
    };

    use super::{
        EditError, MICRO_BYTES, MICRO_CELLS, MicroChunkEdit, VoxelChange, VoxelEdit, edit_world,
        projected_count,
    };

    const CHUNK: i32 = MICRO_CHUNK_LENGTH as i32;

    fn set(x: i32, y: i32, z: i32, material: u8) -> VoxelEdit {
        edit(x, y, z, VoxelChange::Set(material))
    }

    fn clear(x: i32, y: i32, z: i32) -> VoxelEdit {
        edit(x, y, z, VoxelChange::Clear)
    }

    fn edit(x: i32, y: i32, z: i32, change: VoxelChange) -> VoxelEdit {
        VoxelEdit {
            position: IVec3::new(x, y, z),
            change,
        }
    }

    fn cell(origin: IVec3, material: u8) -> MicroChunkSnapshot {
        let mut mask = [0u8; MICRO_BYTES];
        mask[0] = 1;

        MicroChunkSnapshot {
            global_coords: origin,
            chunk: MicroChunk::new(mask, vec![material]).expect("one material, one cell"),
        }
    }

    fn assert_self_consistent(world: &World, snapshot: &MicroChunkSnapshot) {
        let mut mask = [0u8; MICRO_BYTES];
        let mut materials = Vec::new();

        for index in 0..MICRO_CELLS {
            let local = UVec3::new(
                u32::try_from(index % MICRO_EDGE).unwrap_or(0),
                u32::try_from((index / MICRO_EDGE) % MICRO_EDGE).unwrap_or(0),
                u32::try_from(index / MICRO_AREA).unwrap_or(0),
            )
            .as_ivec3();

            let Some(material) = world.get_voxel(&snapshot.global_coords.saturating_add(local))
            else {
                continue;
            };

            if let Some(bits) = mask.get_mut(index / MICRO_EDGE) {
                *bits |= 1u8 << (index % MICRO_EDGE);
            }

            materials.push(material);
        }

        let rebuilt = MicroChunkSnapshot {
            global_coords: snapshot.global_coords,
            chunk: MicroChunk::new(mask, materials).expect("the world's walk agrees with itself"),
        };

        assert_eq!(
            snapshot, &rebuilt,
            "chunk {} does not describe the world's content",
            snapshot.global_coords
        );
    }

    fn compiled_against_emitted(
        world: &World,
        batch: &super::Batch,
        origin: IVec3,
    ) -> Option<(Option<MicroChunkSnapshot>, Option<MicroChunkSnapshot>)> {
        let compiled = batch
            .snapshots
            .iter()
            .find(|snapshot| snapshot.global_coords == origin)
            .cloned();

        let emitted = emit_snapshots(world)
            .ok()?
            .into_iter()
            .find(|snapshot| snapshot.global_coords == origin);

        Some((compiled, emitted))
    }

    fn matches_emit(compiled: &MicroChunkSnapshot, emitted: Option<&MicroChunkSnapshot>) -> bool {
        match emitted {
            Some(emitted) => compiled == emitted,
            None => compiled.occupied_count() == 0,
        }
    }

    fn assert_snapshot_matches(
        compiled: &MicroChunkSnapshot,
        emitted: Option<&MicroChunkSnapshot>,
        context: &str,
    ) {
        assert!(
            matches_emit(compiled, emitted),
            "{context}: chunk {} does not match the emitter's snapshot",
            compiled.global_coords
        );
    }

    fn assert_matches_emit(world: &World, batch: &super::Batch, context: &str) {
        let oracle = emit_snapshots(world).unwrap_or_else(|error| {
            panic!("{context}: the world did not emit: {error}");
        });

        for snapshot in &batch.snapshots {
            let emitted = oracle
                .iter()
                .find(|expected| expected.global_coords == snapshot.global_coords);

            assert_snapshot_matches(snapshot, emitted, context);
        }
    }

    #[test]
    fn a_set_creates_the_chunk_it_lands_in() {
        let mut world = World::default();
        let batch = edit_world(&mut world, &[set(0, 0, 0, 5)], &TrackedCoords::default()).unwrap();

        assert_eq!(batch.snapshots, vec![cell(IVec3::ZERO, 5)]);
        assert_eq!(
            batch.tracked,
            [IVec3::ZERO].into_iter().collect(),
            "the created chunk is tracked"
        );
    }

    #[test]
    fn clearing_the_last_voxel_of_a_chunk_emits_a_cleared_snapshot() {
        let mut world = World::default();
        let origin = IVec3::ZERO;
        let tracked: TrackedCoords = [origin].into_iter().collect();

        let batch = edit_world(&mut world, &[set(1, 2, 3, 7)], &tracked).unwrap();

        assert!(batch.tracked.contains(&origin));

        let batch = edit_world(&mut world, &[clear(1, 2, 3)], &batch.tracked).unwrap();

        assert_eq!(batch.snapshots, vec![MicroChunkSnapshot::cleared(origin)]);
        assert!(batch.tracked.is_empty(), "the emptied chunk is dropped");
        assert_eq!(world.voxel_count(), 0);
    }

    #[test]
    fn a_clear_of_a_position_the_world_never_held_clears_the_chunk() {
        let mut world = World::default();
        let batch = edit_world(&mut world, &[clear(0, 0, 0)], &TrackedCoords::default()).unwrap();

        assert_eq!(
            batch.snapshots,
            vec![MicroChunkSnapshot::cleared(IVec3::ZERO)],
            "the renderer drops a stale chunk on the empty snapshot"
        );
        assert!(batch.tracked.is_empty());
    }

    #[test]
    fn the_last_write_of_a_position_wins_in_input_order() {
        let origin = IVec3::new(24, -16, 8);
        let mut world = World::default();

        let batch =
            edit_world(&mut world, &[set(24, -16, 8, 9)], &TrackedCoords::default()).unwrap();

        assert_eq!(batch.snapshots, vec![cell(origin, 9)]);
        assert_eq!(batch.tracked, [origin].into_iter().collect());

        let batch = edit_world(
            &mut world,
            &[set(24, -16, 8, 9), clear(24, -16, 8)],
            &batch.tracked,
        )
        .unwrap();

        assert_eq!(
            batch.snapshots,
            vec![MicroChunkSnapshot::cleared(origin)],
            "set then clear leaves the chunk empty"
        );
        assert_eq!(world.voxel_count(), 0, "set then clear leaves it clear");

        let batch = edit_world(
            &mut world,
            &[clear(24, -16, 8), set(24, -16, 8, 3)],
            &batch.tracked,
        )
        .unwrap();

        assert_eq!(batch.snapshots, vec![cell(origin, 3)]);
        assert_eq!(batch.tracked, [origin].into_iter().collect());
        assert_eq!(world.get_voxel(&origin), Some(3));
    }

    #[test]
    fn an_out_of_lattice_edit_rejects_the_whole_batch() {
        let mut world = World::default();
        world.set_voxel(IVec3::ZERO, 4);

        let tracked: TrackedCoords = [IVec3::ZERO].into_iter().collect();
        let before = emit_snapshots(&world).unwrap();

        let error: EditError =
            edit_world(&mut world, &[set(1, 0, 0, 8), set(2048, 0, 0, 8)], &tracked).unwrap_err();

        assert_eq!(
            error.to_string(),
            "voxel [2048, 0, 0] is outside the lattice",
            "the error names the offending position"
        );
        assert_eq!(world.voxel_count(), 1, "nothing was mutated");
        assert!(world.get_voxel(&IVec3::new(1, 0, 0)).is_none());
        assert_eq!(emit_snapshots(&world).unwrap(), before);
    }

    #[test]
    fn a_batch_past_the_budget_is_refused_whole() {
        let mut world = World::default();
        world.set_voxel(IVec3::ZERO, 4);

        let tracked: TrackedCoords = [IVec3::ZERO].into_iter().collect();
        let before = emit_snapshots(&world).unwrap();
        let _budget = set_cell_budget(1);

        let error = edit_world(&mut world, &[set(1, 0, 0, 8)], &tracked).unwrap_err();

        assert_eq!(
            error,
            EditError::over_budget(2, 1),
            "the failure names the projected count and the limit"
        );
        assert!(
            error.to_string().contains("2 cells"),
            "the message names the refused count"
        );
        assert_eq!(world.voxel_count(), 1, "the world was not mutated");
        assert!(world.get_voxel(&IVec3::new(1, 0, 0)).is_none());
        assert_eq!(
            emit_snapshots(&world).unwrap(),
            before,
            "the emission is unchanged"
        );

        assert_eq!(tracked, [IVec3::ZERO].into_iter().collect());
    }

    #[test]
    fn a_batch_at_the_budget_applies() {
        let mut world = World::default();
        world.set_voxel(IVec3::ZERO, 4);

        let _budget = set_cell_budget(2);

        let batch = edit_world(&mut world, &[set(1, 0, 0, 8)], &TrackedCoords::default()).unwrap();

        assert_eq!(world.voxel_count(), 2, "the batch lands at the limit");
        assert_eq!(world.get_voxel(&IVec3::new(1, 0, 0)), Some(8));
        assert_eq!(batch.tracked, [IVec3::ZERO].into_iter().collect());
    }

    #[test]
    fn a_batch_that_stays_within_the_budget_by_clearing_applies() {
        let mut world = World::default();
        world.set_voxel(IVec3::ZERO, 4);

        let _budget = set_cell_budget(1);

        let batch = edit_world(
            &mut world,
            &[set(1, 0, 0, 5), clear(0, 0, 0)],
            &TrackedCoords::default(),
        )
        .unwrap();

        assert_eq!(world.voxel_count(), 1, "the clear offsets the set");
        assert_eq!(world.get_voxel(&IVec3::new(1, 0, 0)), Some(5));
        assert!(world.get_voxel(&IVec3::ZERO).is_none());
        assert_eq!(batch.tracked, [IVec3::ZERO].into_iter().collect());
    }

    #[test]
    fn overwrites_and_repeated_positions_project_the_net_count() {
        let mut world = World::default();
        world.set_voxel(IVec3::ZERO, 4);

        let _budget = set_cell_budget(1);

        let batch = edit_world(
            &mut world,
            &[set(0, 0, 0, 9), set(2, 0, 0, 3), clear(2, 0, 0)],
            &TrackedCoords::default(),
        )
        .unwrap();

        assert_eq!(world.voxel_count(), 1);
        assert_eq!(
            world.get_voxel(&IVec3::ZERO),
            Some(9),
            "the overwrite landed"
        );
        assert!(world.get_voxel(&IVec3::new(2, 0, 0)).is_none());
        assert_eq!(batch.tracked, [IVec3::ZERO].into_iter().collect());
    }

    #[test]
    fn materials_come_out_in_ascending_cell_index() {
        let mut world = World::default();

        let batch = edit_world(
            &mut world,
            &[
                set(0, 0, 1, 3),
                set(0, 1, 0, 4),
                set(0, 0, 0, 1),
                set(7, 0, 0, 2),
            ],
            &TrackedCoords::default(),
        )
        .unwrap();

        assert_eq!(batch.snapshots.len(), 1);

        let Some(snapshot) = batch.snapshots.first() else {
            panic!("the batch must carry the touched chunk");
        };

        assert_eq!(
            snapshot.chunk.materials(),
            vec![1, 2, 4, 3],
            "the materials at cell indices 0, 7, 8 and 64, in that order"
        );
        assert_eq!(snapshot.occupied_count(), 4);
        assert_eq!(
            snapshot.chunk.mask().first().copied(),
            Some(0b1000_0001),
            "cells 0 and 7 land in the first mask byte"
        );
        assert_eq!(
            snapshot.chunk.mask().get(8).copied(),
            Some(1),
            "cell 64 lands in the ninth mask byte"
        );
    }

    #[test]
    fn a_batch_touching_many_chunks_pushes_one_snapshot_each() {
        let mut world = World::default();

        let batch = edit_world(
            &mut world,
            &[set(0, 0, 0, 1), set(8, 0, 0, 2), clear(16, 0, 0)],
            &TrackedCoords::default(),
        )
        .unwrap();

        assert_eq!(
            batch.snapshots.len(),
            3,
            "one snapshot per touched chunk, deduplicated"
        );
        assert_eq!(
            batch
                .snapshots
                .iter()
                .map(|snapshot| snapshot.global_coords)
                .collect::<Vec<_>>(),
            vec![
                IVec3::new(0, 0, 0),
                IVec3::new(8, 0, 0),
                IVec3::new(16, 0, 0),
            ],
            "first-touch order, which is the order the caller submits"
        );
        assert_eq!(batch.tracked.len(), 2, "the cleared chunk is not tracked");
    }

    fn random_edits(rng: &mut Rng, chunks: &[IVec3]) -> Vec<VoxelEdit> {
        let count = rng.below(12).saturating_add(1);

        (0..count)
            .map(|_| {
                let origin = chunks[rng.below(chunks.len() as u64) as usize];
                let local = UVec3::new(
                    u32::try_from(rng.below(8)).unwrap_or(0),
                    u32::try_from(rng.below(8)).unwrap_or(0),
                    u32::try_from(rng.below(8)).unwrap_or(0),
                )
                .as_ivec3();

                let change = if rng.below(4) == 0 {
                    VoxelChange::Clear
                } else {
                    VoxelChange::Set(u8_below(rng, 256))
                };

                VoxelEdit {
                    position: origin + local,
                    change,
                }
            })
            .collect()
    }

    fn chunk_origins(rng: &mut Rng, world: &World) -> Vec<IVec3> {
        let mut chunks: Vec<IVec3> = world
            .iter_voxels()
            .map(|(position, _)| grid_origin(position, MICRO_CHUNK_LENGTH))
            .collect();
        chunks.sort_unstable_by_key(IVec3::to_array);
        chunks.dedup();

        while chunks.len() < 3 {
            let origin = IVec3::new(
                (rng.below(3) as i32 - 1).saturating_mul(CHUNK),
                (rng.below(3) as i32 - 1).saturating_mul(CHUNK),
                (rng.below(3) as i32 - 1).saturating_mul(CHUNK),
            );

            if !chunks.contains(&origin) {
                chunks.push(origin);
            }
        }

        chunks.truncate(8);
        chunks.sort_unstable_by_key(IVec3::to_array);
        chunks
    }

    fn scattered_origins(rng: &mut Rng) -> Vec<IVec3> {
        (0..8)
            .map(|_| {
                IVec3::new(
                    (rng.below(64) as i32 - 32).saturating_mul(CHUNK),
                    (rng.below(64) as i32 - 32).saturating_mul(CHUNK),
                    (rng.below(64) as i32 - 32).saturating_mul(CHUNK),
                )
            })
            .collect()
    }

    fn repeated_edits(rng: &mut Rng, origins: &[IVec3]) -> Vec<VoxelEdit> {
        let mut edits = Vec::new();

        for _ in 0..rng.below(16).saturating_add(4) {
            let origin = origins[rng.below(origins.len() as u64) as usize];
            let local = UVec3::new(
                u32::try_from(rng.below(8)).unwrap_or(0),
                u32::try_from(rng.below(8)).unwrap_or(0),
                u32::try_from(rng.below(8)).unwrap_or(0),
            )
            .as_ivec3();

            for _ in 0..rng.below(4).saturating_add(1) {
                let change = if rng.below(2) == 0 {
                    VoxelChange::Clear
                } else {
                    VoxelChange::Set(u8_below(rng, 256))
                };

                edits.push(VoxelEdit {
                    position: origin.saturating_add(local),
                    change,
                });
            }
        }

        let set_then_clear = origins[0].saturating_add(IVec3::new(1, 1, 1));
        let clear_then_set = origins[1].saturating_add(IVec3::new(2, 3, 4));

        edits.push(VoxelEdit {
            position: set_then_clear,
            change: VoxelChange::Set(11),
        });
        edits.push(VoxelEdit {
            position: set_then_clear,
            change: VoxelChange::Clear,
        });
        edits.push(VoxelEdit {
            position: clear_then_set,
            change: VoxelChange::Clear,
        });
        edits.push(VoxelEdit {
            position: clear_then_set,
            change: VoxelChange::Set(12),
        });

        edits
    }

    struct RandomizedBatch {
        world: World,
        edits: Vec<VoxelEdit>,
        tracked: TrackedCoords,
        projected: usize,
        scattered: bool,
    }

    fn randomized_batch(rng: &mut Rng, case: u32) -> RandomizedBatch {
        let scattered = case % 2 == 1;
        let world = random_world(rng);
        let origins = if scattered {
            scattered_origins(rng)
        } else {
            chunk_origins(rng, &world)
        };
        let edits = repeated_edits(rng, &origins);
        let projected = projected_count(&world, &edits);
        let tracked = origins.iter().copied().step_by(2).collect();

        RandomizedBatch {
            world,
            edits,
            tracked,
            projected,
            scattered,
        }
    }

    fn case_context(seed: u64, case: u32, scattered: bool) -> String {
        format!("seed {seed:#x} case {case} (scattered: {scattered})")
    }

    #[test]
    fn randomized_projections_match_the_applied_count() {
        let seed = 0x0C02_9A0F;
        let mut rng = Rng::new(seed);

        for case in 0..32u32 {
            let RandomizedBatch {
                mut world,
                edits,
                tracked,
                projected,
                scattered,
            } = randomized_batch(&mut rng, case);
            let context = case_context(seed, case, scattered);

            edit_world(&mut world, &edits, &tracked)
                .unwrap_or_else(|error| panic!("{context}: batch rejected: {error}"));

            assert_eq!(
                world.voxel_count(),
                projected,
                "{context}: the projection did not match the applied count"
            );
        }
    }

    #[test]
    fn randomized_over_budget_batches_are_refused_whole() {
        let seed = 0x0C03_B0B0;
        let mut rng = Rng::new(seed);
        let mut refusals = 0usize;

        for case in 0..32u32 {
            let RandomizedBatch {
                mut world,
                edits,
                tracked,
                projected,
                scattered,
            } = randomized_batch(&mut rng, case);

            if projected == 0 {
                continue;
            }

            let context = case_context(seed, case, scattered);
            let before_count = world.voxel_count();
            let before_emission = emit_snapshots(&world).unwrap();
            let tracked_before = tracked.clone();
            let limit = projected - 1;

            let error = {
                let _budget = set_cell_budget(limit);

                edit_world(&mut world, &edits, &tracked).unwrap_err()
            };

            assert_eq!(
                error,
                EditError::over_budget(projected, limit),
                "{context}: the refusal does not name the projected count and limit"
            );
            assert!(
                error.to_string().contains(&projected.to_string()),
                "{context}: the message does not name the projected count {projected}"
            );
            assert_eq!(
                world.voxel_count(),
                before_count,
                "{context}: the world changed"
            );
            assert_eq!(
                tracked, tracked_before,
                "{context}: the tracked set changed"
            );
            assert_eq!(
                emit_snapshots(&world).unwrap(),
                before_emission,
                "{context}: the emission changed"
            );

            refusals = refusals.saturating_add(1);
        }

        assert!(refusals > 0, "seed {seed:#x}: no batch exceeded the budget");
    }

    #[test]
    fn compiled_snapshots_match_the_emitter_on_randomized_edits() {
        let mut rng = Rng::new(0x00ED_1701);

        for case in 0..48u32 {
            let mut world = random_world(&mut rng);
            let chunks = chunk_origins(&mut rng, &world);
            let edits = random_edits(&mut rng, &chunks);
            let context = format!("case {case}");

            let tracked: TrackedCoords = chunks
                .iter()
                .copied()
                .step_by(2)
                .chain([IVec3::new(64, 64, 64)])
                .collect();

            let batch = edit_world(&mut world, &edits, &tracked).unwrap();

            let mut compiled: Vec<IVec3> = batch
                .snapshots
                .iter()
                .map(|snapshot| snapshot.global_coords)
                .collect();
            compiled.sort_unstable_by_key(IVec3::to_array);

            let mut touched: Vec<IVec3> = edits
                .iter()
                .map(|edit| grid_origin(edit.position, MICRO_CHUNK_LENGTH))
                .collect();
            touched.sort_unstable_by_key(IVec3::to_array);
            touched.dedup();

            assert_eq!(
                compiled, touched,
                "{context}: the compiled chunks are not the touched chunks"
            );

            for snapshot in &batch.snapshots {
                assert_self_consistent(&world, snapshot);
            }

            let mut expected_tracked = tracked.clone();

            for snapshot in &batch.snapshots {
                if snapshot.occupied_count() == 0 {
                    expected_tracked.remove(&snapshot.global_coords);
                } else {
                    expected_tracked.insert(snapshot.global_coords);
                }
            }

            assert_eq!(
                batch.tracked, expected_tracked,
                "{context}: the tracked set does not follow from the snapshots"
            );

            assert_matches_emit(&world, &batch, &context);
        }
    }

    #[test]
    fn a_perturbed_snapshot_stops_matching_the_world() {
        let mut world = World::default();

        let batch = edit_world(
            &mut world,
            &[set(0, 0, 0, 3), set(7, 0, 0, 4)],
            &TrackedCoords::default(),
        )
        .unwrap();

        let Some((Some(compiled), Some(emitted))) =
            compiled_against_emitted(&world, &batch, IVec3::ZERO)
        else {
            panic!("the case needs a compiled and an emitted chunk");
        };

        assert!(
            matches_emit(&compiled, Some(&emitted)),
            "the unperturbed compile has to match"
        );

        let mut shifted = compiled.clone();
        let mut materials = shifted.chunk.materials().to_vec();

        if let Some(material) = materials.first_mut() {
            *material = material.wrapping_add(1);
        }

        shifted.chunk =
            MicroChunk::new(*shifted.chunk.mask(), materials).expect("the count is unchanged");

        assert!(
            !matches_emit(&shifted, Some(&emitted)),
            "one material shifted by a slot must fail the comparison"
        );

        let mut dropped = compiled;
        let mut mask = *dropped.chunk.mask();
        let mut materials = dropped.chunk.materials().to_vec();
        let last = (0..MICRO_CELLS).rfind(|&cell| micro::occupied_cell(&mask, cell));

        if let Some(cell) = last {
            micro::set_cell(&mut mask, cell, false);
            materials.pop();
        }

        dropped.chunk = MicroChunk::new(mask, materials).expect("the cell and its material go");

        assert!(
            !matches_emit(&dropped, Some(&emitted)),
            "one material dropped must fail the comparison"
        );
    }

    fn random_cells(rng: &mut Rng) -> Vec<(usize, u8)> {
        let mut cells: Vec<(usize, u8)> = Vec::new();

        for cell in 0..MICRO_CELLS {
            if rng.below(16) == 0 {
                cells.push((cell, u8_below(rng, 256)));
            }
        }

        if cells.is_empty() {
            let cell = usize::try_from(rng.below(MICRO_CELLS as u64)).unwrap_or(0);

            cells.push((cell, u8_below(rng, 256)));
        }

        cells
    }

    fn payload_of(cells: &[(usize, u8)]) -> ([u8; MICRO_BYTES], Vec<u8>) {
        let mut mask = [0u8; MICRO_BYTES];
        let mut materials = Vec::with_capacity(cells.len());

        for (cell, material) in cells {
            micro::set_cell(&mut mask, *cell, true);
            materials.push(*material);
        }

        (mask, materials)
    }

    fn chunk_origin_in_lattice(rng: &mut Rng) -> IVec3 {
        let axis = |rng: &mut Rng| {
            i32::try_from(rng.below(9))
                .unwrap_or(4)
                .saturating_sub(4)
                .saturating_mul(CHUNK)
        };

        IVec3::new(axis(rng), axis(rng), axis(rng))
    }

    #[test]
    fn a_commanded_chunk_round_trips_through_the_store_and_the_emitter() {
        let seed = 0x00D0_11D1;
        let mut rng = Rng::new(seed);

        for case in 0..64u32 {
            let cells = random_cells(&mut rng);
            let (mask, materials) = payload_of(&cells);
            let origin = chunk_origin_in_lattice(&mut rng);
            let context = format!("seed {seed:#x} case {case} at {origin}");

            let edit = MicroChunkEdit {
                origin,
                chunk: MicroChunk::new(mask, materials.clone())
                    .unwrap_or_else(|error| panic!("{context}: the fixture is valid: {error}")),
            };

            let mut world = World::default();

            let edits = edit
                .diff(&world)
                .unwrap_or_else(|error| panic!("{context}: the diff resolves: {error}"));

            assert_eq!(edits.len(), cells.len(), "{context}: one edit per cell");

            edit_world(&mut world, &edits, &TrackedCoords::default())
                .unwrap_or_else(|error| panic!("{context}: the batch applies: {error}"));

            let entry = world
                .chunk_entry(origin)
                .unwrap_or_else(|| panic!("{context}: the store holds the chunk"));

            assert_eq!(entry.mask(), &mask, "{context}: the store's mask");
            assert_eq!(
                entry.materials(),
                materials.as_slice(),
                "{context}: the store's order"
            );

            let snapshot = emit_snapshots(&world)
                .unwrap_or_else(|error| panic!("{context}: the world emits: {error}"))
                .into_iter()
                .find(|snapshot| snapshot.global_coords == origin)
                .unwrap_or_else(|| panic!("{context}: the emitter holds the chunk"));

            assert_eq!(
                snapshot.occupied_count(),
                cells.len(),
                "{context}: the occupied count is the command's"
            );
            assert_eq!(
                snapshot.chunk.mask(),
                &mask,
                "{context}: the emitted cells are the command's"
            );
            assert_eq!(
                snapshot.chunk.materials(),
                materials,
                "{context}: each emitted material sits at the command's cell"
            );
        }
    }

    #[test]
    fn compiling_a_settled_world_is_stable() {
        let mut rng = Rng::new(0x5E77_1ED);
        let mut world = random_world(&mut rng);
        let chunks = chunk_origins(&mut rng, &world);
        let edits = random_edits(&mut rng, &chunks);

        let first = edit_world(&mut world, &edits, &TrackedCoords::default()).unwrap();
        let second = edit_world(&mut world, &edits, &first.tracked).unwrap();

        assert_eq!(
            first.snapshots, second.snapshots,
            "the compile reads the world, not the edits"
        );
    }
}
