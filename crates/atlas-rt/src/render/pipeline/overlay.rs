use std::{
    fmt::{self, Write as _},
    sync::Arc,
};

use anyhow::Context;
use glam::{Mat4, Vec3};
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
        path: "shaders/overlay/overlay.comp",
        vulkan_version: "1.3"
    }
}

const MAX_FPS: u32 = 9999;
const GLYPH_F: u32 = 10;
const GLYPH_P: u32 = 11;
const GLYPH_S: u32 = 12;
const GLYPH_SPACE: u32 = 13;
const GLYPH_O: u32 = 14;
const GLYPH_D: u32 = 15;
const GLYPH_I: u32 = 16;
const GLYPH_R: u32 = 17;
const GLYPH_DASH: u32 = 18;
const GLYPH_DOT: u32 = 19;

const GLYPH_BITS: u32 = 5;
const GLYPHS_PER_WORD: u32 = 32 / GLYPH_BITS;
const GLYPH_WORDS: usize = 16;
const MAX_GLYPHS: usize = GLYPH_WORDS * GLYPHS_PER_WORD as usize;
const MAX_LINES: usize = 3;

const GLYPH_HEIGHT: u32 = 5;
const GLYPH_ADVANCE: u32 = 4;
const LINE_GAP: u32 = 1;
const PADDING: u32 = 2;
const MARGIN: u32 = 4;
const SCALE_DIVISOR: u32 = 216;

const WORKGROUP: u32 = 8;

/// The text an overlay draws, packed as five-bit glyph indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overlay {
    glyphs: [u32; GLYPH_WORDS],
    line_lengths: [u32; MAX_LINES],
    line_count: u32,
    glyph_count: u32,
}

impl Overlay {
    fn empty() -> Self {
        Self {
            glyphs: [0; GLYPH_WORDS],
            line_lengths: [0; MAX_LINES],
            line_count: 0,
            glyph_count: 0,
        }
    }

    /// Formats `fps` as `"<n> fps"` and clamps it to four digits.
    #[must_use]
    pub fn from_fps(fps: u32) -> Self {
        let mut overlay = Self::empty();

        overlay.push_format(format_args!("{} fps", fps.min(MAX_FPS)));

        overlay
    }

    /// Adds the camera position and forward direction below the frame rate,
    /// both taken from the view matrix.
    #[must_use]
    pub fn with_camera(mut self, view: Mat4) -> Self {
        let inverse = view.inverse();
        let position = inverse.transform_point3(Vec3::ZERO);
        let direction = inverse.transform_vector3(Vec3::Z).normalize_or_zero();

        self.new_line();
        self.push_format(format_args!(
            "POS {:.2} {:.2} {:.2}",
            clean(position.x),
            clean(position.y),
            clean(position.z)
        ));
        self.new_line();
        self.push_format(format_args!(
            "DIR {:.2} {:.2} {:.2}",
            clean(direction.x),
            clean(direction.y),
            clean(direction.z)
        ));

        self
    }

    fn max_line_length(&self) -> u32 {
        self.line_lengths.iter().copied().max().unwrap_or(0)
    }

    fn push_format(&mut self, args: fmt::Arguments<'_>) {
        let result = self.write_fmt(args);

        debug_assert!(result.is_ok(), "the overlay text writer cannot fail");
    }

    fn new_line(&mut self) {
        if self.line_count > 0 && self.line_count < MAX_LINES as u32 {
            self.line_count += 1;
        }
    }

    fn push_char(&mut self, character: char) {
        if character == '\n' {
            self.new_line();

            return;
        }

        if self.line_count == 0 {
            self.line_count = 1;
        }

        let index = self.glyph_count as usize;

        if index >= MAX_GLYPHS {
            return;
        }

        let glyph = glyph_for(character);
        let word = index / GLYPHS_PER_WORD as usize;
        let shift = (index % GLYPHS_PER_WORD as usize) * GLYPH_BITS as usize;

        self.glyphs[word] |= glyph << shift;
        self.glyph_count += 1;
        self.line_lengths[(self.line_count - 1) as usize] += 1;
    }
}

impl fmt::Write for Overlay {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for character in text.chars() {
            self.push_char(character);
        }

        Ok(())
    }
}

fn clean(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}

fn glyph_for(character: char) -> u32 {
    match character {
        '0'..='9' => character as u32 - '0' as u32,
        'F' | 'f' => GLYPH_F,
        'P' | 'p' => GLYPH_P,
        'S' | 's' => GLYPH_S,
        'O' | 'o' => GLYPH_O,
        'D' | 'd' => GLYPH_D,
        'I' | 'i' => GLYPH_I,
        'R' | 'r' => GLYPH_R,
        '-' => GLYPH_DASH,
        '.' => GLYPH_DOT,
        _ => GLYPH_SPACE,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    scale: u32,
    origin: [u32; 2],
    extent: [u32; 2],
}

fn geometry(screen: [u32; 2], line_count: u32, max_line_length: u32) -> Geometry {
    let scale = (screen[1] / SCALE_DIVISOR).max(1);
    let origin = [MARGIN * scale, MARGIN * scale];

    if line_count == 0 || max_line_length == 0 {
        return Geometry {
            scale,
            origin,
            extent: [0, 0],
        };
    }

    let width = (2 * PADDING + max_line_length * GLYPH_ADVANCE - 1) * scale;
    let height =
        (2 * PADDING + line_count * GLYPH_HEIGHT + (line_count - 1) * LINE_GAP) * scale;

    Geometry {
        scale,
        origin,
        extent: [
            width.min(screen[0].saturating_sub(origin[0])),
            height.min(screen[1].saturating_sub(origin[1])),
        ],
    }
}

pub(super) struct OverlayTask {
    pipeline: Arc<ComputePipeline>,
}

impl OverlayTask {
    pub(super) fn new(gpu: &RenderContext) -> anyhow::Result<Self> {
        let module = unsafe { shader::load(&gpu.device)? };
        let entry_point = module
            .entry_point("main")
            .context("overlay shader has no main entry point")?;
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

impl Task for OverlayTask {
    type World = RegionRenderContext;

    unsafe fn execute(
        &self,
        cbf: &mut RecordingCommandBuffer<'_>,
        tcx: &mut TaskContext<'_>,
        rcx: &Self::World,
    ) -> TaskResult {
        let Some(overlay) = rcx.overlay else {
            return Ok(());
        };
        let Some((image_id, extent)) = target_image(tcx, &rcx.target) else {
            error!("overlay has no drawable image");

            return Ok(());
        };
        let geometry = geometry(
            [extent[0], extent[1]],
            overlay.line_count,
            overlay.max_line_length(),
        );

        if geometry.extent[0] == 0 || geometry.extent[1] == 0 {
            return Ok(());
        }

        let push_constants = shader::OverlayPushConstants {
            image_id,
            origin_x: geometry.origin[0],
            origin_y: geometry.origin[1],
            box_width: geometry.extent[0],
            box_height: geometry.extent[1],
            scale: geometry.scale,
            line_count: overlay.line_count,
            line_lengths: overlay.line_lengths,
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
    use super::{Overlay, geometry, shader};
    use glam::{Mat4, Vec3, camera::lh::view::look_at_mat4};

    const GLYPH_CHARS: [char; 20] = [
        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'F', 'P', 'S', ' ', 'O', 'D', 'I', 'R',
        '-', '.',
    ];

    fn text(overlay: &Overlay) -> String {
        let mut result = String::new();
        let mut index = 0usize;

        for line in 0..overlay.line_count as usize {
            for _ in 0..overlay.line_lengths[line] as usize {
                let word = overlay.glyphs[index / 6];
                let glyph = (word >> ((index % 6) * 5)) & 0x1F;
                let character = GLYPH_CHARS
                    .get(glyph as usize)
                    .copied()
                    .unwrap_or('?');

                result.push(character);
                index += 1;
            }

            if line + 1 < overlay.line_count as usize {
                result.push('\n');
            }
        }

        result
    }

    #[test]
    fn the_push_constants_fit_the_vulkan_minimum() {
        assert!(std::mem::size_of::<shader::OverlayPushConstants>() <= 128);
    }

    #[test]
    fn the_text_is_the_frame_rate_followed_by_fps() {
        assert_eq!(text(&Overlay::from_fps(7)), "7 FPS");
        assert_eq!(text(&Overlay::from_fps(120)), "120 FPS");
    }

    #[test]
    fn a_rate_above_four_digits_is_clamped() {
        assert_eq!(text(&Overlay::from_fps(12_345)), "9999 FPS");
    }

    #[test]
    fn the_overlay_adds_the_camera_position_and_direction() {
        let overlay = Overlay::from_fps(120).with_camera(Mat4::IDENTITY);

        assert_eq!(
            text(&overlay),
            "120 FPS\nPOS 0.00 0.00 0.00\nDIR 0.00 0.00 1.00"
        );
    }

    #[test]
    fn the_camera_lines_follow_the_view_matrix() {
        let view = look_at_mat4(
            Vec3::new(4.0, 10.0, -6.0),
            Vec3::new(5.0, 11.0, -7.0),
            Vec3::Y,
        );
        let overlay = Overlay::from_fps(1).with_camera(view);

        assert_eq!(
            text(&overlay),
            "1 FPS\nPOS 4.00 10.00 -6.00\nDIR 0.58 0.58 -0.58"
        );
    }

    #[test]
    fn the_box_scales_with_the_window_height() {
        let overlay = Overlay::from_fps(120).with_camera(Mat4::IDENTITY);
        let geometry = geometry(
            [1920, 1080],
            overlay.line_count,
            overlay.max_line_length(),
        );

        assert_eq!(geometry.scale, 5);
        assert_eq!(geometry.origin, [20, 20]);
        assert_eq!(geometry.extent, [375, 105]);
    }

    #[test]
    fn a_small_window_clips_the_box_to_its_extent() {
        let overlay = Overlay::from_fps(120);
        let geometry = geometry([20, 10], overlay.line_count, overlay.max_line_length());

        assert_eq!(geometry.scale, 1);
        assert_eq!(geometry.origin, [4, 4]);
        assert_eq!(geometry.extent, [16, 6]);
    }
}
