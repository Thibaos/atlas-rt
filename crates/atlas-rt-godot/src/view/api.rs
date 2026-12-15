use std::path::Path;

use atlas_rt::{
    render::{
        capture,
        context::RenderContext,
        embedded::{EmbeddedPipeline, PublishedSlot, WrapTimes},
        output::delivery::SLOT_COUNT,
        pipeline::{DEFAULT_FOV, FrameInput, task::RenderMode},
    },
    world::{
        World,
        diff::batch::TrackedCoords,
        load::job::{Status, WorldUpdateJob},
    },
};
use godot::classes::{Camera3D, Control, IControl, RenderingServer, Texture2Drd};
use godot::prelude::*;

use crate::view::ATLAS_MODE_UNIFORM;

pub(super) struct Session {
    pub(super) gpu: RenderContext,
    pub(super) pipeline: EmbeddedPipeline,
    pub(super) job: WorldUpdateJob,
    pub(super) published: Option<PublishedSlot>,
}

#[derive(GodotClass)]
#[class(base=Control)]
pub struct AtlasRtView {
    pub(super) origin: Vector3,
    pub(super) basis: Basis,
    pub(super) render_mode: RenderMode,

    pub(super) session: Option<Session>,
    pub(super) zero_copy: bool,
    pub(super) wrapped_texture: Option<Gd<Texture2Drd>>,
    wrapped_at: [Option<u64>; SLOT_COUNT],
    published_slot: Option<usize>,
    wrap_tick: u64,
    pub(super) world_chunks: TrackedCoords,
    pub(super) world: Option<World>,
    tick: u64,
    pub(super) camera: Option<Gd<Camera3D>>,

    base: Base<Control>,
}

#[godot_api]
impl IControl for AtlasRtView {
    fn init(base: Base<Control>) -> Self {
        Self {
            origin: Vector3::ZERO,
            basis: Basis::IDENTITY,
            render_mode: RenderMode::Voxel,
            session: None,
            zero_copy: false,
            wrapped_texture: None,
            wrapped_at: [None; SLOT_COUNT],
            published_slot: None,
            wrap_tick: 0,
            world_chunks: TrackedCoords::default(),
            world: None,
            tick: 0,
            camera: None,
            base,
        }
    }

    fn ready(&mut self) {
        self.to_gd()
            .set_anchors_and_offsets_preset(godot::classes::control::LayoutPreset::FULL_RECT);

        self.match_viewport_size();

        match self.create_session() {
            Ok(session) => {
                self.zero_copy = match Self::probe_backend(&session.gpu, &session.pipeline) {
                    Ok(()) => true,
                    Err(probe) => {
                        godot_error!("atlas_rt: init probe failed: {}", probe);

                        false
                    }
                };
                self.session = Some(session);
                Signal::from_object_signal(&RenderingServer::singleton(), "frame_post_draw")
                    .connect(&Callable::from_object_method(
                        &self.to_gd(),
                        "on_frame_post_draw",
                    ));
            }
            Err(error) => {
                godot_error!("atlas_rt: {error}");
            }
        }

        self.sync_composite_mode();
    }

    fn process(&mut self, delta: f64) {
        self.poll_job();

        self.match_viewport_size();
        self.sync_camera();

        let input = FrameInput {
            view: self.view_matrix(),
            extent: self.viewport_extent(),
            fov: DEFAULT_FOV,
            resized: false,
            render_mode: self.render_mode,
            delta_time: delta as f32,
            fps_overlay: None,
        };
        let wrap_times = WrapTimes {
            wrapped_at: self.wrapped_at,
            tick: self.wrap_tick,
        };
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let published = session
            .pipeline
            .run_frame(&session.gpu, &input, &wrap_times);

        match published {
            Ok(Some(slot)) => session.published = Some(slot),
            Ok(None) => {}
            Err(error) => {
                godot_error!("atlas_rt: frame failed: {error:#}");
            }
        }
    }

    fn draw(&mut self) {
        let rect = Rect2::new(Vector2::ZERO, self.to_gd().get_size());

        let Some(wrapped) = &self.wrapped_texture else {
            self.to_gd()
                .draw_rect(rect, Color::from_rgba(0.02, 0.02, 0.03, 1.0));

            return;
        };

        self.to_gd().draw_texture_rect(wrapped, rect, false);
    }
}

#[godot_api]
impl AtlasRtView {
    #[func]
    pub fn on_frame_post_draw(&mut self) {
        self.poll_job();

        self.tick += 1;

        let Some(session) = self.session.as_mut() else {
            return;
        };
        let Some(PublishedSlot {
            slot,
            version,
            generation,
            ..
        }) = session.published.take()
        else {
            return;
        };
        let admitted = session.job.admits(version);

        let Some(entry) = self.wrapped_at.get_mut(slot) else {
            return;
        };

        if !admitted || !entry.is_none_or(|prev| prev < self.tick) {
            return;
        }

        *entry = Some(self.tick);

        self.published_slot = Some(slot);

        self.wrap_tick = self.tick + 1;

        if self.zero_copy
            && let Err(error) = self.hand_off_zero_copy(slot)
        {
            godot_error!("atlas_rt: {error}");
        }

        self.settle_job(version, generation);
        self.to_gd().queue_redraw();
    }

    #[func]
    pub fn save_capture(&mut self, path: GString) -> bool {
        let (Some(slot), Some(session)) = (self.published_slot, self.session.as_ref()) else {
            godot_error!("atlas_rt: no frame is available to save");
            return false;
        };

        let saved = session
            .pipeline
            .capture(&session.gpu, slot, self.render_mode)
            .and_then(|frame| capture::save_png(Path::new(&path.to_string()), &frame));

        match saved {
            Ok(()) => {
                godot_print!("atlas_rt: saved the frame to {path}");

                true
            }
            Err(error) => {
                godot_error!("atlas_rt: saving the frame failed: {error:#}");

                false
            }
        }
    }

    #[func]
    pub fn job_status_name(&self) -> GString {
        GString::from(self.status().name())
    }

    #[func]
    pub fn job_is_idle(&self) -> bool {
        !self.job_is_loading()
    }

    #[func]
    pub fn job_is_loading(&self) -> bool {
        self.status() == Status::Loading
    }

    #[func]
    pub fn job_is_ready(&self) -> bool {
        self.status() == Status::Ready
    }

    #[func]
    pub fn job_is_failed(&self) -> bool {
        self.status() == Status::Failed
    }

    fn status(&self) -> Status {
        self.session
            .as_ref()
            .map_or(Status::Failed, |session| session.job.status())
    }

    #[func]
    pub fn job_error(&self) -> GString {
        self.session
            .as_ref()
            .and_then(|session| session.job.error())
            .map_or_else(GString::new, |reason| GString::from(reason.as_str()))
    }

    #[func]
    pub fn job_progress(&self) -> f64 {
        self.session
            .as_ref()
            .map_or(1.0, |session| session.job.progress())
    }

    #[func]
    pub fn set_camera(&mut self, camera: Gd<Camera3D>) {
        self.camera = Some(camera);
        self.sync_camera();
    }

    #[func]
    pub fn set_render_mode(&mut self, mode: i32) {
        let Some(render_mode) = Self::render_mode_from_code(mode) else {
            godot_error!("atlas_rt: render mode {mode} unsupported");
            return;
        };

        self.render_mode = render_mode;
        self.sync_composite_mode();
    }

    fn sync_composite_mode(&self) {
        self.set_composite_parameter(
            ATLAS_MODE_UNIFORM,
            &Self::render_mode_code(self.render_mode).to_variant(),
        );
    }

    #[func]
    pub fn load_world(&mut self, path: GString) -> bool {
        self.start_world("load_world", |job, version| {
            job.load(Self::source(&path), version)
        })
    }

    #[func]
    pub fn generate_world(&mut self, seed: i64, extent: Vector3i) -> bool {
        self.start_world("generate_world", |job, version| {
            job.generate(Self::generation_params(seed, extent), version)
        })
    }

    #[func]
    pub fn sand_ball_world(&mut self) -> bool {
        self.start_world("sand_ball_world", WorldUpdateJob::sand_ball)
    }

    #[func]
    pub fn clear_world(&mut self) -> bool {
        self.start_world("clear_world", WorldUpdateJob::clear)
    }

    #[func]
    pub fn submit_microchunk(
        &mut self,
        coords: Vector3i,
        mask: PackedByteArray,
        materials: PackedByteArray,
    ) -> bool {
        let edit = Self::validate_edit(coords, &mask, &materials);

        self.submit_edits(edit.map(|snapshot| vec![snapshot]))
    }

    #[func]
    pub fn submit_batch(&mut self, edits: Array<Variant>) -> bool {
        self.submit_edits(Self::validate_edits(&edits))
    }
}

#[cfg(test)]
mod tests {
    use godot::prelude::*;

    use crate::view::camera_view;

    fn near(actual: f32, expected: f32) -> bool {
        (actual - expected).abs() < 1.0e-4
    }

    fn screen_x(view: glam::Mat4, point: glam::Vec3) -> f32 {
        view.transform_point3(point).x
    }

    #[test]
    fn the_identity_camera_faces_neg_z() {
        let view = camera_view(Vector3::ZERO, Basis::IDENTITY).inverse();
        let forward = view.transform_vector3(glam::Vec3::Z);

        assert!(near(forward.z, -1.0));
    }

    #[test]
    fn the_identity_camera_rays_run_right_to_left_along_world_x() {
        let view = camera_view(Vector3::new(0.0, 300.0, 500.0), Basis::IDENTITY);

        assert!(screen_x(view, glam::Vec3::new(100.0, 300.0, 400.0)) < 0.0);
    }

    #[test]
    fn the_camera_rays_follow_the_godot_facing() {
        let origin = Vector3::new(-2.0, 5.0, 7.0);
        let basis = Basis::IDENTITY
            .rotated(Vector3::UP, 0.9)
            .rotated(Vector3::RIGHT, -0.4);

        let view_inverse = camera_view(origin, basis).inverse();
        let forward = view_inverse.transform_vector3(glam::Vec3::Z);
        let godot_forward = -glam::Vec3::new(
            basis.col_c().x.into(),
            basis.col_c().y.into(),
            basis.col_c().z.into(),
        );

        assert!(near(forward.x, godot_forward.x) && near(forward.z, godot_forward.z));

        let godot_up = glam::Vec3::new(
            basis.col_b().x.into(),
            basis.col_b().y.into(),
            basis.col_b().z.into(),
        );
        let up = view_inverse.transform_vector3(glam::Vec3::Y);

        assert!(near(up.y, godot_up.y));
    }

    #[test]
    fn the_view_keeps_the_camera_pose() {
        let origin = Vector3::new(3.0, 8.0, 40.0);
        let basis = Basis::IDENTITY.rotated(Vector3::UP, 0.7);

        let view_inverse = camera_view(origin, basis).inverse();

        assert!(near(view_inverse.w_axis.x, origin.x));
        assert!(near(view_inverse.w_axis.y, origin.y));
        assert!(near(view_inverse.w_axis.z, origin.z));
        assert!(near(view_inverse.w_axis.w, 1.0));
    }
}
