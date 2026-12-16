use std::{fs::File, io::BufWriter, path::Path};

use anyhow::Context;
use half::f16;
use vulkano::{
    buffer::{BufferCreateInfo, BufferUsage, Subbuffer},
    image::Image,
    memory::allocator::{AllocationCreateInfo, DeviceLayout, MemoryTypeFilter},
};
use vulkano_taskgraph::{
    Id,
    command_buffer::CopyImageToBufferInfo,
    resource::{AccessTypes, HostAccessType, ImageLayoutType},
};

use crate::render::{context::RenderContext, pipeline::task::RenderMode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameCapture {
    pub extent: [u32; 2],
    pub rgba: Vec<u8>,
}

fn aces(channel: f32) -> f32 {
    let numerator = channel * 2.51f32.mul_add(channel, 0.03);
    let denominator = channel.mul_add(2.43f32.mul_add(channel, 0.59), 0.14);

    (numerator / denominator).clamp(0.0, 1.0)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn quantize(channel: f32) -> u8 {
    (channel.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn encode(mode: RenderMode, linear: [f32; 3]) -> [u8; 4] {
    let color = if mode.uses_composite() {
        linear.map(|channel| aces(channel).powf(1.0 / 2.2))
    } else {
        linear
    };

    let [r, g, b] = color;

    [quantize(r), quantize(g), quantize(b), 255]
}

fn half(low: u8, high: u8) -> f32 {
    f16::from_bits(u16::from_le_bytes([low, high])).to_f32()
}

fn encode_pixels(bytes: &[u8], mode: RenderMode) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(bytes.len() / 2);

    for texel in bytes.as_chunks::<8>().0 {
        let [r0, r1, g0, g1, b0, b1, _, _] = *texel;
        let linear = [half(r0, r1), half(g0, g1), half(b0, b1)];

        rgba.extend_from_slice(&encode(mode, linear));
    }

    rgba
}

pub fn read_frame(
    gpu: &RenderContext,
    image: Id<Image>,
    extent: [u32; 2],
    mode: RenderMode,
) -> anyhow::Result<FrameCapture> {
    let [width, height] = extent;
    if width == 0 || height == 0 {
        anyhow::bail!("a {width} by {height} frame has no pixels to save");
    }

    let bytes = u64::from(width) * u64::from(height) * 8;

    gpu.resources.wait_idle()?;

    let buffer = gpu.resources.create_buffer(
        &BufferCreateInfo {
            usage: BufferUsage::TRANSFER_DST,
            ..BufferCreateInfo::default()
        },
        &AllocationCreateInfo {
            memory_type_filter: MemoryTypeFilter::PREFER_HOST
                | MemoryTypeFilter::HOST_RANDOM_ACCESS,
            ..AllocationCreateInfo::default()
        },
        DeviceLayout::new_unsized::<[u8]>(bytes).context("the capture buffer layout is invalid")?,
    )?;

    unsafe {
        vulkano_taskgraph::execute(
            &gpu.graphics_queue,
            &gpu.resources,
            gpu.graphics_flight_id,
            |cbf, _tcx| {
                cbf.copy_image_to_buffer(&CopyImageToBufferInfo {
                    src_image: image,
                    dst_buffer: buffer,
                    ..CopyImageToBufferInfo::default()
                });

                Ok(())
            },
            [(buffer, HostAccessType::Read)],
            [(buffer, AccessTypes::COPY_TRANSFER_WRITE)],
            [(
                image,
                AccessTypes::COPY_TRANSFER_READ,
                ImageLayoutType::Optimal,
            )],
        )
    }?;

    gpu.resources.wait_idle()?;

    let host: Subbuffer<[u8]> = Subbuffer::new(gpu.resources.buffer(buffer).buffer().clone());
    let rgba = encode_pixels(&host.read()?, mode);

    let mut deletion = gpu.resources.create_deferred_batch();
    deletion.destroy_buffer(buffer);
    deletion.enqueue();

    Ok(FrameCapture { extent, rgba })
}

pub fn save_png(path: &Path, capture: &FrameCapture) -> anyhow::Result<()> {
    let [width, height] = capture.extent;
    let file = File::create(path).with_context(|| format!("cannot create {}", path.display()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);

    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);

    let mut writer = encoder.write_header()?;

    writer.write_image_data(&capture.rgba)?;
    writer.finish()?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{aces, encode, encode_pixels, quantize};
    use crate::render::pipeline::task::RenderMode;

    #[test]
    fn aces_rolls_off_the_highlights() {
        assert!(aces(0.0).abs() < 1.0e-6);
        assert!((aces(1.0) - 0.8038).abs() < 0.0001, "{}", aces(1.0));
        assert!((aces(10.0) - 1.0).abs() < 0.001);
    }

    #[test]
    fn a_voxel_mode_pixel_takes_the_fit_and_the_gamma() {
        let encoded = encode(RenderMode::Voxel, [0.5; 3]);
        let expected = quantize(aces(0.5).powf(1.0 / 2.2));

        for channel in encoded.iter().take(3) {
            assert_eq!(*channel, expected);
        }
    }

    #[test]
    fn a_plain_mode_pixel_takes_the_fit_and_the_gamma() {
        let encoded = encode(RenderMode::Plain, [0.5; 3]);
        let expected = quantize(aces(0.5).powf(1.0 / 2.2));

        for channel in encoded.iter().take(3) {
            assert_eq!(*channel, expected);
        }
    }

    #[test]
    fn debug_modes_store_the_paint_unencoded() {
        let encoded = encode(RenderMode::Normal, [1.0, 0.5, 0.25]);

        for (index, value) in [1.0, 0.5, 0.25].into_iter().enumerate() {
            let stored = encoded.get(index).copied().unwrap_or(0);

            assert_eq!(stored, quantize(value));
        }
    }

    #[test]
    fn every_texel_becomes_one_opaque_pixel() {
        let texels = [0x00u8, 0x3C].repeat(24);
        let rgba = encode_pixels(&texels, RenderMode::Voxel);

        assert_eq!(rgba.len(), 3 * 2 * 4);

        for pixel in rgba.as_chunks::<4>().0 {
            assert_eq!(pixel.last(), Some(&255));
        }
    }
}
