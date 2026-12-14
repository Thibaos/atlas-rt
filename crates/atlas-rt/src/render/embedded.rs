use std::sync::Arc;

use anyhow::Context;
use vulkano::image::{Image, ImageCreateInfo, ImageType, ImageUsage};
use vulkano_taskgraph::{
    Id,
    descriptor_set::StorageImageId,
    graph::{ResourceMap, TaskGraph},
};

use vulkano::memory::DeviceMemory;

use crate::render::{
    capture::FrameCapture,
    context::RenderContext,
    output::delivery::{DELIVERY_FORMAT, SLOT_COUNT, allocate_ring},
    pipeline::{
        FrameInput, PassTarget, RenderCore, RenderMode, RenderTarget, bindless_storage_image,
        default_scene, destroy_storage_images, production_raygen,
    },
    region::{queue::RendererInput, residency::RegionStore},
};

pub const REWRITE_GATE_TICKS: u64 = 3;

#[derive(Clone, Copy, Debug, Default)]
pub struct WrapTimes {
    pub wrapped_at: [Option<u64>; SLOT_COUNT],
    pub tick: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct PublishedSlot {
    pub slot: usize,
    pub extent: [u32; 2],
    pub version: u64,
    pub generation: u64,
}

pub struct EmbeddedPipeline {
    physical: Vec<Id<Image>>,
    delivery_extent: [u32; 2],
    virtual_slots: Vec<Id<Image>>,
    storage_ids: Vec<StorageImageId>,
    core: RenderCore,
    version: u64,
    generation: u64,
}

const fn next_version(version: u64, changed: bool, generation: u64, previous: u64) -> u64 {
    if changed || generation > previous {
        version.wrapping_add(1)
    } else {
        version
    }
}

fn slot_storage_ids(
    gpu: &RenderContext,
    physical: &[Id<Image>],
) -> anyhow::Result<Vec<StorageImageId>> {
    physical
        .iter()
        .map(|physical| {
            let image = gpu.resources.image(*physical).image().clone();
            bindless_storage_image(&gpu.resources, &image)
        })
        .collect()
}

impl EmbeddedPipeline {
    fn physical_id(&self, slot: usize) -> anyhow::Result<Id<Image>> {
        self.physical
            .get(slot)
            .copied()
            .context("delivery slot out of range")
    }
}

#[cfg(test)]
mod tests {
    use super::{REWRITE_GATE_TICKS, WrapTimes, gated_slot, next_version};
    use crate::render::output::delivery::SLOT_COUNT;

    fn wrap_times(wrapped_at: [Option<u64>; SLOT_COUNT], tick: u64) -> WrapTimes {
        WrapTimes { wrapped_at, tick }
    }

    #[test]
    fn never_wrapped_slots_start_eligible() {
        assert_eq!(gated_slot(&wrap_times([None; SLOT_COUNT], 0)), Some(0));
    }

    #[test]
    fn the_gate_opens_on_the_third_tick() {
        let wrap_times = wrap_times([Some(0), None, None], REWRITE_GATE_TICKS);

        assert_eq!(gated_slot(&wrap_times), Some(0));
    }

    #[test]
    fn a_slot_wrapped_on_the_last_tick_is_held() {
        let wrap_times = wrap_times([Some(0), Some(9), Some(9)], REWRITE_GATE_TICKS - 1);

        assert_eq!(
            gated_slot(&wrap_times),
            None,
            "one tick is not the rewrite distance ADR 0007 proves"
        );
    }

    #[test]
    fn every_recently_wrapped_slot_skips_the_frame() {
        let wrap_times = wrap_times([Some(9), Some(9), Some(9)], 9);

        assert_eq!(gated_slot(&wrap_times), None);
    }

    #[test]
    fn the_oldest_waiting_slot_wins() {
        let wrap_times = wrap_times([Some(5), Some(0), Some(3)], 5);

        assert_eq!(
            gated_slot(&wrap_times),
            Some(1),
            "the slot wrapped first is the one a viewer stopped needing first"
        );
    }

    fn only_slot_zero(wrap: u64, tick: u64) -> WrapTimes {
        wrap_times([Some(wrap), Some(tick), Some(tick)], tick)
    }

    #[test]
    fn the_admitted_write_lands_exactly_the_gate_after_the_wrap() {
        for wrap in 0..64_u64 {
            let opening = wrap + REWRITE_GATE_TICKS;

            assert_eq!(
                gated_slot(&only_slot_zero(wrap, opening)),
                Some(0),
                "a write at tick {opening} lands exactly {REWRITE_GATE_TICKS} after the wrap at {wrap}"
            );

            assert_eq!(
                gated_slot(&only_slot_zero(wrap, opening - 1)),
                None,
                "a write at tick {} would land {} after the wrap at {wrap}",
                opening - 1,
                REWRITE_GATE_TICKS - 1
            );
        }
    }

    const SNAPSHOT_NAMES_ITS_OWN_FRAME: u64 = 1;

    struct HostLoop {
        tick: u64,
        snapshot_lag: u64,
        frames: u64,
        written: [Option<u64>; SLOT_COUNT],
        wrapped_at: [Option<u64>; SLOT_COUNT],
        snapshot: WrapTimes,
        rewrite_gaps: Vec<u64>,
        refused: Vec<u64>,
    }

    impl HostLoop {
        const fn new(snapshot_lag: u64) -> Self {
            Self {
                tick: 0,
                snapshot_lag,
                frames: 0,
                written: [None; SLOT_COUNT],
                wrapped_at: [None; SLOT_COUNT],
                snapshot: WrapTimes {
                    wrapped_at: [None; SLOT_COUNT],
                    tick: 0,
                },
                rewrite_gaps: Vec::new(),
                refused: Vec::new(),
            }
        }

        fn step(&mut self) {
            let write_tick = self.tick;

            let Some(slot) = gated_slot(&self.snapshot) else {
                self.refused.push(write_tick);

                return;
            };

            if let Some(previous) = self.written.get(slot).copied().flatten() {
                self.rewrite_gaps.push(write_tick.saturating_sub(previous));
            }

            self.written[slot] = Some(write_tick);
            self.wrapped_at[slot] = Some(write_tick);
            self.frames = self.frames.saturating_add(1);
        }

        fn wrap(&mut self) {
            self.tick = self.tick.saturating_add(1);

            let reported = if self.snapshot_lag == SNAPSHOT_NAMES_ITS_OWN_FRAME {
                self.tick
            } else {
                self.tick.saturating_sub(1)
            };

            self.snapshot = WrapTimes {
                wrapped_at: self.wrapped_at,
                tick: reported,
            };
        }
    }

    #[test]
    fn a_worker_that_keeps_pace_delivers_every_tick() {
        const TICKS: u64 = 480;

        let mut host = HostLoop::new(SNAPSHOT_NAMES_ITS_OWN_FRAME);

        for _ in 0..TICKS {
            host.step();
            host.wrap();
        }

        assert!(
            host.refused.is_empty(),
            "a worker that keeps pace must never be refused: refused at {:?}",
            host.refused
        );

        assert_eq!(
            host.frames, TICKS,
            "every tick must carry a frame: 180/s of 240Hz is this test failing"
        );

        assert!(
            host.rewrite_gaps
                .iter()
                .all(|gap| *gap >= REWRITE_GATE_TICKS),
            "a slot may not be rewritten closer than the gate to its last write: {:?}",
            host.rewrite_gaps
                .iter()
                .filter(|gap| **gap < REWRITE_GATE_TICKS)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_snapshot_that_trails_its_own_wraps_starves_a_quarter_of_the_ticks() {
        const TICKS: u64 = 480;

        let mut host = HostLoop::new(0);

        for _ in 0..TICKS {
            host.step();
            host.wrap();
        }

        assert_eq!(
            host.refused.len() as u64,
            TICKS / 4,
            "one tick in four is refused: {:?}",
            host.refused
        );

        assert_eq!(
            host.frames,
            TICKS * 3 / 4,
            "three frames per four ticks is 180/s on a 240Hz monitor"
        );
    }

    #[test]
    fn a_frame_that_changes_nothing_keeps_the_version() {
        assert_eq!(next_version(0, false, 0, 0), 0);
    }

    #[test]
    fn a_frame_whose_apply_moved_a_region_turns_the_version_over() {
        assert_eq!(next_version(0, true, 0, 0), 1);
    }

    #[test]
    fn a_frame_that_takes_a_batch_turns_the_version_over_even_when_it_changed_nothing() {
        assert_eq!(
            next_version(0, false, 1, 0),
            1,
            "a batch the store took is what reopens a gate, not what it contained"
        );
    }

    #[test]
    fn the_version_turns_over_once_per_batch_taken() {
        let version = next_version(0, false, 1, 0);

        assert_eq!(next_version(version, false, 1, 1), 1);
    }

    #[test]
    fn a_rebuild_without_a_region_moving_is_not_a_content_change() {
        assert_eq!(
            next_version(0, false, 0, 0),
            0,
            "a TLAS rebuild for content that did not move is not a new world to show"
        );
    }
}

fn gated_slot(wrap_times: &WrapTimes) -> Option<usize> {
    let limit = wrap_times.tick.checked_sub(REWRITE_GATE_TICKS);

    wrap_times
        .wrapped_at
        .iter()
        .enumerate()
        .filter(|(_, wrapped)| {
            wrapped.is_none_or(|wrapped| limit.is_some_and(|limit| wrapped <= limit))
        })
        .min_by_key(|(_, wrapped)| wrapped.unwrap_or(u64::MAX))
        .map(|(slot, _)| slot)
}

impl EmbeddedPipeline {
    pub fn new(gpu: &RenderContext, extent: [u32; 2], ao_samples: u32) -> anyhow::Result<Self> {
        let physical = allocate_ring(gpu, extent)?;
        let store = RegionStore::new_empty(gpu)?;
        let input = RendererInput::new()?;

        let mut task_graph = TaskGraph::new(&gpu.resources);

        let virtual_slots = (0..SLOT_COUNT)
            .map(|_| {
                task_graph.add_image(&ImageCreateInfo {
                    image_type: ImageType::Dim2d,
                    format: DELIVERY_FORMAT,
                    usage: ImageUsage::STORAGE,
                    ..ImageCreateInfo::default()
                })
            })
            .collect::<Vec<_>>();

        let storage_ids = slot_storage_ids(gpu, &physical)?;

        let core = RenderCore::new(
            gpu,
            store,
            input,
            task_graph,
            PassTarget::Delivery(&virtual_slots),
            RenderTarget::Delivery {
                image: storage_ids[0],
                extent: [extent[0], extent[1], 1],
            },
            production_raygen::Scene {
                ao_samples,
                ..default_scene()
            },
        )?;

        Ok(Self {
            physical,
            delivery_extent: extent,
            virtual_slots,
            storage_ids,
            core,
            version: 0,
            generation: 0,
        })
    }

    pub fn upload_palette(
        &self,
        gpu: &RenderContext,
        colors: [[f32; 4]; 256],
    ) -> anyhow::Result<()> {
        self.core.store.upload_palette(gpu, colors)
    }

    pub const fn input(&self) -> &RendererInput {
        &self.core.input
    }

    pub const fn extent(&self) -> [u32; 2] {
        self.delivery_extent
    }

    pub const fn batch_version(&self) -> u64 {
        self.version
    }

    pub fn applied_generation(&self) -> u64 {
        self.core.input.take_applied_generation()
    }

    pub fn slot_memory(
        &self,
        gpu: &RenderContext,
        slot: usize,
    ) -> anyhow::Result<Arc<DeviceMemory>> {
        let physical = self.physical_id(slot)?;

        let image = gpu.resources.image(physical);
        let vulkano::image::ImageMemory::Normal(memories) = image.image().memory() else {
            anyhow::bail!("delivery image is not backed by bound memory");
        };

        memories
            .first()
            .map(|memory| memory.device_memory().clone())
            .context("delivery image has no bound memory")
    }

    pub fn capture(
        &self,
        gpu: &RenderContext,
        slot: usize,
        mode: RenderMode,
    ) -> anyhow::Result<FrameCapture> {
        let physical = self.physical_id(slot)?;

        crate::render::capture::read_frame(gpu, physical, self.delivery_extent, mode)
    }

    pub fn run_frame(
        &mut self,
        gpu: &RenderContext,
        input: &FrameInput,
        wrap_times: &WrapTimes,
    ) -> anyhow::Result<Option<PublishedSlot>> {
        let extent = input.extent;

        if extent[0] == 0 || extent[1] == 0 {
            return Ok(None);
        }

        if extent != self.delivery_extent {
            gpu.resources.flight(gpu.graphics_flight_id).wait_idle()?;

            destroy_storage_images(gpu, &self.storage_ids);

            let mut batch = gpu.resources.create_deferred_batch();
            for id in &self.physical {
                batch.destroy_image(*id);
            }
            batch.enqueue();

            self.physical = allocate_ring(gpu, extent)?;
            self.delivery_extent = extent;
            self.storage_ids = slot_storage_ids(gpu, &self.physical)?;
        }

        let (changed, generation) = self.core.begin_frame(gpu, input, extent)?;

        self.version = next_version(self.version, changed, generation, self.generation);
        self.generation = generation;

        let Some(slot) = gated_slot(wrap_times) else {
            return Ok(None);
        };

        self.core.region.target = RenderTarget::Delivery {
            image: self.storage_ids[slot],
            extent: [extent[0], extent[1], 1],
        };

        let mut map = ResourceMap::new(&self.core.task_graph)?;

        for (index, virtual_slot) in self.virtual_slots.iter().enumerate() {
            map.insert(*virtual_slot, self.physical[index])?;
        }

        unsafe {
            self.core
                .task_graph
                .execute(map, &self.core.region, move || {})?;
        }

        Ok(Some(PublishedSlot {
            slot,
            extent,
            version: self.version,
            generation,
        }))
    }
}
