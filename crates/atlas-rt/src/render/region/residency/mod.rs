use std::sync::Arc;

use anyhow::Context;
use glam::IVec3;
use vulkano::{
    DeviceSize, Packed24_8,
    acceleration_structure::{
        AabbPositions, AccelerationStructure, AccelerationStructureBuildGeometryInfo,
        AccelerationStructureBuildRangeInfo, AccelerationStructureBuildType,
        AccelerationStructureCreateInfo, AccelerationStructureGeometry,
        AccelerationStructureGeometryAabbsData, AccelerationStructureGeometryData,
        AccelerationStructureGeometryInstancesData, AccelerationStructureInstance,
        AccelerationStructureType, BuildAccelerationStructureFlags, BuildAccelerationStructureMode,
    },
    buffer::{Buffer, BufferContents, BufferCreateInfo, BufferUsage, Subbuffer},
    device::Device,
    memory::allocator::{AllocationCreateInfo, DeviceLayout, MemoryAllocator, MemoryTypeFilter},
    sync::{AccessFlags, PipelineStages},
};
use vulkano_taskgraph::{
    Id, TaskContext,
    command_buffer::{DependencyInfo, MemoryBarrier, RecordingCommandBuffer},
    descriptor_set::{AccelerationStructureId, BindlessContext, StorageBufferId},
    resource::{AccessTypes, HostAccessType},
};

use crate::{
    render::{
        context::RenderContext,
        pipeline::{default_scene, production_raygen},
        region::pack::{REGION_COUNT, RegionData},
    },
    world::grid::{REGION_LENGTH, region_id, region_index_from_id},
};

struct ResidentRegion {
    pool_buffer_id: Id<Buffer>,
    pool_capacity: u64,
    aabb_buffer_id: Id<Buffer>,
    aabb_capacity: u32,
    blas: Arc<AccelerationStructure>,
    blas_storage_size: u64,
}

#[derive(Clone, Copy)]
pub struct RegionBindingsIds {
    pub camera_buffer: Id<Buffer>,
    pub scene_buffer: Id<Buffer>,
    pub region_table_storage: StorageBufferId,
    pub camera_storage: StorageBufferId,
    pub scene_storage: StorageBufferId,
    pub palette_storage: StorageBufferId,
    pub acceleration_structure: AccelerationStructureId,
    pub aabb_table_storage: StorageBufferId,
    pub instance_buffer: Id<Buffer>,
}

pub struct RegionStore {
    pub bindings: RegionBindingsIds,
    palette_buffer_id: Id<Buffer>,
    pub(crate) region_table_buffer_id: Id<Buffer>,
    pub(crate) aabb_table_buffer_id: Id<Buffer>,
    pub(crate) tlas: Arc<AccelerationStructure>,
    regions: Vec<Option<ResidentRegion>>,
    free: FreeLists,
    pending_free: FreeLists,
    dummy_blas: Arc<AccelerationStructure>,
}

impl RegionStore {
    pub fn new_empty(gpu: &RenderContext) -> anyhow::Result<Self> {
        let camera = create_storage_buffer::<production_raygen::Camera>(gpu)?;
        let scene = create_storage_buffer::<production_raygen::Scene>(gpu)?;
        let palette = create_storage_buffer::<production_raygen::Palette>(gpu)?;
        let region_table = create_storage_buffer::<production_raygen::RegionTable>(gpu)?;
        let aabb_table = create_storage_buffer::<production_raygen::AabbTable>(gpu)?;
        let layout =
            DeviceLayout::new_unsized::<[AccelerationStructureInstance]>(REGION_COUNT as u64)
                .context("device layout for the instance buffer is invalid")?;
        let instance = create_buffer(
            gpu,
            BufferUsage::SHADER_DEVICE_ADDRESS
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            layout,
        )?;
        let instance_buffer = Subbuffer::new(gpu.resources.buffer(instance).buffer().clone())
            .cast_aligned::<AccelerationStructureInstance>();
        let (tlas, _) = create_acceleration_storage(
            AccelerationStructureType::TopLevel,
            &instance_geometries(&instance_buffer)?,
            REGION_COUNT as u32,
            &gpu.memory_allocator,
            &gpu.device,
        )?;
        let dummy_blas = create_dummy_blas(gpu)?;

        write_host_buffers(gpu, &[palette, scene], |tcx| {
            *tcx.write_buffer::<production_raygen::Palette>(palette, ..) =
                production_raygen::Palette {
                    colors: [[0.0; 4]; 256],
                };
            *tcx.write_buffer::<production_raygen::Scene>(scene, ..) = default_scene();
        })?;

        let bcx = gpu
            .resources
            .bindless_context()
            .context("bindless context not found")?;
        let region_table_storage =
            bindless_storage_buffer::<production_raygen::RegionTable>(bcx, region_table)?;
        let camera_storage = bindless_storage_buffer::<production_raygen::Camera>(bcx, camera)?;
        let palette_storage = bindless_storage_buffer::<production_raygen::Palette>(bcx, palette)?;
        let scene_storage = bindless_storage_buffer::<production_raygen::Scene>(bcx, scene)?;
        let acceleration_structure = bcx.global_set().add_acceleration_structure(tlas.clone());
        let aabb_table_storage =
            bindless_storage_buffer::<production_raygen::AabbTable>(bcx, aabb_table)?;
        let bindings = RegionBindingsIds {
            camera_buffer: camera,
            scene_buffer: scene,
            region_table_storage,
            camera_storage,
            scene_storage,
            palette_storage,
            acceleration_structure,
            aabb_table_storage,
            instance_buffer: instance,
        };

        let store = Self {
            bindings,
            palette_buffer_id: palette,
            region_table_buffer_id: region_table,
            aabb_table_buffer_id: aabb_table,
            tlas,
            regions: (0..REGION_COUNT).map(|_| None).collect(),
            free: FreeLists::default(),
            pending_free: FreeLists::default(),
            dummy_blas,
        };

        let mut plan = RebuildPlan::default();
        store.plan_tlas_build(gpu, &mut plan)?;
        plan.aabb_table = Some([0; REGION_COUNT]);
        execute(gpu, &store, plan)?;

        Ok(store)
    }

    pub fn upload_palette(
        &self,
        gpu: &RenderContext,
        colors: [[f32; 4]; 256],
    ) -> anyhow::Result<()> {
        write_host_buffers(gpu, &[self.palette_buffer_id], |tcx| {
            *tcx.write_buffer::<production_raygen::Palette>(self.palette_buffer_id, ..) =
                production_raygen::Palette { colors };
        })
    }
}

fn instance_with_reference(
    id: u32,
    acceleration_structure_reference: u64,
) -> AccelerationStructureInstance {
    let origin = (region_index_from_id(id) * REGION_LENGTH.cast_signed())
        .as_vec3()
        .to_array();

    AccelerationStructureInstance {
        transform: [
            [1.0, 0.0, 0.0, origin[0]],
            [0.0, 1.0, 0.0, origin[1]],
            [0.0, 0.0, 1.0, origin[2]],
        ],
        instance_custom_index_and_mask: Packed24_8::new(id, 0xFF),
        acceleration_structure_reference,
        ..AccelerationStructureInstance::default()
    }
}

fn create_storage_buffer<T: BufferContents>(gpu: &RenderContext) -> anyhow::Result<Id<Buffer>> {
    create_buffer(
        gpu,
        BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
        DeviceLayout::new_sized::<T>(),
    )
}

fn write_host_buffers(
    gpu: &RenderContext,
    buffers: &[Id<Buffer>],
    write: impl FnOnce(&mut TaskContext<'_>),
) -> anyhow::Result<()> {
    let accesses: Vec<_> = buffers
        .iter()
        .map(|&buffer| (buffer, HostAccessType::Write))
        .collect();

    unsafe {
        vulkano_taskgraph::execute(
            &gpu.graphics_queue,
            &gpu.resources,
            gpu.graphics_flight_id,
            |_cbf, tcx| {
                write(tcx);
                Ok(())
            },
            accesses,
            [],
            [],
        )
    }?;

    gpu.resources.flight(gpu.graphics_flight_id).wait_idle()?;

    Ok(())
}

fn bindless_storage_buffer<T>(
    bcx: &BindlessContext,
    buffer_id: Id<Buffer>,
) -> anyhow::Result<StorageBufferId> {
    let size = size_of::<T>() as DeviceSize;

    Ok(bcx
        .global_set()
        .create_storage_buffer(buffer_id, 0, Some(size))?)
}

pub(crate) fn pipeline_barrier(
    cbf: &mut RecordingCommandBuffer<'_>,
    src_access: AccessFlags,
    dst_access: AccessFlags,
    src_stages: PipelineStages,
    dst_stages: PipelineStages,
) {
    unsafe {
        cbf.pipeline_barrier(&DependencyInfo {
            memory_barriers: &[MemoryBarrier {
                src_access,
                dst_access,
                src_stages,
                dst_stages,
                ..MemoryBarrier::default()
            }],
            ..DependencyInfo::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::grid::region_id;

    #[test]
    fn region_ids_fit_12bit_budget_at_full_lattice() {
        let mut seen = std::collections::HashSet::new();

        for x in -8..8 {
            for y in -8..8 {
                for z in -8..8 {
                    let id = region_id(IVec3::new(x, y, z));
                    assert!(id < (1 << 12) as u32, "region id {id} exceeds 12 bits");
                    assert!(seen.insert(id), "region id {id} collides");
                }
            }
        }

        assert_eq!(seen.len(), REGION_COUNT);
    }

    #[test]
    fn static_instance_data_is_lattice_static() {
        for index in [
            IVec3::new(0, 0, 0),
            IVec3::new(1, 0, 0),
            IVec3::new(-1, 2, 3),
            IVec3::new(7, -8, 0),
        ] {
            let id = region_id(index);
            let instance = instance_with_reference(id, 0);
            let region_length = REGION_LENGTH.cast_signed();
            let origin = IVec3::new(
                index.x * region_length,
                index.y * region_length,
                index.z * region_length,
            )
            .as_vec3()
            .to_array();
            assert_eq!(instance.transform[0], [1.0, 0.0, 0.0, origin[0]]);
            assert_eq!(instance.transform[1], [0.0, 1.0, 0.0, origin[1]]);
            assert_eq!(instance.transform[2], [0.0, 0.0, 1.0, origin[2]]);
            assert_eq!(instance.instance_custom_index_and_mask.low_24(), id);
            assert_eq!(instance.instance_custom_index_and_mask.high_8(), 0xFF);
            assert_eq!(instance.acceleration_structure_reference, 0);
        }
    }
}

impl RegionStore {
    pub(super) fn plan_tlas_build(
        &self,
        gpu: &RenderContext,
        plan: &mut RebuildPlan,
    ) -> anyhow::Result<()> {
        let instance_count = self.regions.iter().flatten().count().max(1) as u32;
        let instance_buffer = Subbuffer::new(
            gpu.resources
                .buffer(self.bindings.instance_buffer)
                .buffer()
                .clone(),
        )
        .cast_aligned::<AccelerationStructureInstance>();

        let sizes = acceleration_structure_build_sizes(
            &gpu.device,
            &instance_geometries(&instance_buffer)?,
            AccelerationStructureType::TopLevel,
            instance_count,
        );

        plan.tlas = Some(TlasBuild {
            scratch: allocate_scratch(gpu, sizes.build_scratch_size)?,
            instances: {
                let mut prefix: Vec<_> = self
                    .regions
                    .iter()
                    .enumerate()
                    .filter_map(|(id, region)| {
                        let region = region.as_ref()?;
                        Some(instance_with_reference(
                            id as u32,
                            region.blas.device_address().into(),
                        ))
                    })
                    .collect();
                if prefix.is_empty() {
                    prefix.push(AccelerationStructureInstance {
                        instance_custom_index_and_mask: Packed24_8::new(0, 0x00),
                        acceleration_structure_reference: self.dummy_blas.device_address().into(),
                        ..AccelerationStructureInstance::default()
                    });
                }
                prefix
            },
        });

        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        reason = "Region allocation and table effects stay in one pass, with mirrored region cases"
    )]
    pub(crate) fn rebuild(
        &mut self,
        gpu: &RenderContext,
        packs: Vec<(IVec3, Option<RegionData>)>,
    ) -> anyhow::Result<bool> {
        let mut plan = RebuildPlan::default();
        let mut changed = false;
        let mut table_changed = false;
        let mut tlas_dirty = false;
        let mut aabb_table_changed = false;

        for (region_index, pack) in packs {
            let id = region_id(region_index);

            match (self.regions[id as usize].is_some(), pack) {
                (false, None) => {}
                (true, None) => {
                    changed = true;
                    table_changed = true;
                    aabb_table_changed = true;
                    tlas_dirty = true;

                    let region = self.regions[id as usize]
                        .take()
                        .context(format!("region {id} is not resident"))?;
                    self.pending_free.pools.push(PoolAllocation {
                        buffer_id: region.pool_buffer_id,
                        capacity: region.pool_capacity,
                    });
                    self.pending_free.blas.push(BlasAllocation {
                        aabb_buffer_id: region.aabb_buffer_id,
                        aabb_capacity: region.aabb_capacity,
                        as_storage: Some((region.blas, region.blas_storage_size)),
                    });
                }
                (_, Some(pack)) => {
                    let (pool_grows, blas_grows) =
                        self.regions[id as usize]
                            .as_ref()
                            .map_or((true, true), |region| {
                                (
                                    region.pool_capacity < pack.blocks.len() as u64,
                                    region.aabb_capacity < pack.aabbs.len() as u32,
                                )
                            });

                    changed = true;
                    tlas_dirty = true;
                    table_changed |= pool_grows;
                    aabb_table_changed |= blas_grows;

                    let pool_bytes = pack.blocks.len() as u64;
                    let aabbs = pack.aabbs.len() as u32;
                    let pool = pool_grows
                        .then(|| allocate_pool(gpu, &mut self.free, pool_bytes))
                        .transpose()?;
                    let blas = if blas_grows {
                        let alloc = allocate_blas(gpu, &mut self.free, aabbs)?;
                        let aabb_buffer = Subbuffer::new(
                            gpu.resources.buffer(alloc.aabb_buffer_id).buffer().clone(),
                        )
                        .cast_aligned::<AabbPositions>();
                        let (blas, blas_storage_size) = match &alloc.as_storage {
                            Some((blas, storage_size)) => (blas.clone(), *storage_size),
                            None => create_blas_aabbs_storage(
                                &aabb_buffer,
                                aabbs,
                                &gpu.memory_allocator,
                                &gpu.device,
                            )?,
                        };
                        Some((alloc, blas, blas_storage_size))
                    } else {
                        None
                    };
                    if let Some(region) = self.regions[id as usize].as_mut() {
                        if let Some(pool) = &pool {
                            self.pending_free.pools.push(PoolAllocation {
                                buffer_id: region.pool_buffer_id,
                                capacity: region.pool_capacity,
                            });
                            region.pool_buffer_id = pool.buffer_id;
                            region.pool_capacity = pool.capacity;
                        }
                        if let Some((alloc, blas, blas_storage_size)) = &blas {
                            self.pending_free.blas.push(BlasAllocation {
                                aabb_buffer_id: region.aabb_buffer_id,
                                aabb_capacity: region.aabb_capacity,
                                as_storage: Some((region.blas.clone(), region.blas_storage_size)),
                            });
                            region.aabb_buffer_id = alloc.aabb_buffer_id;
                            region.aabb_capacity = alloc.aabb_capacity;
                            region.blas = blas.clone();
                            region.blas_storage_size = *blas_storage_size;
                        }
                    } else {
                        let pool = pool.as_ref().context("entering a region requires a pool")?;
                        let (alloc, blas, blas_storage_size) =
                            blas.as_ref().context("entering a region requires a BLAS")?;
                        self.regions[id as usize] = Some(ResidentRegion {
                            pool_buffer_id: pool.buffer_id,
                            pool_capacity: pool.capacity,
                            aabb_buffer_id: alloc.aabb_buffer_id,
                            aabb_capacity: alloc.aabb_capacity,
                            blas: blas.clone(),
                            blas_storage_size: *blas_storage_size,
                        });
                    }
                    let region = self.regions[id as usize]
                        .as_ref()
                        .context(format!("region {id} is not resident"))?;
                    let pool_id = pool
                        .as_ref()
                        .map_or(region.pool_buffer_id, |pool| pool.buffer_id);
                    let (aabb_id, blas) = match blas {
                        Some((alloc, blas, _)) => (alloc.aabb_buffer_id, blas),
                        None => (region.aabb_buffer_id, region.blas.clone()),
                    };
                    let aabb_buffer =
                        Subbuffer::new(gpu.resources.buffer(aabb_id).buffer().clone())
                            .cast_aligned::<AabbPositions>();
                    let sizes = acceleration_structure_build_sizes(
                        &gpu.device,
                        &aabb_geometries(&aabb_buffer)?,
                        AccelerationStructureType::BottomLevel,
                        aabbs,
                    );
                    plan.builds.push(RegionBuild {
                        pool_buffer_id: pool_id,
                        pool_bytes: pack.blocks,
                        aabb_buffer_id: aabb_id,
                        aabbs: pack.aabbs,
                        blas,
                        scratch: allocate_scratch(gpu, sizes.build_scratch_size)?,
                    });
                }
            }
        }

        if table_changed {
            plan.table = Some(self.table_addresses(gpu, |region| region.pool_buffer_id));
        }

        if tlas_dirty {
            self.plan_tlas_build(gpu, &mut plan)?;
        }

        if aabb_table_changed {
            plan.aabb_table = Some(self.table_addresses(gpu, |region| region.aabb_buffer_id));
        }

        if !changed {
            return Ok(changed);
        }

        execute(gpu, self, plan)?;
        self.free.pools.append(&mut self.pending_free.pools);
        self.free.blas.append(&mut self.pending_free.blas);

        Ok(changed)
    }

    fn table_addresses(
        &self,
        gpu: &RenderContext,
        buffer_id: impl Fn(&ResidentRegion) -> Id<Buffer>,
    ) -> [u64; REGION_COUNT] {
        std::array::from_fn(|id| {
            self.regions[id].as_ref().map_or(0, |region| {
                gpu.resources
                    .buffer(buffer_id(region))
                    .buffer()
                    .device_address()
                    .get()
            })
        })
    }
}

#[cfg(test)]
mod apply_tests {
    use super::*;

    #[test]
    fn instance_data_rewrites_references() {
        let prefix: Vec<_> = [2, 5, 9]
            .into_iter()
            .map(|id| instance_with_reference(id, u64::from(id) * 10))
            .collect();

        assert_eq!(
            prefix
                .iter()
                .map(|instance| instance.instance_custom_index_and_mask.low_24())
                .collect::<Vec<_>>(),
            [2, 5, 9]
        );
        assert_eq!(
            prefix
                .iter()
                .map(|instance| instance.acceleration_structure_reference)
                .collect::<Vec<_>>(),
            [20, 50, 90]
        );
    }
}

pub struct PoolAllocation {
    pub(crate) buffer_id: Id<Buffer>,
    pub(crate) capacity: u64,
}

pub struct BlasAllocation {
    pub(crate) aabb_buffer_id: Id<Buffer>,
    pub(crate) aabb_capacity: u32,
    pub(crate) as_storage: Option<(Arc<AccelerationStructure>, u64)>,
}

#[derive(Default)]
pub struct FreeLists {
    pub(crate) pools: Vec<PoolAllocation>,
    pub(crate) blas: Vec<BlasAllocation>,
}

fn take_best_fit<T>(entries: &mut Vec<T>, needed: u64, capacity: impl Fn(&T) -> u64) -> Option<T> {
    let best = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| capacity(entry) >= needed)
        .min_by_key(|(_, entry)| capacity(entry))
        .map(|(index, _)| index)?;

    Some(entries.swap_remove(best))
}

fn create_buffer(
    gpu: &RenderContext,
    usage: BufferUsage,
    layout: DeviceLayout,
) -> anyhow::Result<Id<Buffer>> {
    Ok(gpu.resources.create_buffer(
        &BufferCreateInfo {
            usage,
            ..BufferCreateInfo::default()
        },
        &AllocationCreateInfo {
            memory_type_filter: MemoryTypeFilter::PREFER_DEVICE
                | MemoryTypeFilter::HOST_SEQUENTIAL_WRITE,
            ..AllocationCreateInfo::default()
        },
        layout,
    )?)
}

pub fn allocate_pool(
    gpu: &RenderContext,
    free: &mut FreeLists,
    needed: u64,
) -> anyhow::Result<PoolAllocation> {
    if let Some(freed) = take_best_fit(&mut free.pools, needed, |f| f.capacity) {
        Ok(freed)
    } else {
        let buffer_id = create_buffer(
            gpu,
            BufferUsage::SHADER_DEVICE_ADDRESS | BufferUsage::STORAGE_BUFFER,
            DeviceLayout::new_unsized::<[u8]>(needed)
                .context(format!("device layout for {needed} bytes is invalid"))?,
        )?;

        Ok(PoolAllocation {
            buffer_id,
            capacity: needed,
        })
    }
}

pub fn allocate_blas(
    gpu: &RenderContext,
    free: &mut FreeLists,
    aabb_count: u32,
) -> anyhow::Result<BlasAllocation> {
    if let Some(freed) = take_best_fit(&mut free.blas, u64::from(aabb_count), |f| {
        u64::from(f.aabb_capacity)
    }) {
        Ok(freed)
    } else {
        let aabb_buffer_id = create_buffer(
            gpu,
            BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
                | BufferUsage::SHADER_DEVICE_ADDRESS
                | BufferUsage::STORAGE_BUFFER,
            DeviceLayout::new_unsized::<[AabbPositions]>(u64::from(aabb_count))
                .context(format!("device layout for {aabb_count} AABBs is invalid"))?,
        )?;

        Ok(BlasAllocation {
            aabb_buffer_id,
            aabb_capacity: aabb_count,
            as_storage: None,
        })
    }
}

#[cfg(test)]
mod alloc_tests {
    use super::*;

    #[test]
    fn free_list_best_fit() {
        let mut entries = vec![
            PoolAllocation {
                buffer_id: Id::INVALID,
                capacity: 64,
            },
            PoolAllocation {
                buffer_id: Id::INVALID,
                capacity: 256,
            },
            PoolAllocation {
                buffer_id: Id::INVALID,
                capacity: 128,
            },
        ];

        let taken = take_best_fit(&mut entries, 100, |f| f.capacity).unwrap();
        assert_eq!(taken.capacity, 128);
        assert_eq!(entries.len(), 2);

        let none = take_best_fit(&mut entries, 1024, |f| f.capacity);
        assert!(none.is_none());
    }

    #[test]
    fn pending_frees_release_into_reusable_lists() {
        let mut pending = FreeLists::default();
        pending.pools.push(PoolAllocation {
            buffer_id: Id::INVALID,
            capacity: 64,
        });

        let mut free = FreeLists::default();
        assert!(take_best_fit(&mut free.pools, 64, |f| f.capacity).is_none());

        free.pools.append(&mut pending.pools);
        let taken = take_best_fit(&mut free.pools, 64, |f| f.capacity).unwrap();
        assert_eq!(taken.capacity, 64);
        assert!(pending.pools.is_empty());
    }
}

pub struct RegionBuild {
    pub pool_buffer_id: Id<Buffer>,
    pub pool_bytes: Vec<u8>,
    pub aabb_buffer_id: Id<Buffer>,
    pub aabbs: Vec<AabbPositions>,
    pub blas: Arc<AccelerationStructure>,
    pub scratch: Arc<Buffer>,
}

pub struct TlasBuild {
    pub scratch: Arc<Buffer>,
    pub instances: Vec<AccelerationStructureInstance>,
}

#[derive(Default)]
pub struct RebuildPlan {
    pub builds: Vec<RegionBuild>,
    pub table: Option<[u64; REGION_COUNT]>,
    pub aabb_table: Option<[u64; REGION_COUNT]>,
    pub tlas: Option<TlasBuild>,
}

fn write_slice<T>(tcx: &mut TaskContext<'_>, buffer_id: Id<Buffer>, values: &[T])
where
    T: Copy,
    [T]: BufferContents,
{
    let bytes = values.len() as DeviceSize * size_of::<T>() as DeviceSize;
    tcx.write_buffer::<[T]>(buffer_id, 0..bytes)
        .copy_from_slice(values);
}

pub fn execute(gpu: &RenderContext, store: &RegionStore, plan: RebuildPlan) -> anyhow::Result<()> {
    let host = HostAccessType::Write;
    let read = AccessTypes::ACCELERATION_STRUCTURE_BUILD_ACCELERATION_STRUCTURE_READ;
    let write = AccessTypes::ACCELERATION_STRUCTURE_BUILD_ACCELERATION_STRUCTURE_WRITE;
    let mut host_accesses = Vec::new();
    for build in &plan.builds {
        host_accesses.push((build.pool_buffer_id, host));
        host_accesses.push((build.aabb_buffer_id, host));
    }
    host_accesses.extend(plan.table.map(|_| (store.region_table_buffer_id, host)));
    host_accesses.extend(plan.aabb_table.map(|_| (store.aabb_table_buffer_id, host)));
    host_accesses.extend(
        plan.tlas
            .as_ref()
            .map(|_| (store.bindings.instance_buffer, host)),
    );
    let mut buffer_accesses: Vec<_> = plan
        .builds
        .iter()
        .map(|build| (build.aabb_buffer_id, read))
        .collect();
    buffer_accesses.extend(
        plan.tlas
            .as_ref()
            .map(|_| (store.bindings.instance_buffer, write)),
    );

    unsafe {
        vulkano_taskgraph::execute(
            &gpu.graphics_queue,
            &gpu.resources,
            gpu.graphics_flight_id,
            |cbf, tcx| {
                for build in &plan.builds {
                    write_slice(tcx, build.pool_buffer_id, &build.pool_bytes);
                    write_slice(tcx, build.aabb_buffer_id, &build.aabbs);
                }

                if let Some(table) = &plan.table {
                    write_slice(tcx, store.region_table_buffer_id, table);
                }

                if let Some(table) = &plan.aabb_table {
                    write_slice(tcx, store.aabb_table_buffer_id, table);
                }

                if let Some(tlas) = &plan.tlas {
                    write_slice(tcx, store.bindings.instance_buffer, &tlas.instances);
                }

                for build in &plan.builds {
                    let aabb_buffer =
                        Subbuffer::new(tcx.buffer(build.aabb_buffer_id).buffer().clone())
                            .cast_aligned::<AabbPositions>();

                    if let Ok(geometries) = aabb_geometries(&aabb_buffer) {
                        record_acceleration_build(
                            cbf,
                            AccelerationStructureType::BottomLevel,
                            &geometries,
                            build.aabbs.len() as u32,
                            &build.blas,
                            &build.scratch,
                        );
                    }
                }

                if let Some(tlas) = &plan.tlas {
                    let instance_buffer =
                        Subbuffer::new(tcx.buffer(store.bindings.instance_buffer).buffer().clone())
                            .cast_aligned::<AccelerationStructureInstance>();

                    if let Ok(geometries) = instance_geometries(&instance_buffer) {
                        record_acceleration_build(
                            cbf,
                            AccelerationStructureType::TopLevel,
                            &geometries,
                            tlas.instances.len() as u32,
                            &store.tlas,
                            &tlas.scratch,
                        );
                    }
                }

                Ok(())
            },
            host_accesses,
            buffer_accesses,
            [],
        )
    }?;

    Ok(())
}

#[cfg(test)]
mod rebuild_tests {
    use super::*;

    #[test]
    fn empty_plan_means_no_rebuild_work() {
        let plan = RebuildPlan::default();

        assert!(plan.builds.is_empty());
        assert!(plan.table.is_none());
        assert!(plan.aabb_table.is_none());
        assert!(plan.tlas.is_none());
    }
}

pub type BuildGeometries = Vec<AccelerationStructureGeometry<'static>>;

#[must_use]
#[allow(clippy::wildcard_enum_match_arm)]
pub fn build_flags(ty: AccelerationStructureType) -> BuildAccelerationStructureFlags {
    match ty {
        AccelerationStructureType::TopLevel => {
            BuildAccelerationStructureFlags::PREFER_FAST_TRACE
                | BuildAccelerationStructureFlags::ALLOW_UPDATE
        }
        AccelerationStructureType::BottomLevel => {
            BuildAccelerationStructureFlags::PREFER_FAST_TRACE
        }
        _ => BuildAccelerationStructureFlags::PREFER_FAST_TRACE,
    }
}

fn acceleration_build_info<'a>(
    ty: AccelerationStructureType,
    geometries: &'a [AccelerationStructureGeometry<'static>],
) -> AccelerationStructureBuildGeometryInfo<'a> {
    AccelerationStructureBuildGeometryInfo {
        ty,
        mode: BuildAccelerationStructureMode::Build,
        flags: build_flags(ty),
        geometries,
        ..AccelerationStructureBuildGeometryInfo::new()
    }
}

pub fn create_dummy_blas(gpu: &RenderContext) -> anyhow::Result<Arc<AccelerationStructure>> {
    let mut free = FreeLists::default();
    let alloc = allocate_blas(gpu, &mut free, 1)?;
    let aabb = AabbPositions {
        min: [1.0e9; 3],
        max: [1.0e9 + 1.0; 3],
    };
    write_host_buffers(gpu, &[alloc.aabb_buffer_id], |tcx| {
        write_slice(tcx, alloc.aabb_buffer_id, &[aabb]);
    })?;
    let aabb_buffer = Subbuffer::new(gpu.resources.buffer(alloc.aabb_buffer_id).buffer().clone())
        .cast_aligned::<AabbPositions>();
    let (blas, _) = create_blas_aabbs_storage(&aabb_buffer, 1, &gpu.memory_allocator, &gpu.device)?;
    let geometries = aabb_geometries(&aabb_buffer)?;
    let sizes = acceleration_structure_build_sizes(
        &gpu.device,
        &geometries,
        AccelerationStructureType::BottomLevel,
        1,
    );
    let scratch_buffer = allocate_scratch(gpu, sizes.build_scratch_size)?;

    unsafe {
        vulkano_taskgraph::execute(
            &gpu.graphics_queue,
            &gpu.resources,
            gpu.graphics_flight_id,
            |cbf, _tcx| {
                record_acceleration_build(
                    cbf,
                    AccelerationStructureType::BottomLevel,
                    &geometries,
                    1,
                    &blas,
                    &scratch_buffer,
                );

                Result::<(), _>::Ok(())
            },
            [],
            [],
            [],
        )
    }?;

    gpu.resources.flight(gpu.graphics_flight_id).wait_idle()?;

    Ok(blas)
}

pub fn record_acceleration_build(
    cbf: &mut RecordingCommandBuffer<'_>,
    ty: AccelerationStructureType,
    geometries: &BuildGeometries,
    primitive_count: u32,
    dst: &Arc<AccelerationStructure>,
    scratch: &Arc<Buffer>,
) {
    let mut geometry_info = acceleration_build_info(ty, geometries);
    geometry_info.dst_acceleration_structure = Some(dst);
    geometry_info.scratch_data = scratch.device_address().get();

    pipeline_barrier(
        cbf,
        AccessFlags::TRANSFER_WRITE
            | AccessFlags::SHADER_WRITE
            | AccessFlags::HOST_WRITE
            | AccessFlags::ACCELERATION_STRUCTURE_WRITE,
        AccessFlags::ACCELERATION_STRUCTURE_WRITE | AccessFlags::ACCELERATION_STRUCTURE_READ,
        PipelineStages::ALL_TRANSFER
            | PipelineStages::COMPUTE_SHADER
            | PipelineStages::HOST
            | PipelineStages::ACCELERATION_STRUCTURE_BUILD,
        PipelineStages::ACCELERATION_STRUCTURE_BUILD,
    );

    unsafe {
        cbf.as_raw().build_acceleration_structure(
            &geometry_info,
            &[AccelerationStructureBuildRangeInfo {
                primitive_count,
                ..AccelerationStructureBuildRangeInfo::default()
            }],
        );
    }

    pipeline_barrier(
        cbf,
        AccessFlags::ACCELERATION_STRUCTURE_WRITE,
        AccessFlags::ACCELERATION_STRUCTURE_READ | AccessFlags::SHADER_READ,
        PipelineStages::ACCELERATION_STRUCTURE_BUILD,
        PipelineStages::ACCELERATION_STRUCTURE_BUILD | PipelineStages::RAY_TRACING_SHADER,
    );
}

pub fn acceleration_structure_build_sizes(
    device: &Arc<Device>,
    geometries: &[AccelerationStructureGeometry<'static>],
    ty: AccelerationStructureType,
    primitive_count: u32,
) -> vulkano::acceleration_structure::AccelerationStructureBuildSizesInfo {
    let as_build_geometry_info = acceleration_build_info(ty, geometries);

    device.acceleration_structure_build_sizes(
        AccelerationStructureBuildType::Device,
        &as_build_geometry_info,
        &[primitive_count],
    )
}

pub fn create_acceleration_storage(
    ty: AccelerationStructureType,
    geometries: &BuildGeometries,
    primitive_count: u32,
    memory_allocator: &Arc<dyn MemoryAllocator>,
    device: &Arc<Device>,
) -> anyhow::Result<(Arc<AccelerationStructure>, u64)> {
    let sizes = acceleration_structure_build_sizes(device, geometries, ty, primitive_count);
    let as_buffer = Buffer::new_slice::<u8>(
        memory_allocator,
        &BufferCreateInfo {
            usage: BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::SHADER_DEVICE_ADDRESS,
            ..BufferCreateInfo::default()
        },
        &AllocationCreateInfo::default(),
        sizes.acceleration_structure_size,
    )?;
    let create_info = AccelerationStructureCreateInfo {
        size: sizes.acceleration_structure_size,
        ty,
        ..AccelerationStructureCreateInfo::new(as_buffer.buffer())
    };
    let acceleration = unsafe { AccelerationStructure::new(device, &create_info) }?;

    Ok((acceleration, sizes.acceleration_structure_size))
}

pub fn create_blas_aabbs_storage(
    aabb_buffer: &Subbuffer<[AabbPositions]>,
    primitive_count: u32,
    memory_allocator: &Arc<dyn MemoryAllocator>,
    device: &Arc<Device>,
) -> anyhow::Result<(Arc<AccelerationStructure>, u64)> {
    create_acceleration_storage(
        AccelerationStructureType::BottomLevel,
        &aabb_geometries(aabb_buffer)?,
        primitive_count,
        memory_allocator,
        device,
    )
}

pub fn aabb_geometries(
    aabb_buffer: &Subbuffer<[AabbPositions]>,
) -> anyhow::Result<BuildGeometries> {
    let aabb_data = AccelerationStructureGeometryAabbsData {
        data: aabb_buffer.device_address()?.get(),
        stride: size_of::<AabbPositions>().try_into()?,
        ..AccelerationStructureGeometryAabbsData::default()
    };

    Ok(vec![AccelerationStructureGeometry::new(
        AccelerationStructureGeometryData::Aabbs(aabb_data),
    )])
}

pub fn instance_geometries(
    instance_buffer: &Subbuffer<[AccelerationStructureInstance]>,
) -> anyhow::Result<BuildGeometries> {
    let instances_data = AccelerationStructureGeometryInstancesData {
        data: instance_buffer.device_address()?.get(),
        ..AccelerationStructureGeometryInstancesData::default()
    };

    Ok(vec![AccelerationStructureGeometry::new(
        AccelerationStructureGeometryData::Instances(instances_data),
    )])
}

pub fn allocate_scratch(gpu: &RenderContext, size: DeviceSize) -> anyhow::Result<Arc<Buffer>> {
    Ok(Buffer::new_slice::<u8>(
        &gpu.memory_allocator,
        &BufferCreateInfo {
            usage: BufferUsage::SHADER_DEVICE_ADDRESS | BufferUsage::STORAGE_BUFFER,
            ..BufferCreateInfo::default()
        },
        &AllocationCreateInfo::default(),
        size.max(1),
    )?
    .buffer()
    .clone())
}
