use anyhow::Context;
use glam::{Mat4, Vec4, camera::lh::proj::vulkan::perspective};
use std::sync::Arc;
use tracing::error;

use vulkano::{
    VulkanError,
    image::{Image, ImageFormatInfo, ImageLayout, ImageUsage, view::ImageView},
    pipeline::{
        PipelineShaderStageCreateInfo,
        ray_tracing::{
            RayTracingPipeline, RayTracingPipelineCreateInfo, RayTracingShaderGroupCreateInfo,
            ShaderBindingTable,
        },
    },
    swapchain::{PresentMode, Surface, SurfaceInfo, Swapchain, SwapchainCreateInfo},
    sync::{AccessFlags, PipelineStages},
};
use vulkano_taskgraph::{
    Id, QueueFamilyType, Task, TaskContext, TaskResult,
    command_buffer::RecordingCommandBuffer,
    descriptor_set::StorageImageId,
    graph::{CompileInfo, ExecutableTaskGraph, ExecuteError, ResourceMap, TaskGraph},
    resource::{AccessTypes, ImageLayoutType, Resources},
};
use winit::window::Window;

use crate::{
    render::{
        context::RenderContext,
        region::{
            queue::RendererInput,
            residency::{RegionBindingsIds, RegionStore, pipeline_barrier},
        },
    },
    world::{World, diff::snapshot::emit_snapshots},
};

mod overlay;

pub use overlay::Overlay;
use overlay::OverlayTask;

pub const DEFAULT_FOV: f32 = std::f32::consts::FRAC_PI_2;
pub const PROJ_NEAR: f32 = 0.01;
pub const PROJ_FAR: f32 = 10000.0;

pub(crate) fn render_camera(view: Mat4, fov: f32, extent: [u32; 2]) -> production_raygen::Camera {
    let aspect = extent[0] as f32 / extent[1] as f32;
    let fov = if fov > 0.0 { fov } else { DEFAULT_FOV };
    let proj = perspective(fov, aspect, PROJ_NEAR, PROJ_FAR);

    production_raygen::Camera {
        proj_inverse: proj.inverse().to_cols_array_2d(),
        view_inverse: view.inverse().to_cols_array_2d(),
    }
}

pub(crate) enum PassTarget<'a> {
    Swapchain(Id<Swapchain>),
    Delivery(&'a [Id<Image>]),
}

pub(crate) fn target_image(
    tcx: &TaskContext<'_>,
    target: &RenderTarget,
) -> Option<(StorageImageId, [u32; 3])> {
    match target {
        RenderTarget::Delivery { image, extent } => Some((*image, *extent)),
        RenderTarget::Swapchain { id, storage } => {
            let swapchain = tcx.swapchain(*id);
            let image_index = usize::try_from(swapchain.current_image_index()?).ok()?;
            let extent = swapchain.images().first()?.extent();

            Some((*storage.get(image_index)?, extent))
        }
    }
}

pub(crate) fn bindless_storage_image(
    resources: &Resources,
    image: &Arc<Image>,
) -> anyhow::Result<StorageImageId> {
    let view = ImageView::new_default(image)?;
    let bcx = resources
        .bindless_context()
        .context("bindless context not found")?;

    Ok(bcx
        .global_set()
        .add_storage_image(view, ImageLayout::General))
}

pub(crate) fn destroy_storage_images(gpu: &RenderContext, images: &[StorageImageId]) {
    let mut batch = gpu.resources.create_deferred_batch();

    for image in images {
        batch.destroy_storage_image(*image);
    }

    batch.enqueue();
}

pub(crate) struct RenderCore {
    pub task_graph: ExecutableTaskGraph<RegionRenderContext>,
    pub region: RegionRenderContext,
    pub store: RegionStore,
    pub input: RendererInput,
}

impl RenderCore {
    pub(crate) fn new(
        gpu: &RenderContext,
        store: RegionStore,
        input: RendererInput,
        mut graph: TaskGraph<RegionRenderContext>,
        target: PassTarget<'_>,
        initial_target: RenderTarget,
        scene: production_raygen::Scene,
    ) -> anyhow::Result<Self> {
        let rt_pass = RegionRenderTask::new(gpu, &store)?;
        let instance_buffer_id = store.bindings.instance_buffer;
        let mut rt_node = graph.create_task_node("Render", QueueFamilyType::Graphics, rt_pass);
        let read = AccessTypes::RAY_TRACING_SHADER_ACCELERATION_STRUCTURE_READ;
        let write = AccessTypes::RAY_TRACING_SHADER_STORAGE_WRITE;
        let layout = ImageLayoutType::General;

        rt_node.buffer_access(instance_buffer_id, read);

        let present = match &target {
            PassTarget::Swapchain(swapchain_id) => {
                rt_node.image_access(swapchain_id.current_image_id(), write, layout);

                true
            }
            PassTarget::Delivery(virtual_slots) => {
                for virtual_slot in *virtual_slots {
                    rt_node.image_access(*virtual_slot, write, layout);
                }

                false
            }
        };

        let rt_node = rt_node.build();

        if let PassTarget::Swapchain(swapchain_id) = &target {
            let task = OverlayTask::new(gpu)?;
            let mut overlay_node =
                graph.create_task_node("Overlay", QueueFamilyType::Graphics, task);
            overlay_node.image_access(
                swapchain_id.current_image_id(),
                AccessTypes::COMPUTE_SHADER_STORAGE_WRITE,
                ImageLayoutType::General,
            );
            let overlay_node = overlay_node.build();
            graph.add_edge(rt_node, overlay_node)?;
        }

        let task_graph = unsafe {
            graph.compile(&CompileInfo {
                queues: &[&gpu.graphics_queue],
                present_queue: present.then_some(&gpu.graphics_queue),
                flight_id: gpu.graphics_flight_id,
                ..CompileInfo::default()
            })
        }?;

        Ok(Self {
            task_graph,
            region: RegionRenderContext {
                camera: render_camera(Mat4::IDENTITY, DEFAULT_FOV, [1, 1]),
                scene,
                target: initial_target,
                delta_time: 0.0,
                mode: RenderMode::default(),
                overlay: None,
            },
            store,
            input,
        })
    }

    pub(crate) fn begin_frame(
        &mut self,
        gpu: &RenderContext,
        frame: &FrameInput,
        extent: [u32; 2],
    ) -> anyhow::Result<(bool, u64)> {
        gpu.resources.flight(gpu.graphics_flight_id).wait_idle()?;

        let report = self.store.rebuild(gpu, self.input.take_applied_packs()?)?;
        let generation = self.input.take_applied_generation();

        self.region.mode = frame.render_mode;
        self.region.delta_time = frame.delta_time;
        self.region.camera = render_camera(frame.view, frame.fov, extent);
        self.region.overlay = frame.overlay;

        Ok((report, generation))
    }
}

pub struct FrameInput {
    pub view: Mat4,
    pub extent: [u32; 2],
    pub fov: f32,
    pub resized: bool,
    pub render_mode: RenderMode,
    pub delta_time: f32,
    pub overlay: Option<Overlay>,
}

pub struct FramePipeline {
    window: Arc<Window>,
    swapchain_id: Id<Swapchain>,
    virtual_swapchain_id: Id<Swapchain>,
    swapchain_storage: Vec<StorageImageId>,
    recreate_swapchain: bool,
    core: RenderCore,
}

fn swapchain_storage_views(
    resources: &Resources,
    swapchain_id: Id<Swapchain>,
) -> anyhow::Result<Vec<StorageImageId>> {
    resources
        .swapchain(swapchain_id)
        .images()
        .iter()
        .map(|image| bindless_storage_image(resources, image))
        .collect()
}

impl FramePipeline {
    pub fn new(
        gpu: &RenderContext,
        window: Arc<Window>,
        palette: [Vec4; 256],
        ao_samples: u32,
        world: &World,
    ) -> anyhow::Result<Self> {
        let input = RendererInput::new()?;
        input.submit_batch(emit_snapshots(world)?)?;

        let mut store = RegionStore::new_empty(gpu)?;
        store.upload_palette(gpu, palette.map(|color| color.to_array()))?;
        input.wait_until_idle()?;
        let packs = input
            .packed_regions()?
            .into_iter()
            .map(|region| (region.region_index, Some(region)))
            .collect::<Vec<_>>();
        store.rebuild(gpu, packs)?;
        let surface = Surface::from_window(&gpu.instance, &window)?;
        let physical = gpu.device.physical_device();
        let surface_capabilities =
            physical.surface_capabilities(&surface, &SurfaceInfo::default())?;
        let (image_format, image_color_space) = physical
            .surface_formats(&surface, &SurfaceInfo::default())?
            .into_iter()
            .find(|(format, _)| {
                physical
                    .image_format_properties(&ImageFormatInfo {
                        format: *format,
                        usage: ImageUsage::STORAGE | ImageUsage::COLOR_ATTACHMENT,
                        ..ImageFormatInfo::default()
                    })
                    .is_ok_and(|i| i.is_some())
            })
            .context("no swapchain format supports storage and color attachment usage")?;
        let swapchain_id = gpu.resources.create_swapchain(
            &surface,
            &SwapchainCreateInfo {
                present_mode: PresentMode::Immediate,
                min_image_count: surface_capabilities.min_image_count.max(3),
                image_format,
                image_extent: window.inner_size().into(),
                image_usage: ImageUsage::STORAGE | ImageUsage::COLOR_ATTACHMENT,
                image_color_space,
                composite_alpha: surface_capabilities
                    .supported_composite_alpha
                    .into_iter()
                    .next()
                    .context("surface does not support composite alpha")?,
                ..SwapchainCreateInfo::default()
            },
        )?;

        let mut task_graph = TaskGraph::new(&gpu.resources);

        let virtual_swapchain_id = task_graph.add_swapchain(&SwapchainCreateInfo::default());

        let swapchain_storage = swapchain_storage_views(&gpu.resources, swapchain_id)?;

        let core = RenderCore::new(
            gpu,
            store,
            input,
            task_graph,
            PassTarget::Swapchain(virtual_swapchain_id),
            RenderTarget::Swapchain {
                id: virtual_swapchain_id,
                storage: swapchain_storage.clone(),
            },
            production_raygen::Scene {
                ao_samples,
                ..default_scene()
            },
        )?;

        Ok(Self {
            window,
            swapchain_id,
            virtual_swapchain_id,
            swapchain_storage,
            recreate_swapchain: false,
            core,
        })
    }

    pub const fn input(&self) -> &RendererInput {
        &self.core.input
    }

    pub fn run_frame(&mut self, gpu: &RenderContext, input: &FrameInput) -> anyhow::Result<()> {
        self.recreate_swapchain |= input.resized;

        let extent = input.extent;
        if extent[0] == 0 || extent[1] == 0 {
            return Ok(());
        }

        if self.recreate_swapchain {
            self.swapchain_id =
                gpu.resources
                    .recreate_swapchain(self.swapchain_id, |create_info| SwapchainCreateInfo {
                        image_extent: extent,
                        ..create_info.clone()
                    })?;
            destroy_storage_images(gpu, &self.swapchain_storage);
            self.swapchain_storage = swapchain_storage_views(&gpu.resources, self.swapchain_id)?;
            if let RenderTarget::Swapchain { storage, .. } = &mut self.core.region.target {
                storage.clone_from(&self.swapchain_storage);
            }
            self.recreate_swapchain = false;
        }

        let _ = self.core.begin_frame(gpu, input, extent)?;

        let mut map = ResourceMap::new(&self.core.task_graph)?;
        map.insert(self.virtual_swapchain_id, self.swapchain_id)?;

        let window = self.window.clone();

        let result = unsafe {
            self.core
                .task_graph
                .execute(map, &self.core.region, move || window.pre_present_notify())
        };

        if let Err(ExecuteError::Swapchain {
            error: VulkanError::OutOfDate,
            ..
        }) = result
        {
            self.recreate_swapchain = true;
            return Ok(());
        }

        result?;

        Ok(())
    }
}

macro_rules! shader_entry {
    ($gpu:expr, $module:ident, $name:literal) => {
        unsafe { $module::load(&$gpu.device)? }
            .entry_point("main")
            .context(concat!("main entry point not found for ", $name))?
    };
}

macro_rules! shader_modules {
    ($($name:ident, $ty:literal, $path:literal $(, $define:literal)?);* $(;)?) => {
        $(
            pub mod $name {
                vulkano_shaders::shader! {
                    root_path_env: "CARGO_MANIFEST_DIR",
                    ty: $ty,
                    path: $path,
                    $(define: [($define, "1")],)?
                    vulkan_version: "1.3"
                }
            }
        )*
    };
}

shader_modules! {
    production_raygen, "raygen", "shaders/production.rgen";
    intersect, "intersection", "shaders/voxel/intersect.rint";
    skip_transparent_intersect, "intersection", "shaders/voxel/intersect.rint", "SKIP_TRANSPARENT";
    miss, "miss", "shaders/miss.rmiss";
    closest_hit, "closesthit", "shaders/voxel/closest_hit.rchit";
    shadow_hit, "closesthit", "shaders/voxel/shadow_hit.rchit";
    hull_intersect, "intersection", "shaders/hull/intersect.rint";
}

#[cfg(debug_assertions)]
pub mod hull_closest_hit {
    vulkano_shaders::shader! {
        root_path_env: "CARGO_MANIFEST_DIR",
        ty: "closesthit",
        path: "shaders/hull/closest_hit.rchit",
        vulkan_version: "1.3"
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RenderMode {
    #[default]
    Voxel = 0,
    Hull = 1,
    Normal = 2,
    Plain = 3,
}

impl RenderMode {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Voxel => "voxel",
            Self::Hull => "hull",
            Self::Normal => "normal",
            Self::Plain => "plain",
        }
    }

    /// True when the host applies Composite (ACES, gamma and dither) to this
    /// mode's linear radiance. The diagnostic modes paint directly.
    pub const fn uses_composite(self) -> bool {
        matches!(self, Self::Voxel | Self::Plain)
    }
}

pub enum RenderTarget {
    Delivery {
        image: StorageImageId,
        extent: [u32; 3],
    },
    Swapchain {
        id: Id<Swapchain>,
        storage: Vec<StorageImageId>,
    },
}

pub struct RegionRenderContext {
    pub camera: production_raygen::Camera,
    pub scene: production_raygen::Scene,
    pub target: RenderTarget,
    pub delta_time: f32,
    pub mode: RenderMode,
    pub overlay: Option<Overlay>,
}

pub struct RegionRenderTask {
    bindings: RegionBindingsIds,
    shader_binding_table: ShaderBindingTable,
    pipeline: Arc<RayTracingPipeline>,
}

impl RegionRenderTask {
    pub fn new(gpu: &RenderContext, store: &RegionStore) -> anyhow::Result<Self> {
        let bcx = gpu
            .resources
            .bindless_context()
            .context("bindless context not found")?;

        let mut entries = vec![
            shader_entry!(gpu, production_raygen, "raygen shader"),
            shader_entry!(gpu, miss, "miss shader"),
            shader_entry!(gpu, intersect, "intersect shader"),
            shader_entry!(
                gpu,
                skip_transparent_intersect,
                "skip-transparent intersect shader"
            ),
            shader_entry!(gpu, closest_hit, "closest hit shader"),
            shader_entry!(gpu, shadow_hit, "shadow hit shader"),
        ];

        #[cfg(debug_assertions)]
        entries.extend([
            shader_entry!(gpu, hull_intersect, "hull intersection shader"),
            shader_entry!(gpu, hull_closest_hit, "hull closest hit shader"),
        ]);

        let stages: Vec<_> = entries
            .iter()
            .map(PipelineShaderStageCreateInfo::new)
            .collect();

        let procedural = |intersection_shader, closest_hit_shader| {
            RayTracingShaderGroupCreateInfo::ProceduralHit {
                closest_hit_shader: Some(closest_hit_shader),
                any_hit_shader: None,
                intersection_shader,
            }
        };

        let mut groups = vec![
            RayTracingShaderGroupCreateInfo::General { general_shader: 0 },
            RayTracingShaderGroupCreateInfo::General { general_shader: 1 },
            procedural(2, 4),
            procedural(3, 5),
            procedural(3, 4),
        ];

        #[cfg(debug_assertions)]
        groups.push(procedural(6, 7));

        let layout = bcx.pipeline_layout_from_stages(&stages)?;

        let pipeline = RayTracingPipeline::new(
            &gpu.device,
            None,
            &RayTracingPipelineCreateInfo {
                stages: &stages,
                groups: &groups,
                max_pipeline_ray_recursion_depth: 1,
                ..RayTracingPipelineCreateInfo::new(&layout)
            },
        )?;
        let shader_binding_table = ShaderBindingTable::new(&gpu.memory_allocator, &pipeline)?;

        Ok(Self {
            bindings: store.bindings,
            shader_binding_table,
            pipeline,
        })
    }
}

pub const DEFAULT_AO_SAMPLES: u32 = 4;

#[must_use]
pub const fn default_scene() -> production_raygen::Scene {
    production_raygen::Scene {
        sky_knots: [0.15, 0.6, 1.2, 0.0],
        ao_samples: DEFAULT_AO_SAMPLES,
        ao_radius: 8.0,
        ao_floor: 0.1,
    }
}

impl Task for RegionRenderTask {
    type World = RegionRenderContext;

    unsafe fn execute(
        &self,
        cbf: &mut RecordingCommandBuffer<'_>,
        tcx: &mut TaskContext<'_>,
        rcx: &Self::World,
    ) -> TaskResult {
        let Some((image_id, extent)) = target_image(tcx, &rcx.target) else {
            error!("render target has no drawable image");

            return Ok(());
        };

        unsafe {
            cbf.update_buffer(self.bindings.camera_buffer, 0, &rcx.camera);
            cbf.update_buffer(self.bindings.scene_buffer, 0, &rcx.scene);
            pipeline_barrier(
                cbf,
                AccessFlags::TRANSFER_WRITE
                    | AccessFlags::HOST_WRITE
                    | AccessFlags::ACCELERATION_STRUCTURE_WRITE,
                AccessFlags::SHADER_READ
                    | AccessFlags::SHADER_STORAGE_READ
                    | AccessFlags::ACCELERATION_STRUCTURE_READ,
                PipelineStages::ALL_TRANSFER
                    | PipelineStages::HOST
                    | PipelineStages::ACCELERATION_STRUCTURE_BUILD,
                PipelineStages::RAY_TRACING_SHADER,
            );
            cbf.push_constants(
                self.pipeline.layout(),
                0,
                &production_raygen::RegionPushConstants {
                    image_id,
                    acceleration_structure_id: self.bindings.acceleration_structure,
                    camera_buffer_id: self.bindings.camera_storage,
                    palette_buffer_id: self.bindings.palette_storage,
                    scene_buffer_id: self.bindings.scene_storage,
                    region_table_buffer_id: self.bindings.region_table_storage,
                    aabb_table_buffer_id: self.bindings.aabb_table_storage,
                    mode: rcx.mode as u32,
                },
            );
            cbf.bind_pipeline(&self.pipeline);
            cbf.trace_rays(self.shader_binding_table.addresses(), extent);
        }

        Ok(())
    }
}

pub mod task {
    pub use super::{DEFAULT_AO_SAMPLES, RenderMode};
}
