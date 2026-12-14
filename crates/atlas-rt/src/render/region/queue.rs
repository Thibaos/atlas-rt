use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::JoinHandle,
};

use anyhow::bail;
use glam::IVec3;
use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use tracing::error;

use crate::{
    render::region::pack::{RegionData, pack_region},
    world::{
        diff::snapshot::MicroChunkSnapshot,
        grid::{assert_region_index_in_lattice, region_index_of},
    },
};

type RegionMirror = HashMap<IVec3, MicroChunkSnapshot, FxBuildHasher>;

#[derive(Default)]
struct QueueState {
    pending: FxHashMap<IVec3, MicroChunkSnapshot>,
    mirrors: FxHashMap<IVec3, RegionMirror>,
    applied: FxHashMap<IVec3, Option<RegionData>>,
    applied_batches: u64,
    busy: bool,
    idle: bool,
    shutdown: bool,
}

#[derive(Default)]
struct ChangeQueueInner {
    state: Mutex<QueueState>,
    wake_worker: Condvar,
    wake_renderer: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone)]
pub struct ChangeQueue {
    inner: Arc<ChangeQueueInner>,
}

impl ChangeQueue {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Default::default()),
        }
    }

    #[cfg(test)]
    pub fn submit_microchunk(&self, snapshot: MicroChunkSnapshot) {
        assert_region_index_in_lattice(region_index_of(snapshot.global_coords));
        lock(&self.inner.state)
            .pending
            .insert(snapshot.global_coords, snapshot);
        self.inner.wake_worker.notify_all();
    }

    pub fn submit_batch<I>(&self, snapshots: I) -> anyhow::Result<()>
    where
        I: IntoIterator<Item = MicroChunkSnapshot>,
    {
        {
            let mut state = lock(&self.inner.state);

            for snapshot in snapshots {
                assert_region_index_in_lattice(region_index_of(snapshot.global_coords));
                state.pending.insert(snapshot.global_coords, snapshot);
            }
        }

        self.inner.wake_worker.notify_all();

        Ok(())
    }

    #[cfg(test)]
    pub fn pending_count(&self) -> usize {
        lock(&self.inner.state).pending.len()
    }

    #[cfg(test)]
    pub(crate) fn drain_pending(&self) -> Vec<MicroChunkSnapshot> {
        std::mem::take(&mut lock(&self.inner.state).pending)
            .into_values()
            .collect()
    }

    pub(crate) fn shutdown(&self) {
        lock(&self.inner.state).shutdown = true;
        self.inner.wake_worker.notify_all();
    }
}

pub struct RendererInput {
    queue: ChangeQueue,
    worker: Option<JoinHandle<anyhow::Result<()>>>,
}

impl RendererInput {
    pub fn new() -> anyhow::Result<Self> {
        let queue = ChangeQueue::new();
        let inner = queue.inner.clone();
        let worker = std::thread::Builder::new()
            .name("region-input-worker".to_string())
            .spawn(move || worker_loop(&inner))?;

        Ok(Self {
            queue,
            worker: Some(worker),
        })
    }

    #[cfg(test)]
    pub fn change_queue(&self) -> ChangeQueue {
        self.queue.clone()
    }

    #[cfg(test)]
    pub fn submit_microchunk(&self, snapshot: MicroChunkSnapshot) {
        self.queue.submit_microchunk(snapshot);
    }

    pub fn submit_batch<I>(&self, snapshots: I) -> anyhow::Result<()>
    where
        I: IntoIterator<Item = MicroChunkSnapshot>,
    {
        self.queue.submit_batch(snapshots)
    }

    pub fn wait_until_idle(&self) -> anyhow::Result<()> {
        let _guard = self
            .queue
            .inner
            .wake_renderer
            .wait_while(lock(&self.queue.inner.state), |state| {
                !state.pending.is_empty() || state.busy
            })
            .unwrap_or_else(PoisonError::into_inner);

        Ok(())
    }

    #[cfg(test)]
    pub(in crate::render) fn take_dirty_regions(&self) -> Vec<IVec3> {
        let mut dirty: Vec<IVec3> = std::mem::take(&mut lock(&self.queue.inner.state).applied)
            .into_keys()
            .collect();
        dirty.sort_unstable_by_key(IVec3::to_array);

        dirty
    }

    pub(in crate::render) fn take_applied_packs(
        &self,
    ) -> anyhow::Result<Vec<(IVec3, Option<RegionData>)>> {
        let mut taken: Vec<_> = std::mem::take(&mut lock(&self.queue.inner.state).applied)
            .into_iter()
            .collect();

        taken.sort_unstable_by_key(|(region, _)| region.to_array());

        Ok(taken)
    }

    pub(in crate::render) fn take_applied_generation(&self) -> u64 {
        lock(&self.queue.inner.state).applied_batches
    }

    pub fn packed_region(&self, region_index: IVec3) -> anyhow::Result<Option<RegionData>> {
        let mut state = lock(&self.queue.inner.state);

        if let Some(pack) = state.applied.remove(&region_index) {
            return Ok(pack);
        }

        if state.mirrors.contains_key(&region_index) {
            bail!("region {region_index} has no ready pack");
        }

        Ok(None)
    }

    pub fn packed_regions(&self) -> anyhow::Result<Vec<RegionData>> {
        Ok(self
            .take_applied_packs()?
            .into_iter()
            .filter_map(|(_, pack)| pack)
            .collect())
    }

    #[cfg(test)]
    pub fn region_count(&self) -> usize {
        lock(&self.queue.inner.state).mirrors.len()
    }

    #[cfg(test)]
    pub fn worker_idle(&self) -> bool {
        lock(&self.queue.inner.state).idle
    }
}

impl Drop for RendererInput {
    fn drop(&mut self) {
        self.queue.shutdown();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            error!("region input worker panicked");
        }
    }
}

fn worker_loop(inner: &Arc<ChangeQueueInner>) -> anyhow::Result<()> {
    loop {
        let taken = {
            let mut state = lock(&inner.state);
            state.idle = true;
            state = inner
                .wake_worker
                .wait_while(state, |state| state.pending.is_empty() && !state.shutdown)
                .unwrap_or_else(PoisonError::into_inner);
            state.idle = false;

            if state.pending.is_empty() {
                break;
            }

            state.busy = true;

            std::mem::take(&mut state.pending)
                .into_values()
                .collect::<Vec<MicroChunkSnapshot>>()
        };

        let work = {
            let mut state = lock(&inner.state);
            let dirty = apply_snapshots(&mut state.mirrors, taken);
            state.applied_batches = state.applied_batches.wrapping_add(1);

            dirty
                .into_iter()
                .map(|region| {
                    let mirror = state.mirrors.remove(&region);
                    (region, mirror)
                })
                .collect::<Vec<_>>()
        };

        let packed = work
            .into_par_iter()
            .map(|(region, mirror)| {
                let pack = mirror
                    .as_ref()
                    .map(|mirror| {
                        debug_assert!(!mirror.is_empty(), "packing an empty mirror");
                        let snapshots: Vec<&MicroChunkSnapshot> = mirror.values().collect();
                        pack_region(region, &snapshots)
                    })
                    .transpose()?;

                Ok((region, mirror, pack))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        {
            let mut state = lock(&inner.state);

            for (region, mirror, pack) in packed {
                if let Some(mirror) = mirror {
                    state.mirrors.insert(region, mirror);
                }

                state.applied.insert(region, pack);
            }

            state.busy = false;
        }

        inner.wake_renderer.notify_all();
    }

    Ok(())
}

pub fn apply_snapshots(
    mirrors: &mut FxHashMap<IVec3, RegionMirror>,
    snapshots: Vec<MicroChunkSnapshot>,
) -> Vec<IVec3> {
    let mut dirty: FxHashSet<IVec3> = FxHashSet::default();

    for snapshot in snapshots {
        let region_index = region_index_of(snapshot.global_coords);
        let mirror = mirrors.entry(region_index).or_default();
        let changed = if snapshot.occupied_count() == 0 {
            mirror.remove(&snapshot.global_coords).is_some()
        } else if mirror.get(&snapshot.global_coords) != Some(&snapshot) {
            mirror.insert(snapshot.global_coords, snapshot);
            true
        } else {
            false
        };

        if changed {
            dirty.insert(region_index);
        }
    }

    mirrors.retain(|_, mirror| !mirror.is_empty());
    let mut dirty: Vec<IVec3> = dirty.into_iter().collect();
    dirty.sort_unstable_by_key(IVec3::to_array);

    dirty
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    use crate::{
        render::region::pack::pack_regions,
        world::{
            World,
            diff::snapshot::emit_snapshots,
            grid::{MICRO_CHUNK_LENGTH, region_index_of},
            micro::MicroChunk,
        },
    };

    fn snapshot(coords: IVec3, cells: &[(u32, u8)]) -> MicroChunkSnapshot {
        let mut mask = [0u8; 64];
        let mut materials = Vec::new();
        let mut cells: Vec<_> = cells.iter().copied().collect();
        cells.sort_unstable_by_key(|&(idx, _)| idx);
        for (idx, material) in cells {
            mask[(idx / 8) as usize] |= 1 << (idx % 8);
            materials.push(material);
        }
        debug_assert_eq!(
            materials.len(),
            mask.iter().map(|b| b.count_ones() as usize).sum()
        );
        MicroChunkSnapshot {
            global_coords: coords,
            chunk: MicroChunk::new(mask, materials).expect("the cells and their materials agree"),
        }
    }

    fn zero(coords: IVec3) -> MicroChunkSnapshot {
        MicroChunkSnapshot::cleared(coords)
    }

    #[test]
    fn pending_set_coalesces_last_wins() {
        let queue = ChangeQueue::new();
        let coords = IVec3::new(8, 0, 0);
        queue.submit_microchunk(snapshot(coords, &[(0, 1)]));
        queue.submit_microchunk(snapshot(coords, &[(0, 2), (3, 5)]));

        assert_eq!(queue.pending_count(), 1);
        let drained = queue.drain_pending();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].global_coords, coords);
        assert_eq!(drained[0].chunk.materials(), vec![2, 5]);
    }

    #[test]
    fn submit_batch_coalesces_duplicates() {
        let queue = ChangeQueue::new();

        queue
            .submit_batch([
                snapshot(IVec3::new(0, 0, 0), &[(0, 1)]),
                snapshot(IVec3::new(8, 0, 0), &[(1, 2)]),
                snapshot(IVec3::new(0, 0, 0), &[(2, 9)]),
            ])
            .unwrap();

        assert_eq!(queue.pending_count(), 2);

        let drained = queue.drain_pending();
        let by_coords: HashMap<_, _> = drained
            .iter()
            .map(|s| (s.global_coords, s.chunk.materials().to_vec()))
            .collect();

        assert_eq!(by_coords[&IVec3::new(0, 0, 0)], vec![9]);
        assert_eq!(by_coords[&IVec3::new(8, 0, 0)], vec![2]);
    }

    #[test]
    fn apply_is_idempotent_and_last_wins() {
        let mut mirrors = HashMap::default();
        let coords = IVec3::new(0, 0, 0);
        let region = region_index_of(coords);

        let first = snapshot(coords, &[(0, 1)]);
        assert_eq!(
            apply_snapshots(&mut mirrors, vec![first.clone()]),
            vec![region]
        );
        assert_eq!(mirrors[&region].get(&coords), Some(&first));

        assert!(apply_snapshots(&mut mirrors, vec![first.clone()]).is_empty());

        let second = snapshot(coords, &[(0, 2), (5, 3)]);
        assert_eq!(
            apply_snapshots(&mut mirrors, vec![second.clone()]),
            vec![region]
        );
        assert_eq!(mirrors[&region].get(&coords), Some(&second));

        assert_eq!(
            apply_snapshots(&mut mirrors, vec![zero(coords)]),
            vec![region]
        );
        assert!(mirrors.is_empty(), "emptied mirror must be dropped");

        assert!(apply_snapshots(&mut mirrors, vec![zero(IVec3::new(8, 8, 8))]).is_empty());
        assert!(mirrors.is_empty());
    }

    #[test]
    fn a_full_clear_empties_every_region() {
        let input = RendererInput::new().unwrap();
        let coords = [
            IVec3::new(0, 0, 0),
            IVec3::new(256, 0, 0),
            IVec3::new(-256, 0, 0),
            IVec3::new(0, 512, 0),
        ];

        input
            .submit_batch(coords.map(|coords| snapshot(coords, &[(0, 1)])))
            .unwrap();
        input.wait_until_idle().unwrap();

        assert_eq!(input.take_dirty_regions().len(), 4);

        input.submit_batch(coords.map(zero)).unwrap();
        input.wait_until_idle().unwrap();

        assert_eq!(
            input.take_dirty_regions().len(),
            4,
            "residency must see every exited region"
        );
        assert!(input.region_count() == 0, "every mirror must be dropped");
        assert!(input.packed_regions().unwrap().is_empty());
    }

    #[test]
    fn clearing_an_empty_world_submits_nothing() {
        let input = RendererInput::new().unwrap();

        input.submit_batch([]).unwrap();
        input.wait_until_idle().unwrap();

        assert!(input.packed_regions().unwrap().is_empty());
        assert!(input.take_dirty_regions().is_empty());
    }

    #[test]
    fn region_ids_derived_from_global_coords() {
        let mut mirrors = HashMap::default();
        apply_snapshots(
            &mut mirrors,
            vec![
                snapshot(IVec3::new(-8, -8, -8), &[(0, 1)]),
                snapshot(IVec3::new(0, 0, 0), &[(0, 2)]),
            ],
        );
        let mut keys: Vec<_> = mirrors.keys().copied().collect();
        keys.sort_unstable_by_key(|key| key.to_array());
        assert_eq!(keys, vec![IVec3::new(-1, -1, -1), IVec3::ZERO]);
    }

    #[test]
    #[should_panic(expected = "exceeds the renderer lattice")]
    fn submit_rejects_out_of_lattice_snapshot() {
        let input = RendererInput::new().unwrap();
        input.submit_microchunk(snapshot(IVec3::new(2048, 0, 0), &[(0, 1)]));
    }

    #[test]
    fn lattice_boundary_is_exclusive_high() {
        let input = RendererInput::new().unwrap();
        input.submit_microchunk(snapshot(IVec3::new(2047, 2047, 2047), &[(0, 1)]));
        input.wait_until_idle().unwrap();

        assert_eq!(region_index_of(IVec3::new(2047, 0, 0)), IVec3::new(7, 0, 0));
        assert_eq!(region_index_of(IVec3::new(2048, 0, 0)), IVec3::new(8, 0, 0));
    }

    #[test]
    fn rejected_submit_does_not_poison_queue() {
        let input = RendererInput::new().unwrap();

        let queue = input.change_queue();
        let rejected = std::thread::spawn(move || {
            queue
                .submit_batch([snapshot(IVec3::new(2048, 0, 0), &[(0, 1)])])
                .unwrap();
        });

        assert!(rejected.join().is_err(), "out-of-lattice batch must panic");

        input.submit_microchunk(snapshot(IVec3::new(0, 0, 0), &[(0, 1)]));
        input.wait_until_idle().unwrap();

        assert_eq!(input.region_count(), 1);
        assert_eq!(input.take_dirty_regions(), vec![IVec3::ZERO]);
    }

    #[test]
    fn out_of_order_snapshots_converge() {
        let input = RendererInput::new().unwrap();
        let coords_a = IVec3::new(0, 0, 0);
        let coords_b = IVec3::new(8, 0, 0);
        let coords_c = IVec3::new(16, 0, 0);

        input
            .submit_batch([snapshot(coords_a, &[(0, 1)]), snapshot(coords_b, &[(0, 2)])])
            .unwrap();

        input.submit_microchunk(snapshot(coords_a, &[(1, 9)])); // A updated, out of order
        input.submit_microchunk(snapshot(coords_b, &[(0, 2)])); // B re-sent (identical)
        input.submit_microchunk(snapshot(coords_c, &[(0, 3)]));
        input.wait_until_idle().unwrap();

        let expected = vec![
            snapshot(coords_a, &[(1, 9)]),
            snapshot(coords_b, &[(0, 2)]),
            snapshot(coords_c, &[(0, 3)]),
        ];

        let direct = pack_regions(&expected).unwrap();
        let through_contract = input.packed_regions().unwrap();

        assert_eq!(through_contract.len(), 1);
        assert_eq!(through_contract[0].blocks, direct[0].blocks);
        assert_eq!(through_contract[0].aabbs, direct[0].aabbs);
    }

    #[test]
    fn startup_batch_matches_direct_pack() {
        let mut world = World::default();

        world.set_voxel(IVec3::new(7, 0, 0), 1);
        world.set_voxel(IVec3::new(255, 0, 0), 2);
        world.set_voxel(IVec3::new(256, 0, 0), 3);

        let snapshots = emit_snapshots(&world).unwrap();
        let input = RendererInput::new().unwrap();
        input.submit_batch(snapshots.iter().cloned()).unwrap();
        input.wait_until_idle().unwrap();

        let direct = pack_regions(&snapshots).unwrap();
        let through_contract = input.packed_regions().unwrap();

        assert_eq!(through_contract.len(), 2);

        for (a, b) in through_contract.iter().zip(&direct) {
            assert_eq!(a.region_index, b.region_index);
            assert_eq!(a.blocks, b.blocks);
            assert_eq!(a.aabbs, b.aabbs);
        }
    }

    #[test]
    fn startup_packs_leave_no_region_for_the_first_frame() {
        let input = RendererInput::new().unwrap();

        input
            .submit_batch([snapshot(IVec3::new(-8, -8, -8), &[(0, 1)])])
            .unwrap();
        input.wait_until_idle().unwrap();

        assert_eq!(input.packed_regions().unwrap().len(), 1);

        assert!(
            input.take_dirty_regions().is_empty(),
            "the store took the startup packs, so no region is still dirty"
        );
    }

    #[test]
    fn each_applied_batch_is_taken_once_with_its_pack() {
        let input = RendererInput::new().unwrap();
        let coords = IVec3::new(8, 0, 0);
        let region = region_index_of(coords);

        input.submit_batch([snapshot(coords, &[(0, 1)])]).unwrap();
        input.wait_until_idle().unwrap();

        let first = input.take_applied_packs().unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, region);
        assert!(first[0].1.is_some());

        input.submit_batch([snapshot(coords, &[(0, 2)])]).unwrap();
        input.wait_until_idle().unwrap();

        let second = input.take_applied_packs().unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].0, region);
        assert!(
            second[0].1.is_some(),
            "the second batch repacks the region once"
        );

        input.submit_batch([zero(coords)]).unwrap();
        input.wait_until_idle().unwrap();

        let third = input.take_applied_packs().unwrap();
        assert_eq!(third.len(), 1);
        assert_eq!(third[0].0, region);
        assert!(third[0].1.is_none(), "the emptied region reports no pack");

        assert!(input.take_applied_packs().unwrap().is_empty());
    }

    #[test]
    fn enqueue_from_threads_converges() {
        let input = RendererInput::new().unwrap();
        let queue = input.change_queue();

        const THREADS: i32 = 8;
        const PER_THREAD: i32 = 16;

        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                let queue = queue.clone();
                std::thread::spawn(move || {
                    for m in 0..PER_THREAD {
                        let coords =
                            IVec3::new((t * PER_THREAD + m) * MICRO_CHUNK_LENGTH as i32, t, 0);
                        queue.submit_microchunk(snapshot(coords, &[(0, (m % 256) as u8)]));
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }

        input.wait_until_idle().unwrap();

        assert_eq!(
            input.region_count(),
            4,
            "regions derived from global coords"
        );

        let expected: Vec<_> = (0..THREADS)
            .flat_map(|t| {
                (0..PER_THREAD).map(move |m| {
                    snapshot(
                        IVec3::new((t * PER_THREAD + m) * MICRO_CHUNK_LENGTH as i32, t, 0),
                        &[(0, (m % 256) as u8)],
                    )
                })
            })
            .collect();

        let direct = pack_regions(&expected).unwrap();
        let through_contract = input.packed_regions().unwrap();

        assert_eq!(through_contract.len(), direct.len());

        for (a, b) in through_contract.iter().zip(&direct) {
            assert_eq!(a.blocks, b.blocks);
            assert_eq!(a.aabbs, b.aabbs);
        }
    }

    #[test]
    fn worker_sleeps_when_idle_and_wakes_on_submit() {
        let input = RendererInput::new().unwrap();
        input.wait_until_idle().unwrap();

        let idle = (0..2000).any(|_| {
            if input.worker_idle() {
                true
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
                false
            }
        });

        assert!(
            idle,
            "worker must block on the condvar when idle (no polling)"
        );

        input.submit_microchunk(snapshot(IVec3::new(0, 0, 0), &[(0, 1)]));
        input.wait_until_idle().unwrap();
        assert_eq!(input.region_count(), 1);

        let idle_again = (0..2000).any(|_| {
            if input.worker_idle() {
                true
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
                false
            }
        });

        assert!(
            idle_again,
            "worker must return to the condvar wait after draining"
        );
    }

    #[test]
    fn dirty_regions_dedupe_and_clear() {
        let input = RendererInput::new().unwrap();
        input
            .submit_batch([
                snapshot(IVec3::new(0, 0, 0), &[(0, 1)]),
                snapshot(IVec3::new(8, 0, 0), &[(0, 2)]),
                snapshot(IVec3::new(256, 0, 0), &[(0, 3)]),
            ])
            .unwrap();
        input.wait_until_idle().unwrap();

        let dirty = input.take_dirty_regions();
        assert_eq!(dirty, vec![IVec3::ZERO, IVec3::new(1, 0, 0)]);

        input.wait_until_idle().unwrap();
        assert!(input.take_dirty_regions().is_empty());

        input.submit_microchunk(snapshot(IVec3::new(0, 0, 0), &[(1, 4)]));
        input.wait_until_idle().unwrap();
        let dirty = input.take_dirty_regions();
        assert_eq!(dirty, vec![IVec3::ZERO]);
        assert!(input.take_dirty_regions().is_empty());
    }

    #[test]
    fn emptying_a_region_drops_its_mirror() {
        let input = RendererInput::new().unwrap();

        let a = IVec3::new(0, 0, 0);
        let b = IVec3::new(8, 0, 0);

        input
            .submit_batch([snapshot(a, &[(0, 1)]), snapshot(b, &[(0, 2)])])
            .unwrap();
        input.wait_until_idle().unwrap();
        assert_eq!(input.region_count(), 1);

        input.submit_microchunk(zero(a));
        input.wait_until_idle().unwrap();
        assert_eq!(input.region_count(), 1, "one Micro-chunk still occupied");

        input.submit_microchunk(zero(b));
        input.wait_until_idle().unwrap();
        assert_eq!(
            input.region_count(),
            0,
            "last Micro-chunk removed → mirror dropped"
        );
        assert!(input.packed_regions().unwrap().is_empty());
    }

    #[test]
    fn emptied_region_yields_none_and_readd_repacks() {
        let input = RendererInput::new().unwrap();
        let coords = IVec3::new(8, 0, 0);
        let region = region_index_of(coords);

        input.submit_microchunk(snapshot(coords, &[(0, 1)]));
        input.wait_until_idle().unwrap();

        let packed = input.packed_region(region).unwrap().unwrap();
        assert_eq!(packed.region_index, region);

        input.submit_microchunk(zero(coords));
        input.wait_until_idle().unwrap();

        assert_eq!(input.region_count(), 0);
        assert!(
            input.packed_region(region).unwrap().is_none(),
            "a region emptied by the batch must yield None"
        );

        let restored = snapshot(coords, &[(0, 3), (63, 9)]);
        input.submit_microchunk(restored.clone());
        input.wait_until_idle().unwrap();

        assert_eq!(input.region_count(), 1);

        let repacked = input.packed_region(region).unwrap().unwrap();
        let expected = pack_regions(&[restored]).unwrap();

        assert_eq!(repacked.region_index, expected[0].region_index);
        assert_eq!(repacked.blocks, expected[0].blocks);
        assert_eq!(repacked.aabbs, expected[0].aabbs);
    }

    fn synthetic_batch(micro_chunks: usize) -> Vec<MicroChunkSnapshot> {
        const SLOT_MASK: i32 = 0x001F_FFFF;
        const STRIDE: i32 = 0x0012_D687;

        let mut pattern_mask = [0u8; 64];
        pattern_mask[0] = 0x0F;
        let pattern_materials = vec![1, 2, 3, 4];

        let mut slot = 0i32;
        let mut batch = Vec::with_capacity(micro_chunks);

        for _ in 0..micro_chunks {
            slot = slot.wrapping_add(STRIDE) & SLOT_MASK;

            let lx = slot & 31;
            let ly = slot.wrapping_shr(5) & 31;
            let lz = slot.wrapping_shr(10) & 31;

            let region = slot.wrapping_shr(15);

            let rx = region & 3;
            let ry = region.wrapping_shr(2) & 3;
            let rz = region.wrapping_shr(4) & 3;

            batch.push(MicroChunkSnapshot {
                global_coords: IVec3::new(
                    rx.wrapping_mul(256).wrapping_add(lx.wrapping_mul(8)),
                    ry.wrapping_mul(256).wrapping_add(ly.wrapping_mul(8)),
                    rz.wrapping_mul(256).wrapping_add(lz.wrapping_mul(8)),
                ),
                chunk: MicroChunk::new(pattern_mask, pattern_materials.clone())
                    .expect("the pattern's four bits carry four materials"),
            });
        }

        batch
    }

    #[test]
    #[ignore = "bench: cargo test --release mirror_apply_timings -- --ignored --nocapture"]
    fn mirror_apply_timings() {
        const MICRO_CHUNKS: usize = 1_750_000;
        const REGIONS: usize = 64;

        let build_start = Instant::now();
        let batch = synthetic_batch(MICRO_CHUNKS);
        let build = build_start.elapsed();

        let reapply_batch = batch.clone();
        let mut mirrors = HashMap::default();

        let start = Instant::now();
        let dirty = apply_snapshots(&mut mirrors, batch);
        let build_apply = start.elapsed();

        let start = Instant::now();
        let reapply_dirty = apply_snapshots(&mut mirrors, reapply_batch);
        let reapply = start.elapsed();

        println!("micro chunks    {MICRO_CHUNKS}");
        println!("regions         {REGIONS}");
        println!("build batch     {build:.3?}");
        println!("apply (build)   {build_apply:.3?}");
        println!("apply (reapply) {reapply:.3?}");

        assert_eq!(mirrors.len(), REGIONS);
        assert_eq!(dirty.len(), REGIONS);
        assert!(reapply_dirty.is_empty());
    }

    #[test]
    #[ignore = "bench: cargo test --release input_worker_pack_timings -- --ignored --nocapture"]
    fn input_worker_pack_timings() {
        let path =
            std::env::var("ATLAS_BENCH_VOX").unwrap_or_else(|_| "assets/bistro.vox".to_string());
        let data = dot_vox::load(&path).unwrap();
        let world = World::new(&data);

        let snapshots = emit_snapshots(&world).unwrap();
        let micro_chunks = snapshots.len();

        let start = Instant::now();
        let mut mirrors = HashMap::default();
        apply_snapshots(&mut mirrors, snapshots.clone());
        let apply = start.elapsed();

        let start = Instant::now();
        let mirror_regions = mirrors.len();
        let packed_bytes: usize = mirrors
            .iter()
            .map(|(region, mirror)| {
                let snapshots: Vec<_> = mirror.values().collect();
                pack_region(*region, &snapshots).unwrap().blocks.len()
            })
            .sum();
        let main_pack = start.elapsed();
        drop(mirrors);

        let input = RendererInput::new().unwrap();
        let start = Instant::now();
        input.submit_batch(snapshots).unwrap();
        input.wait_until_idle().unwrap();
        let worker_apply_pack = start.elapsed();

        let start = Instant::now();
        let regions = input.packed_regions().unwrap();
        let consume = start.elapsed();

        let consumed_bytes: usize = regions.iter().map(|region| region.blocks.len()).sum();

        println!("asset                 {path}");
        println!("micro chunks          {micro_chunks}");
        println!("regions               {mirror_regions}");
        println!("apply (old, main)     {apply:10.3?}");
        println!("pack (old, main)      {main_pack:10.3?}");
        println!("apply+pack (worker)   {worker_apply_pack:10.3?}");
        println!("consume (new, main)   {consume:10.3?}");
        println!("packed bytes          {packed_bytes}");

        assert_eq!(regions.len(), mirror_regions);
        assert_eq!(
            packed_bytes, consumed_bytes,
            "consume must yield every pack"
        );
    }
}
