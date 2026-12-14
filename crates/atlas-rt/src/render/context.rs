use std::sync::Arc;

use anyhow::Context;
use vulkano::{
    VulkanLibrary,
    device::{
        Device, DeviceCreateInfo, DeviceExtensions, DeviceFeatures, Queue, QueueCreateInfo,
        QueueFlags, physical::PhysicalDeviceType,
    },
    instance::{Instance, InstanceCreateFlags, InstanceCreateInfo, InstanceExtensions},
    memory::allocator::{
        GenericMemoryAllocatorCreateInfo, MemoryAllocator, StandardMemoryAllocator,
    },
    swapchain::Surface,
};
use vulkano_taskgraph::{
    Id,
    descriptor_set::{BindlessContext, BindlessContextCreateInfo},
    resource::{Flight, Resources, ResourcesCreateInfo},
};
use winit::event_loop::EventLoop;

pub struct RenderContext {
    pub instance: Arc<Instance>,
    pub device: Arc<Device>,

    pub graphics_queue: Arc<Queue>,

    pub memory_allocator: Arc<dyn MemoryAllocator>,

    pub resources: Arc<Resources>,
    pub graphics_flight_id: Id<Flight>,
}

impl RenderContext {
    pub fn new(event_loop: &EventLoop<()>) -> anyhow::Result<Self> {
        Self::new_with_instance(Some(event_loop))
    }

    pub fn new_headless() -> anyhow::Result<Self> {
        Self::new_with_instance(None)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Vulkan instance, device and queue setup is one sequence"
    )]
    fn new_with_instance(event_loop: Option<&EventLoop<()>>) -> anyhow::Result<Self> {
        let library = unsafe { VulkanLibrary::new() }?;
        let mut extensions =
            event_loop.map_or_else(InstanceExtensions::default, Surface::required_extensions);
        extensions.ext_swapchain_colorspace = event_loop.is_some();

        let instance = Instance::new(
            &library,
            &InstanceCreateInfo {
                flags: InstanceCreateFlags::ENUMERATE_PORTABILITY,
                enabled_extensions: &extensions,
                ..InstanceCreateInfo::default()
            },
        )?;

        let required_extensions = BindlessContext::required_extensions(&instance);
        let required_features = BindlessContext::required_features(&instance);
        let device_extensions = DeviceExtensions {
            khr_acceleration_structure: true,
            khr_deferred_host_operations: true,
            khr_ray_tracing_maintenance1: true,
            khr_ray_tracing_pipeline: true,
            khr_synchronization2: true,
            khr_shader_clock: true,
            khr_swapchain: event_loop.is_some(),
            khr_external_memory_fd: cfg!(unix),
            khr_external_memory_win32: cfg!(windows),
            khr_external_semaphore_win32: cfg!(windows),
            khr_external_fence_win32: cfg!(windows),
            ..required_extensions
        };
        let device_features = DeviceFeatures {
            acceleration_structure: true,
            descriptor_binding_acceleration_structure_update_after_bind: true,
            ray_tracing_pipeline: true,
            buffer_device_address: true,
            storage_push_constant8: true,
            synchronization2: true,
            shader_float64: true,
            shader_int64: true,
            shader_buffer_int64_atomics: true,
            shader_subgroup_clock: true,
            shader_device_clock: cfg!(debug_assertions),
            storage_buffer8_bit_access: true,
            ..required_features
        };
        let (physical_device, graphics_family_index) = instance
            .enumerate_physical_devices()?
            .into_iter()
            .filter(|p| {
                p.supported_extensions().contains(&device_extensions)
                    && p.supported_features().contains(&device_features)
            })
            .filter_map(|p| {
                p.queue_family_properties()
                    .iter()
                    .enumerate()
                    .position(|(i, q)| {
                        q.queue_flags.intersects(QueueFlags::GRAPHICS)
                            && event_loop.is_none_or(|event_loop| {
                                p.presentation_support(i as u32, event_loop)
                            })
                    })
                    .map(|i| (p, i as u32))
            })
            .min_by_key(|(p, _)| match p.properties().device_type {
                PhysicalDeviceType::DiscreteGpu => 0,
                PhysicalDeviceType::IntegratedGpu => 1,
                PhysicalDeviceType::VirtualGpu => 2,
                PhysicalDeviceType::Cpu => 3,
                PhysicalDeviceType::Other => 4,
                _ => 5,
            })
            .context("no physical device with graphics support")?;
        let queue_create_infos = [QueueCreateInfo {
            queue_family_index: graphics_family_index,
            ..QueueCreateInfo::default()
        }];
        let (device, queues) = Device::new(
            &physical_device,
            &DeviceCreateInfo {
                enabled_extensions: &device_extensions,
                enabled_features: &device_features,
                queue_create_infos: &queue_create_infos,
                ..DeviceCreateInfo::default()
            },
        )?;
        let graphics_queue = queues
            .into_iter()
            .next()
            .context("graphics queue was not created")?;

        let memory_allocator = Arc::new(StandardMemoryAllocator::new(
            &device,
            &GenericMemoryAllocatorCreateInfo::default(),
        ));

        let resources = Resources::new(
            &device,
            &ResourcesCreateInfo {
                bindless_context: Some(&BindlessContextCreateInfo::default()),
                ..ResourcesCreateInfo::default()
            },
        )?;

        let graphics_flight_id = resources.create_flight(2)?;

        Ok(Self {
            instance,
            device,
            graphics_queue,
            memory_allocator,
            resources,
            graphics_flight_id,
        })
    }
}
