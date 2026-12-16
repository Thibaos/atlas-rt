pub mod benchmark;
pub mod capture;
mod input;
pub mod launch;
mod player;
mod sim_host;
mod startup;

use std::{
    sync::{Arc, PoisonError, RwLock},
    time::{Duration, Instant},
};

use anyhow::Context;
use glam::{Mat4, Vec4, camera::lh::proj::vulkan::perspective};

use tracing::error;
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::{DeviceEvent, ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    window::{Window, WindowAttributes},
};

use atlas_rt::{
    render::{
        context::RenderContext,
        pipeline::{
            DEFAULT_FOV, FrameInput, FramePipeline, Overlay, PROJ_FAR, PROJ_NEAR,
            task::RenderMode,
        },
    },
    sim::PlayerProfile,
    world::{
        World,
        diff::{
            batch::TrackedCoords,
            edit::{VoxelChange, VoxelEdit, edit_world},
        },
        raycast::{VoxelHit, screen_center_ray},
    },
};

use input::{Input, InputKey};
use launch::Launch;
use player::PlayerController;
use sim_host::SimHost;
use startup::{Startup, supply_world};

struct WindowRenderer {
    window: Arc<Window>,
    pipeline: FramePipeline,
}

const FPS_WINDOW: Duration = Duration::from_millis(500);

struct FpsMeter {
    frames: u32,
    since: Instant,
    overlay: Overlay,
}

impl FpsMeter {
    fn new(now: Instant) -> Self {
        Self {
            frames: 0,
            since: now,
            overlay: Overlay::from_fps(0),
        }
    }

    fn frame(&mut self, now: Instant) -> Overlay {
        self.frames = self.frames.saturating_add(1);
        let elapsed = now.saturating_duration_since(self.since);

        if elapsed < FPS_WINDOW {
            return self.overlay;
        }

        let fps = f64::from(self.frames) / elapsed.as_secs_f64();
        let fps = fps.round().clamp(0.0, 9999.0) as u32;

        self.overlay = Overlay::from_fps(fps);
        self.frames = 0;
        self.since = now;

        self.overlay
    }
}

pub struct App {
    pub gpu: RenderContext,

    delta_time: Duration,
    frame_started: Instant,
    focused: bool,
    fps_meter: FpsMeter,

    palette: [Vec4; 256],
    ao_samples: u32,
    render_mode: RenderMode,
    world: Arc<RwLock<World>>,
    tracked: TrackedCoords,
    profile: PlayerProfile,
    sim: Option<SimHost>,
    free_camera: bool,

    player_controller: PlayerController,
    player_input: Input,

    window_renderer: Option<WindowRenderer>,

    resize_pending: bool,
}

impl App {
    pub fn new(event_loop: &EventLoop<()>, launch: Launch) -> anyhow::Result<Self> {
        let Launch {
            request,
            ao_samples,
            render_mode,
            free_camera,
            no_sim,
            ..
        } = launch;

        let gpu = RenderContext::new(event_loop)?;

        let Startup {
            world,
            palette,
            profile,
            handover,
        } = supply_world(&request)?;
        let tracked = handover.tracked.clone();

        let sim = (!no_sim)
            .then(|| SimHost::spawn(Arc::clone(&world), profile, handover))
            .transpose()?;

        Ok(Self {
            gpu,

            delta_time: Duration::ZERO,
            frame_started: Instant::now(),
            focused: false,
            fps_meter: FpsMeter::new(Instant::now()),

            player_controller: PlayerController::default(),
            player_input: Input::default(),

            palette,
            ao_samples,
            render_mode,
            world,
            tracked,
            profile,
            sim,
            free_camera,

            window_renderer: None,

            resize_pending: false,
        })
    }

    #[allow(clippy::obfuscated_if_else)]
    pub fn toggle_capture_mouse(&mut self) -> anyhow::Result<()> {
        let window = &self
            .window_renderer
            .as_ref()
            .context("app window is not available")?
            .window;

        let grab = (!self.focused)
            .then_some(winit::window::CursorGrabMode::Confined)
            .unwrap_or(winit::window::CursorGrabMode::None);
        window.set_cursor_grab(grab)?;
        window.set_cursor_visible(self.focused);
        self.focused = !self.focused;

        Ok(())
    }

    fn drive_simulation(&mut self) {
        let elapsed = self.delta_time;

        let Self {
            sim,
            window_renderer,
            player_controller,
            player_input,
            ..
        } = self;

        let Some(sim) = sim.as_mut() else {
            return;
        };
        let Some(renderer) = window_renderer.as_ref() else {
            return;
        };

        let sample = input::sample(player_controller.yaw(), player_input);

        let mut forward = |batch| renderer.pipeline.input().submit_batch(batch);

        if let Err(e) = sim.drive(elapsed, sample, &mut forward) {
            error!("{e:?}");
        }
    }

    fn next_player_view(&mut self) -> Mat4 {
        if self.focused {
            self.player_controller
                .rotate(self.player_input.mouse_motion);
        }

        let held = self
            .sim
            .as_ref()
            .filter(|sim| sim.ready())
            .map(|sim| sim.frame_state(Instant::now()));

        match held.filter(|_| !self.free_camera) {
            Some(state) => self
                .player_controller
                .place_eye(state.feet, self.profile.eye_offset),
            None => self
                .player_controller
                .fly_movement(self.delta_time, &self.player_input),
        }

        self.player_controller.view()
    }

    fn dig(&mut self) {
        let Some(hit) = self.center_hit() else {
            return;
        };

        let edit = VoxelEdit {
            position: hit.voxel,
            change: VoxelChange::Clear,
        };

        if let Some(sim) = self.sim.as_ref() {
            sim.handle.command(edit);

            return;
        }

        self.apply_direct_edit(edit);
    }

    fn center_hit(&mut self) -> Option<VoxelHit> {
        let extent = self.window_renderer.as_ref()?.window.inner_size();

        if extent.width == 0 || extent.height == 0 {
            return None;
        }

        let aspect = extent.width as f32 / extent.height as f32;
        let proj = perspective(DEFAULT_FOV, aspect, PROJ_NEAR, PROJ_FAR);
        let view = self.player_controller.view();
        let ray = screen_center_ray(proj.inverse(), view.inverse());

        self.world
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .raycast(ray)
    }

    fn apply_direct_edit(&mut self, edit: VoxelEdit) {
        let batch = {
            let mut world = self.world.write().unwrap_or_else(PoisonError::into_inner);

            match edit_world(&mut world, &[edit], &self.tracked) {
                Ok(batch) => batch,
                Err(e) => {
                    error!("{e:?}");
                    return;
                }
            }
        };

        self.tracked = batch.tracked;

        if let Some(renderer) = self.window_renderer.as_ref()
            && let Err(e) = renderer.pipeline.input().submit_batch(batch.snapshots)
        {
            error!("{e:?}");
        }
    }

    fn redraw(&mut self) {
        self.delta_time = self.frame_started.elapsed();
        self.frame_started = Instant::now();
        let fps_overlay = self.fps_meter.frame(self.frame_started);

        let resized = std::mem::take(&mut self.resize_pending);

        let extent = {
            let Some(renderer) = self.window_renderer.as_ref() else {
                return;
            };
            let size = renderer.window.inner_size();

            [size.width, size.height]
        };

        self.drive_simulation();

        let view = self.next_player_view();
        let overlay = fps_overlay.with_camera(view);
        let Some(renderer) = self.window_renderer.as_mut() else {
            return;
        };

        if let Err(e) = renderer.pipeline.run_frame(
            &self.gpu,
            &FrameInput {
                view,
                extent,
                fov: DEFAULT_FOV,
                resized,
                render_mode: self.render_mode,
                delta_time: self.delta_time.as_secs_f32(),
                overlay: Some(overlay),
            },
        ) {
            error!("{e:?}");
        }
    }

    fn mouse_button(&mut self, state: ElementState, button: MouseButton) {
        match (state, button) {
            (ElementState::Pressed, MouseButton::Right) => {
                if let Err(e) = self.toggle_capture_mouse() {
                    error!("{e:?}");
                }
            }
            (ElementState::Pressed, MouseButton::Left) if self.focused => self.dig(),
            _ => {}
        }
    }

    fn key_input(
        &mut self,
        key: &winit::keyboard::Key,
        state: ElementState,
        event_loop: &ActiveEventLoop,
    ) {
        let Some(key) = input::map_key(key) else {
            return;
        };

        match (state, key) {
            (ElementState::Pressed, InputKey::Close) => event_loop.exit(),
            (ElementState::Pressed, _) => {
                self.player_input.down.insert(key);
                self.player_input.jump |= key == InputKey::Up;
            }
            (ElementState::Released, _) => {
                self.player_input.down.remove(&key);
            }
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let window_attributes =
            WindowAttributes::default().with_inner_size(PhysicalSize::new(1920, 1080));

        match event_loop.create_window(window_attributes) {
            Ok(win) => {
                let window = Arc::new(win);

                let pipeline = {
                    let guard = self.world.read().unwrap_or_else(PoisonError::into_inner);

                    FramePipeline::new(
                        &self.gpu,
                        window.clone(),
                        self.palette,
                        self.ao_samples,
                        &guard,
                    )
                };

                match pipeline {
                    Ok(pipeline) => {
                        self.window_renderer = Some(WindowRenderer { window, pipeline });

                        if let Some(sim) = self.sim.as_mut() {
                            sim.start();
                        }
                    }
                    Err(e) => error!("{e:?}"),
                }
            }
            Err(e) => error!("{e:?}"),
        }
    }

    #[allow(clippy::wildcard_enum_match_arm)]
    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: winit::window::WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Resized(_) => {
                self.resize_pending = true;
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.mouse_button(state, button);
            }
            WindowEvent::MouseWheel {
                delta: MouseScrollDelta::LineDelta(_, y),
                ..
            } => {
                self.player_input.scroll_delta += y;
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.key_input(&event.logical_key, event.state, event_loop);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        self.player_input.clear();

        if let Some(renderer) = self.window_renderer.as_ref() {
            renderer.window.request_redraw();
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        if let DeviceEvent::MouseMotion { delta } = event {
            self.player_input.mouse_motion.0 += delta.0;
            self.player_input.mouse_motion.1 += delta.1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FPS_WINDOW, FpsMeter, Overlay};
    use std::time::{Duration, Instant};

    #[test]
    fn the_meter_reports_frames_per_second_at_the_end_of_the_window() {
        let start = Instant::now();
        let mut meter = FpsMeter::new(start);
        let mut overlay = Overlay::from_fps(0);

        for index in 1..=30 {
            overlay = meter.frame(start + Duration::from_millis(index * 16));
        }

        assert_eq!(overlay, Overlay::from_fps(0));

        overlay = meter.frame(start + FPS_WINDOW);

        assert_eq!(overlay, Overlay::from_fps(62));
    }
}
