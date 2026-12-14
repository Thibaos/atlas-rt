use std::sync::Arc;

use atlas_rt::world::diff::batch::{self};
use atlas_rt::world::diff::edit::{MicroChunkEdit, VoxelEdit, edit_world};
use atlas_rt::world::generation::GenerationParams;
use atlas_rt::world::load::job::{Finished, Refusal, WorldUpdateJob};
use atlas_rt::world::load::supply::WorldSource;
use atlas_rt::world::micro::{MICRO_BYTES, MicroChunk};
use godot::classes::{Engine, ProjectSettings, ShaderMaterial, Texture2Drd};
use godot::prelude::*;

use atlas_rt::render::{
    context::RenderContext,
    embedded::EmbeddedPipeline,
    output::delivery::{DeviceMemory, SLOT_COUNT},
    pipeline::task::{DEFAULT_AO_SAMPLES, RenderMode},
};

use crate::view::api::{AtlasRtView, Session};
use crate::view::{ATLAS_FRAME_UNIFORM, REJECT, camera_view};

const RENDER_MODES: [RenderMode; 3] = [RenderMode::Voxel, RenderMode::Hull, RenderMode::Normal];

impl AtlasRtView {
    pub(super) fn create_session(&self) -> Result<Session, String> {
        let gpu =
            RenderContext::new_headless().map_err(|err| format!("initialization failed: {err}"))?;
        let extent = match self.viewport_extent() {
            [0, 0] => [1280, 720],
            extent => extent,
        };
        let pipeline = EmbeddedPipeline::new(&gpu, extent, DEFAULT_AO_SAMPLES)
            .map_err(|err| format!("pipeline init failed: {err}"))?;

        Ok(Session {
            gpu,
            pipeline,
            job: WorldUpdateJob::new(),
            published: None,
        })
    }

    pub(super) fn sync_camera(&mut self) {
        let Some(camera) = &self.camera else {
            return;
        };

        if !camera.is_instance_valid() {
            self.camera = None;

            return;
        }

        let transform = camera.get_global_transform();
        self.origin = transform.origin;
        self.basis = transform.basis;
    }

    pub(super) fn match_viewport_size(&mut self) {
        self.to_gd().set_size(self.to_gd().get_viewport_rect().size);
    }

    pub(super) fn render_mode_from_code(code: i32) -> Option<RenderMode> {
        RENDER_MODES.get(usize::try_from(code).ok()?).copied()
    }

    pub(super) const fn render_mode_code(mode: RenderMode) -> i32 {
        mode as i32
    }

    pub(super) fn view_matrix(&self) -> glam::Mat4 {
        camera_view(self.origin, self.basis)
    }

    pub(super) fn viewport_extent(&self) -> [u32; 2] {
        self.to_gd().get_viewport().map_or([0, 0], |viewport| {
            let size = viewport.get_visible_rect().size;

            [size.x.max(0.0) as u32, size.y.max(0.0) as u32]
        })
    }

    pub(super) fn suppress_display(&mut self) {
        self.wrapped_texture = None;
        self.to_gd().set_visible(false);
    }

    pub(super) fn source(path: &GString) -> WorldSource {
        WorldSource::file(
            ProjectSettings::singleton()
                .globalize_path(path)
                .to_string(),
            path.to_string(),
        )
    }

    pub(super) fn report_refusal(entry: &str, refusal: Refusal) {
        let reason = match refusal {
            Refusal::Busy => "a job is already in flight",
        };

        godot_error!("atlas_rt: {entry} refused: {reason}");
    }

    pub(super) fn start_world(
        &mut self,
        entry: &str,
        start: impl FnOnce(&mut WorldUpdateJob, u64) -> Result<(), Refusal>,
    ) -> bool {
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        let version = session.pipeline.batch_version();

        if let Err(refusal) = start(&mut session.job, version) {
            Self::report_refusal(entry, refusal);
            return false;
        }

        self.suppress_display();
        true
    }

    pub(super) fn poll_job(&mut self) {
        match self.session.as_mut().and_then(|session| session.job.poll()) {
            Some(Finished::Loaded) => self.plan_load(),
            Some(Finished::Cleared) => self.plan_clear(),
            Some(Finished::Failed) | None => {}
        }
    }

    fn plan_load(&mut self) {
        let Some(loaded) = self
            .session
            .as_ref()
            .and_then(|session| session.job.take_loaded())
        else {
            return;
        };

        let planned = batch::plan_load(loaded.snapshots, &self.world_chunks);

        if let Err(err) = self.upload_palette(loaded.palette) {
            self.fail_job(format!("palette upload failed: {err}"));

            return;
        }

        if !self.submit_world_change(planned) {
            self.fail_job(String::from("the edit queue rejected the world"));

            return;
        }

        self.world = Some(loaded.world);
    }

    fn plan_clear(&mut self) {
        if self.world_chunks.is_empty() {
            if let Some(session) = self.session.as_mut() {
                session.job.no_world();
            }

            self.world = None;

            return;
        }

        let planned = batch::plan_clear(&self.world_chunks);

        if !self.submit_world_change(planned) {
            self.fail_job(String::from("the edit queue rejected the clear"));

            return;
        }

        self.world = None;
    }

    fn fail_job(&mut self, reason: String) {
        godot_error!("atlas_rt: load failed: {reason}");

        if let Some(session) = self.session.as_mut() {
            session.job.fail(reason);
        }
    }

    fn upload_palette(&self, palette: [glam::Vec4; 256]) -> Result<(), String> {
        let Some(session) = self.session.as_ref() else {
            return Ok(());
        };

        session
            .pipeline
            .upload_palette(&session.gpu, palette.map(|color| color.to_array()))
            .map_err(|error| format!("{error:#}"))
    }

    fn submit_world_change(&mut self, planned: batch::Batch) -> bool {
        let Some(session) = self.session.as_ref() else {
            return false;
        };

        if session
            .pipeline
            .input()
            .submit_batch(planned.snapshots)
            .is_err()
        {
            return false;
        }

        self.world_chunks = planned.tracked;

        session.job.record(session.pipeline.applied_generation());
        session.job.taken();

        true
    }

    pub(super) fn settle_job(&mut self, version: u64, generation: u64) {
        let settled = self.session.as_ref().is_some_and(|session| {
            session.job.resident(generation) && session.job.admitted(version)
        });

        if settled && let Some(session) = self.session.as_mut() {
            session.job.arrive();
        }
    }

    pub(super) fn probe_backend(
        gpu: &RenderContext,
        pipeline: &EmbeddedPipeline,
    ) -> Result<(), String> {
        let mut bridge = Self::bridge()?;

        let memory = pipeline
            .slot_memory(gpu, 0)
            .map_err(|err| format!("slot memory failed: {err:#}"))?;

        let extent = pipeline.extent();

        Self::create_bridge_image(&mut bridge, SLOT_COUNT, &memory, extent)?;

        bridge.call("release_all", &[]);

        Ok(())
    }

    fn bridge() -> Result<Gd<Object>, String> {
        Engine::singleton()
            .get_singleton("VulkanHooksBridge")
            .ok_or_else(|| {
                String::from("VulkanHooksBridge singleton missing (engine module not loaded?)")
            })
    }

    fn create_bridge_image(
        bridge: &mut Gd<Object>,
        slot: usize,
        memory: &Arc<DeviceMemory>,
        extent: [u32; 2],
    ) -> Result<Rid, String> {
        let handle = atlas_rt::render::output::delivery::export_win32_handle(memory)
            .map_err(|error| format!("memory export failed: {error:#}"))?;

        let alloc_size = memory.allocation_size();
        let type_index = memory.memory_type_index();

        let variant = bridge.call(
            "create_image",
            &[
                Variant::from(slot as i64),
                Variant::from(handle as i64),
                Variant::from(alloc_size as i64),
                Variant::from(i64::from(type_index)),
                Variant::from(i64::from(extent[0])),
                Variant::from(i64::from(extent[1])),
            ],
        );

        let rid = variant
            .try_to::<Rid>()
            .map_err(|_| String::from("bridge returned no texture rid"))?;

        rid.is_valid()
            .then_some(rid)
            .ok_or_else(|| String::from("bridge texture rid invalid"))
    }

    pub(super) fn hand_off_zero_copy(&mut self, slot: usize) -> Result<(), String> {
        let session = self.session.as_ref().ok_or("no pipeline")?;
        let memory = session
            .pipeline
            .slot_memory(&session.gpu, slot)
            .map_err(|err| format!("slot memory failed: {err}"))?;
        let mut bridge = Self::bridge()?;
        let rid = Self::create_bridge_image(&mut bridge, slot, &memory, session.pipeline.extent())?;

        let wrapped = self.wrapped_texture.get_or_insert_with(Texture2Drd::new_gd);

        wrapped.set_texture_rd_rid(rid);

        let frame = wrapped.clone();

        self.to_gd().set_visible(true);
        self.set_composite_parameter(ATLAS_FRAME_UNIFORM, &frame.to_variant());

        Ok(())
    }

    pub(super) fn set_composite_parameter(&self, uniform: &str, value: &Variant) {
        let Some(material) = self.base().get_material() else {
            return;
        };

        let Ok(mut shader) = material.try_cast::<ShaderMaterial>() else {
            return;
        };

        shader.set_shader_parameter(uniform, value);
    }

    pub(super) fn submit_edits(&mut self, edits: Result<Vec<MicroChunkEdit>, String>) -> bool {
        if self.session.is_none() {
            return false;
        }

        match self.try_submit_edits(edits) {
            Ok(()) => true,
            Err(reason) => {
                godot_error!("{}{}", REJECT, reason);
                false
            }
        }
    }

    fn try_submit_edits(
        &mut self,
        edits: Result<Vec<MicroChunkEdit>, String>,
    ) -> Result<(), String> {
        let chunks = edits?;
        let world = self
            .world
            .as_mut()
            .ok_or_else(|| String::from("no world is loaded"))?;
        let mut voxel_edits: Vec<VoxelEdit> = Vec::new();

        for chunk in &chunks {
            voxel_edits.extend(chunk.diff(world).map_err(|err| err.to_string())?);
        }

        let planned =
            edit_world(world, &voxel_edits, &self.world_chunks).map_err(|err| err.to_string())?;
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| String::from("the edit queue rejected the batch"))?;
        session
            .pipeline
            .input()
            .submit_batch(planned.snapshots)
            .map_err(|_| String::from("the edit queue rejected the batch"))?;

        self.world_chunks = planned.tracked;

        Ok(())
    }

    pub(super) fn validate_edits(edits: &Array<Variant>) -> Result<Vec<MicroChunkEdit>, String> {
        edits
            .iter_shared()
            .enumerate()
            .map(|(index, edit)| {
                let fields = edit
                    .try_to::<VarDictionary>()
                    .map_err(|_| format!("edit {index} is not a Dictionary"))?;
                let coords = Self::read_field::<Vector3i>(&fields, index, "coords")?;
                let mask = Self::read_field::<PackedByteArray>(&fields, index, "mask")?;
                let materials = Self::read_field::<PackedByteArray>(&fields, index, "materials")?;

                Self::validate_edit(coords, &mask, &materials)
            })
            .collect()
    }

    fn read_field<T: FromGodot>(
        fields: &VarDictionary,
        index: usize,
        name: &str,
    ) -> Result<T, String> {
        fields
            .get(name)
            .ok_or_else(|| format!("edit {index} has no {name}"))?
            .try_to::<T>()
            .map_err(|_| format!("edit {index} field {name} has the wrong type"))
    }

    pub(super) const fn generation_params(seed: i64, extent: Vector3i) -> GenerationParams {
        GenerationParams::new(
            seed.cast_unsigned(),
            glam::IVec3::new(extent.x, extent.y, extent.z),
        )
    }

    pub(super) fn validate_edit(
        coords: Vector3i,
        mask: &PackedByteArray,
        materials: &PackedByteArray,
    ) -> Result<MicroChunkEdit, String> {
        let origin = glam::IVec3::new(coords.x, coords.y, coords.z);

        let mask_bytes: [u8; MICRO_BYTES] = mask
            .as_slice()
            .try_into()
            .map_err(|_| format!("mask has {} bytes; expected {MICRO_BYTES}", mask.len()))?;

        let chunk =
            MicroChunk::new(mask_bytes, materials.to_vec()).map_err(|error| error.to_string())?;

        Ok(MicroChunkEdit { origin, chunk })
    }
}

#[cfg(test)]
mod tests {
    use atlas_rt::world::{
        World,
        diff::{
            batch::TrackedCoords,
            edit::{MicroChunkEdit, VoxelChange, VoxelEdit, edit_world},
        },
        micro::{MICRO_BYTES, MicroChunk},
    };
    use glam::IVec3;
    use godot::builtin::Vector3i;

    const ORIGIN: IVec3 = IVec3::ZERO;

    fn chunk(origin: IVec3, mask: [u8; MICRO_BYTES], materials: Vec<u8>) -> MicroChunkEdit {
        MicroChunkEdit {
            origin,
            chunk: MicroChunk::new(mask, materials).expect("the fixture's count matches"),
        }
    }

    fn mask_for(indices: &[u32]) -> [u8; MICRO_BYTES] {
        let mut mask = [0u8; MICRO_BYTES];

        for index in indices {
            if let Some(byte) = mask.get_mut((*index / 8) as usize) {
                *byte |= 1u8 << (index % 8);
            }
        }

        mask
    }

    fn cell_position(index: u32) -> IVec3 {
        IVec3::new(
            (index % 8) as i32,
            ((index / 8) % 8) as i32,
            (index / 64) as i32,
        )
    }

    fn set_edit(position: IVec3, material: u8) -> VoxelEdit {
        VoxelEdit {
            position,
            change: VoxelChange::Set(material),
        }
    }

    fn world_at(origin: IVec3, cells: &[(u32, u8)]) -> World {
        let mut world = World::default();
        let edits: Vec<VoxelEdit> = cells
            .iter()
            .map(|(index, material)| set_edit(origin + cell_position(*index), *material))
            .collect();

        if edit_world(&mut world, &edits, &TrackedCoords::default()).is_err() {
            panic!("the fixture edit must apply");
        }

        world
    }

    fn world_with(cells: &[(u32, u8)]) -> World {
        world_at(ORIGIN, cells)
    }

    #[test]
    fn a_zero_mask_clears_every_occupied_cell() {
        let world = world_with(&[(0, 3), (7, 4), (511, 5)]);

        let edits = must(chunk(ORIGIN, [0u8; MICRO_BYTES], Vec::new()).diff(&world));

        assert_eq!(
            edits,
            vec![
                VoxelEdit {
                    position: cell_position(0),
                    change: VoxelChange::Clear,
                },
                VoxelEdit {
                    position: cell_position(7),
                    change: VoxelChange::Clear,
                },
                VoxelEdit {
                    position: cell_position(511),
                    change: VoxelChange::Clear,
                },
            ],
            "cell index order, one clear per occupied cell"
        );
    }

    #[test]
    fn a_chunk_identical_to_the_world_produces_no_edits() {
        let world = world_with(&[(0, 9), (64, 2)]);

        let edits = must(chunk(ORIGIN, mask_for(&[0, 64]), vec![9, 2]).diff(&world));

        assert!(edits.is_empty());
    }

    #[test]
    fn a_material_change_emits_set_for_that_cell_only() {
        let world = world_with(&[(0, 9), (1, 4)]);

        let edits = must(chunk(ORIGIN, mask_for(&[0, 1]), vec![9, 7]).diff(&world));

        assert_eq!(
            edits,
            vec![VoxelEdit {
                position: cell_position(1),
                change: VoxelChange::Set(7),
            }]
        );
    }

    #[test]
    fn cells_the_world_lacks_emit_set() {
        let edits = must(chunk(ORIGIN, mask_for(&[3]), vec![6]).diff(&World::default()));

        assert_eq!(
            edits,
            vec![VoxelEdit {
                position: cell_position(3),
                change: VoxelChange::Set(6),
            }]
        );
    }

    #[test]
    fn materials_are_walked_in_mask_bit_order() {
        let indices = [0, 7, 64, 511];

        let edits =
            must(chunk(ORIGIN, mask_for(&indices), vec![1, 2, 3, 4]).diff(&World::default()));

        assert_eq!(
            edits,
            vec![
                VoxelEdit {
                    position: cell_position(0),
                    change: VoxelChange::Set(1),
                },
                VoxelEdit {
                    position: cell_position(7),
                    change: VoxelChange::Set(2),
                },
                VoxelEdit {
                    position: cell_position(64),
                    change: VoxelChange::Set(3),
                },
                VoxelEdit {
                    position: cell_position(511),
                    change: VoxelChange::Set(4),
                },
            ]
        );
    }

    #[test]
    fn an_off_origin_chunk_diffs_against_its_own_cells() {
        let origin = IVec3::new(8, -16, 24);
        let world = world_at(origin, &[(0, 1)]);

        let edits = must(chunk(origin, mask_for(&[0]), vec![5]).diff(&world));

        assert_eq!(
            edits,
            vec![VoxelEdit {
                position: origin + cell_position(0),
                change: VoxelChange::Set(5),
            }]
        );
    }

    fn must<T>(result: Result<T, impl std::fmt::Display>) -> T {
        match result {
            Ok(value) => value,
            Err(err) => panic!("{err}"),
        }
    }

    fn assert_queue_matches_world(
        input: &atlas_rt::render::region::queue::RendererInput,
        world: &World,
    ) {
        let expected = must(atlas_rt::world::diff::snapshot::emit_snapshots(world));
        let want = must(atlas_rt::render::region::pack::pack_regions(&expected));
        let got = must(input.packed_regions());

        assert_eq!(got.len(), want.len(), "resident region count");

        for (got, want) in got.iter().zip(&want) {
            assert_eq!(got.region_index, want.region_index);
            assert!(got.blocks == want.blocks, "region blocks differ");
            assert_eq!(got.aabbs, want.aabbs, "region aabbs");
        }
    }

    #[test]
    fn a_chunk_submission_leaves_the_queue_and_the_world_in_agreement() {
        use atlas_rt::render::region::queue::RendererInput;
        use atlas_rt::world::diff::batch::TrackedCoords;
        use atlas_rt::world::diff::edit::edit_world;

        let mut world = world_with(&[(0, 1), (7, 2), (64, 3)]);
        let input = must(RendererInput::new());
        let origin = ORIGIN;

        let edits = must(chunk(origin, mask_for(&[0, 7, 64, 100]), vec![1, 2, 3, 9]).diff(&world));

        let batch = must(edit_world(&mut world, &edits, &TrackedCoords::default()));
        must(input.submit_batch(batch.snapshots));
        must(input.wait_until_idle());

        assert_queue_matches_world(&input, &world);
    }

    #[test]
    fn a_zero_mask_submission_empties_the_chunk_and_leaves_the_rest_resident() {
        use atlas_rt::render::region::queue::RendererInput;
        use atlas_rt::world::diff::batch::TrackedCoords;
        use atlas_rt::world::diff::edit::edit_world;

        let mut world = world_with(&[(0, 1), (7, 2)]);
        let neighbour = IVec3::new(8, 0, 0);
        let neighbour_edits = vec![set_edit(neighbour + cell_position(0), 4)];

        let batch = must(edit_world(
            &mut world,
            &neighbour_edits,
            &TrackedCoords::default(),
        ));

        let input = must(RendererInput::new());
        let mut tracked = batch.tracked;

        must(input.submit_batch(batch.snapshots));
        must(input.wait_until_idle());

        let edits = must(chunk(ORIGIN, [0u8; MICRO_BYTES], Vec::new()).diff(&world));
        let batch = must(edit_world(&mut world, &edits, &tracked));
        tracked = batch.tracked;

        must(input.submit_batch(batch.snapshots));
        must(input.wait_until_idle());

        assert!(
            !tracked.contains(&ORIGIN),
            "the emptied chunk leaves the tracked set"
        );
        assert!(tracked.contains(&neighbour), "the neighbour stays resident");
        assert_queue_matches_world(&input, &world);
    }

    #[test]
    fn a_seed_and_extent_become_the_jobs_parameters() {
        use crate::view::api::AtlasRtView as View;

        let params = View::generation_params(0x5EED, Vector3i::new(64, 1, 128));

        assert_eq!(params.seed, 0x5EED);
        assert_eq!(params.extent, IVec3::new(64, 1, 128));
    }

    #[test]
    fn a_negative_seed_names_one_world_by_its_bits() {
        use crate::view::api::AtlasRtView as View;

        let params = View::generation_params(-1, Vector3i::new(8, 1, 8));

        assert_eq!(params.seed, u64::MAX);
    }

    #[test]
    fn render_mode_codes_round_trip() {
        use crate::view::api::AtlasRtView as View;
        use atlas_rt::render::pipeline::task::RenderMode;

        for (code, mode) in [
            (0, RenderMode::Voxel),
            (1, RenderMode::Hull),
            (2, RenderMode::Normal),
        ] {
            assert_eq!(View::render_mode_from_code(code), Some(mode));
            assert_eq!(View::render_mode_code(mode), code);
        }

        assert_eq!(View::render_mode_from_code(-1), None);
        assert_eq!(View::render_mode_from_code(3), None);
    }
}
