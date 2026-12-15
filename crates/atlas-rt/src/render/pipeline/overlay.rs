use std::sync::Arc;

use anyhow::Context;
use tracing::error;
use vulkano::pipeline::{
    ComputePipeline, PipelineShaderStageCreateInfo, compute::ComputePipelineCreateInfo,
};
use vulkano_taskgraph::{Task, TaskContext, TaskResult, command_buffer::RecordingCommandBuffer};

use crate::render::{
    context::RenderContext,
    pipeline::{RegionRenderContext, target_image},
};

mod shader {
    vulkano_shaders::shader! {
        root_path_env: "CARGO_MANIFEST_DIR",
        ty: "compute",
        path: "shaders/overlay/fps.comp",
        vulkan_version: "1.3"
    }
}

const MAX_FPS: u32 = 9999;
const GLYPH_F: u32 = 10;
const GLYPH_P: u32 = 11;
const GLYPH_S: u32 = 12;
const GLYPH_SPACE: u32 = 13;

const GLYPH_HEIGHT: u32 = 5;
const GLYPH_ADVANCE: u32 = 4;
const PADDING: u32 = 2;
const MARGIN: u32 = 4;
const SCALE_DIVISOR: u32 = 216;

const WORKGROUP: u32 = 8;

/// The text an FPS overlay draws, packed as four-bit glyph indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FpsOverlay {
    glyphs: u32,
    glyph_count: u32,
}

impl FpsOverlay {
    /// Formats `fps` as `"<n> fps"` and clamps it to four digits.
    #[must_use]
    pub fn from_fps(fps: u32) -> Self {
        let mut digits = [0u32; 4];
        let mut value = fps.min(MAX_FPS);
        let mut digit_count = 0usize;

        loop {
            digits[digit_count] = value % 10;
            digit_count += 1;
            value /= 10;

            if value == 0 {
                break;
            }
        }

        let mut overlay = Self {
            glyphs: 0,
            glyph_count: 0,
        };

        for digit in digits[..digit_count].iter().rev() {
            overlay.push(*digit);
        }

        for glyph in [GLYPH_SPACE, GLYPH_F, GLYPH_P, GLYPH_S] {
            overlay.push(glyph);
        }

        overlay
    }

    fn push(&mut self, glyph: u32) {
        self.glyphs |= (glyph & 0xF) << (self.glyph_count * 4);
        self.glyph_count += 1;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    scale: u32,
    origin: [u32; 2],
    extent: [u32; 2],
}

fn geometry(screen: [u32; 2], glyph_count: u32) -> Geometry {
    let scale = (screen[1] / SCALE_DIVISOR).max(1);
    let origin = [MARGIN * scale, MARGIN * scale];

    if glyph_count == 0 {
        return Geometry {
            scale,
            origin,
            extent: [0, 0],
        };
    }

    let width = (2 * PADDING + glyph_count * GLYPH_ADVANCE - 1) * scale;
    let height = (2 * PADDING + GLYPH_HEIGHT) * scale;

    Geometry {
        scale,
        origin,
        extent: [
            width.min(screen[0].saturating_sub(origin[0])),
            height.min(screen[1].saturating_sub(origin[1])),
        ],
    }
}

pub(super) struct FpsOverlayTask {
    pipeline: Arc<ComputePipeline>,
}

impl FpsOverlayTask {
    pub(super) fn new(gpu: &RenderContext) -> anyhow::Result<Self> {
        let module = unsafe { shader::load(&gpu.device)? };
        let entry_point = module
            .entry_point("main")
            .context("fps overlay shader has no main entry point")?;
        let stage = PipelineShaderStageCreateInfo::new(&entry_point);
        let bcx = gpu
            .resources
            .bindless_context()
            .context("bindless context not found")?;
        let layout = bcx.pipeline_layout_from_stages(std::slice::from_ref(&stage))?;

        let pipeline = ComputePipeline::new(
            &gpu.device,
            None,
            &ComputePipelineCreateInfo::new(stage, &layout),
        )?;

        Ok(Self { pipeline })
    }
}

impl Task for FpsOverlayTask {
    type World = RegionRenderContext;

    unsafe fn execute(
        &self,
        cbf: &mut RecordingCommandBuffer<'_>,
        tcx: &mut TaskContext<'_>,
        rcx: &Self::World,
    ) -> TaskResult {
        let Some(overlay) = rcx.fps_overlay else {
            return Ok(());
        };
        let Some((image_id, extent)) = target_image(tcx, &rcx.target) else {
            error!("fps overlay has no drawable image");

            return Ok(());
        };
        let geometry = geometry([extent[0], extent[1]], overlay.glyph_count);

        if geometry.extent[0] == 0 || geometry.extent[1] == 0 {
            return Ok(());
        }

        let push_constants = shader::FpsOverlayPushConstants {
            image_id,
            origin_x: geometry.origin[0],
            origin_y: geometry.origin[1],
            box_width: geometry.extent[0],
            box_height: geometry.extent[1],
            scale: geometry.scale,
            glyph_count: overlay.glyph_count,
            glyphs: overlay.glyphs,
        };
        let groups = [
            geometry.extent[0].div_ceil(WORKGROUP),
            geometry.extent[1].div_ceil(WORKGROUP),
            1,
        ];

        unsafe {
            cbf.push_constants(self.pipeline.layout(), 0, &push_constants);
            cbf.bind_pipeline(&self.pipeline);
            cbf.dispatch(groups);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{FpsOverlay, geometry};

    fn glyph_indices(overlay: &FpsOverlay) -> Vec<u32> {
        (0..overlay.glyph_count)
            .map(|index| (overlay.glyphs >> (index * 4)) & 0xF)
            .collect()
    }

    #[test]
    fn the_text_is_the_frame_rate_followed_by_fps() {
        assert_eq!(
            glyph_indices(&FpsOverlay::from_fps(7)),
            vec![7, 13, 10, 11, 12]
        );
        assert_eq!(
            glyph_indices(&FpsOverlay::from_fps(120)),
            vec![1, 2, 0, 13, 10, 11, 12]
        );
    }

    #[test]
    fn a_rate_above_four_digits_is_clamped() {
        assert_eq!(
            glyph_indices(&FpsOverlay::from_fps(12_345)),
            vec![9, 9, 9, 9, 13, 10, 11, 12]
        );
    }

    #[test]
    fn the_box_scales_with_the_window_height() {
        let overlay = FpsOverlay::from_fps(120);
        let geometry = geometry([1920, 1080], overlay.glyph_count);

        assert_eq!(geometry.scale, 5);
        assert_eq!(geometry.origin, [20, 20]);
        assert_eq!(geometry.extent, [155, 45]);
    }

    #[test]
    fn a_small_window_clips_the_box_to_its_extent() {
        let overlay = FpsOverlay::from_fps(120);
        let geometry = geometry([20, 10], overlay.glyph_count);

        assert_eq!(geometry.scale, 1);
        assert_eq!(geometry.origin, [4, 4]);
        assert_eq!(geometry.extent, [16, 6]);
    }
}
