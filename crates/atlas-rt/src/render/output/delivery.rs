use anyhow::Context;
use std::mem::MaybeUninit;
use std::sync::Arc;
use vulkano::{
    VulkanError, VulkanObject,
    ash::vk,
    device::DeviceOwned,
    format::Format,
    image::{Image, ImageCreateInfo, ImageType, ImageUsage, sys::RawImage},
    memory::{
        DedicatedAllocation, ExternalMemoryHandleType, ExternalMemoryHandleTypes,
        MemoryAllocateInfo, MemoryPropertyFlags, ResourceMemory,
    },
};

pub use vulkano::memory::DeviceMemory;

use vulkano_taskgraph::Id;

use crate::render::context::RenderContext;

pub const SLOT_COUNT: usize = 3;
pub const DELIVERY_FORMAT: Format = Format::R16G16B16A16_SFLOAT;

const EXPORT_HANDLE_TYPES: ExternalMemoryHandleTypes = if cfg!(windows) {
    ExternalMemoryHandleTypes::OPAQUE_WIN32
} else if cfg!(unix) {
    ExternalMemoryHandleTypes::OPAQUE_FD
} else {
    ExternalMemoryHandleTypes::empty()
};

pub(crate) fn allocate_ring(
    gpu: &RenderContext,
    extent: [u32; 2],
) -> anyhow::Result<Vec<Id<Image>>> {
    (0..SLOT_COUNT)
        .map(|_| {
            let raw = RawImage::try_new(
                &gpu.device,
                &ImageCreateInfo {
                    image_type: ImageType::Dim2d,
                    format: DELIVERY_FORMAT,
                    extent: [extent[0], extent[1], 1],
                    usage: ImageUsage::STORAGE | ImageUsage::SAMPLED | ImageUsage::TRANSFER_SRC,
                    external_memory_handle_types: EXPORT_HANDLE_TYPES,
                    ..ImageCreateInfo::default()
                },
            )?;
            let requirements = raw
                .memory_requirements()
                .first()
                .copied()
                .context("delivery image reports no memory requirements")?;
            let memory = gpu
                .device
                .physical_device()
                .memory_properties()
                .memory_types
                .iter()
                .enumerate()
                .filter_map(|(index, memory_type)| {
                    (memory_type
                        .property_flags
                        .intersects(MemoryPropertyFlags::DEVICE_LOCAL)
                        && requirements.memory_type_bits & (1u32 << index) != 0)
                        .then_some(index as u32)
                })
                .find_map(|index| {
                    let allocate_info = MemoryAllocateInfo {
                        allocation_size: requirements.layout.size(),
                        memory_type_index: index,
                        dedicated_allocation: Some(DedicatedAllocation::Image(&raw)),
                        export_handle_types: EXPORT_HANDLE_TYPES,
                        ..MemoryAllocateInfo::default()
                    };
                    DeviceMemory::try_allocate(&gpu.device, &allocate_info).ok()
                })
                .context(
                    "no device-local memory type accepted the dedicated delivery allocation",
                )?;
            let image = raw
                .try_bind_memory([ResourceMemory::new_dedicated(memory)])
                .map_err(|(err, _raw, _allocations)| anyhow::anyhow!("{err:?}"))?;

            Ok(gpu.resources.add_image(Arc::new(image)))
        })
        .collect()
}

#[cfg(windows)]
pub fn export_win32_handle(memory: &DeviceMemory) -> anyhow::Result<vk::HANDLE> {
    let info_vk = vk::MemoryGetWin32HandleInfoKHR::default()
        .memory(memory.handle())
        .handle_type(ExternalMemoryHandleType::OpaqueWin32.into());

    let fns = memory.device().fns();
    let mut output = MaybeUninit::uninit();

    unsafe {
        (fns.khr_external_memory_win32.get_memory_win32_handle_khr)(
            memory.device().handle(),
            &raw const info_vk,
            output.as_mut_ptr(),
        )
    }
    .result()
    .map_err(VulkanError::from)?;

    Ok(unsafe { output.assume_init() })
}

#[cfg(not(windows))]
pub fn export_win32_handle(_memory: &DeviceMemory) -> anyhow::Result<std::ffi::c_void> {
    anyhow::bail!("win32 export requires windows")
}
