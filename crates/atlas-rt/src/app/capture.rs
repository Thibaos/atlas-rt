use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use glam::{Mat4, Vec3};

use atlas_rt::{
    render::{
        capture::{self, FrameCapture},
        context::RenderContext,
        embedded::{EmbeddedPipeline, WrapTimes},
        pipeline::{DEFAULT_FOV, FrameInput},
    },
    sim::InputSample,
};

use crate::app::{
    PlayerController,
    launch::{CaptureRequest, Launch},
    sim_host::SimHost,
    startup::{Startup, supply_world},
};

const FRAMES_AFTER_SETTLE: u32 = 2;

pub(super) struct Prepared {
    pub(super) gpu: RenderContext,
    pub(super) pipeline: EmbeddedPipeline,
    pub(super) view: Mat4,
    pub(super) delta_time: f32,
}

fn look_at(eye: Vec3, target: Vec3) -> Mat4 {
    glam::camera::lh::view::look_at_mat4(eye, target, Vec3::Y)
}

pub(super) fn prepare(
    launch: &Launch,
    extent: [u32; 2],
    ticks: u64,
    requested_camera: Option<[Vec3; 2]>,
) -> anyhow::Result<Prepared> {
    let gpu = RenderContext::new_headless()?;
    let Startup {
        world,
        palette,
        profile,
        handover,
    } = supply_world(&launch.request)?;

    let pipeline = EmbeddedPipeline::new(&gpu, extent, launch.ao_samples)?;

    pipeline
        .upload_palette(&gpu, palette.map(|color| color.to_array()))
        .context("the capture's palette upload failed")?;

    let mut camera = PlayerController::default();

    if launch.no_sim {
        pipeline.input().submit_batch(handover.snapshots.to_vec())?;
    } else {
        let mut sim = SimHost::spawn(Arc::clone(&world), profile, handover)?;

        sim.start();

        let mut forward = |batch| pipeline.input().submit_batch(batch);

        sim.drive(Duration::ZERO, InputSample::default(), &mut forward)?;
        sim.advance(ticks, &mut forward)?;

        if !launch.free_camera {
            camera.place_eye(sim.frame_state(Instant::now()).feet, profile.eye_offset);
        }
    }

    pipeline.input().wait_until_idle()?;

    let view: Mat4 =
        requested_camera.map_or_else(|| camera.view(), |[eye, target]| look_at(eye, target));

    let delta_time = profile.tick_period().as_secs_f32();

    Ok(Prepared {
        gpu,
        pipeline,
        view,
        delta_time,
    })
}

pub fn run(launch: &Launch, request: &CaptureRequest) -> anyhow::Result<()> {
    let path = Path::new(&request.path);
    let Prepared {
        gpu,
        mut pipeline,
        view,
        delta_time,
    } = prepare(launch, request.extent, request.ticks, request.camera)?;

    let mut slot = 0usize;

    for _ in 0..FRAMES_AFTER_SETTLE {
        let published = pipeline.run_frame(
            &gpu,
            &FrameInput {
                view,
                extent: request.extent,
                fov: DEFAULT_FOV,
                resized: false,
                render_mode: launch.render_mode,
                delta_time,
                overlay: None,
            },
            &WrapTimes::default(),
        )?;

        if let Some(published) = published {
            slot = published.slot;
        }
    }

    let capture: FrameCapture = pipeline.capture(&gpu, slot, launch.render_mode)?;

    capture::save_png(path, &capture)?;

    Ok(())
}
