#[cfg(test)]
mod bench;

use std::mem;
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use glam::{IVec3, Vec3};
use tracing::{error, warn};

use atlas_rt::sim::{
    self, Activation, Handle, InputSample, ParityPolicy, PlayerProfile, PlayerState, Push,
};
use atlas_rt::world::World;
use atlas_rt::world::diff::batch::TrackedCoords;
use atlas_rt::world::diff::snapshot::MicroChunkSnapshot;
use atlas_rt::world::material::PhysicalMaterialTable;
use atlas_rt::world::rain::Emitter;

const READY_WAIT: Duration = Duration::from_secs(5);
const READY_POLL: Duration = Duration::from_millis(50);

const TICK_WAIT: Duration = Duration::from_secs(120);

pub struct Handover {
    pub(super) snapshots: Vec<MicroChunkSnapshot>,
    pub(super) tracked: TrackedCoords,
    pub(super) materials: PhysicalMaterialTable,
    pub(super) granular_cells: Option<Vec<IVec3>>,
    pub(super) emitter: Option<Emitter>,
}

#[allow(clippy::large_enum_variant)]
enum HostPhase {
    Pending(Handover),
    Waiting,
    Ready,
    Degraded,
}

pub struct SimHost {
    pub(super) handle: Handle,
    period: Duration,
    phase: HostPhase,
    previous: PlayerState,
    current: PlayerState,
    remainder: Duration,
    applied_at: Instant,
}

impl SimHost {
    pub fn spawn(
        world: Arc<RwLock<World>>,
        profile: PlayerProfile,
        handover: Handover,
    ) -> Result<Self> {
        let period = profile.tick_period();
        let handle = sim::spawn(world, profile, ParityPolicy::default())?;
        let idle = PlayerState {
            feet: Vec3::ZERO,
            grounded: false,
        };

        Ok(Self {
            handle,
            period,
            phase: HostPhase::Pending(handover),
            previous: idle,
            current: idle,
            remainder: Duration::ZERO,
            applied_at: Instant::now(),
        })
    }

    pub fn start(&mut self) {
        let Handover {
            snapshots,
            tracked,
            materials,
            granular_cells,
            emitter,
        } = match mem::replace(&mut self.phase, HostPhase::Waiting) {
            HostPhase::Pending(handover) => handover,
            phase @ (HostPhase::Waiting | HostPhase::Ready | HostPhase::Degraded) => {
                self.phase = phase;
                return;
            }
        };

        let world = mem::take(
            &mut *self
                .handle
                .world()
                .write()
                .unwrap_or_else(PoisonError::into_inner),
        );

        self.handle.activate(Activation {
            world,
            snapshots,
            tracked,
            materials,
            granular_cells,
            emitter,
        });
    }

    pub fn drive(
        &mut self,
        elapsed: Duration,
        sample: InputSample,
        forward: &mut impl FnMut(Vec<MicroChunkSnapshot>) -> Result<()>,
    ) -> Result<()> {
        let wait = match &self.phase {
            HostPhase::Pending(_) => return Ok(()),
            HostPhase::Waiting => true,
            HostPhase::Ready | HostPhase::Degraded => false,
        };

        self.handle.frame(elapsed, sample);

        if wait {
            self.wait_ready(forward)
        } else {
            self.drain(forward)
        }
    }

    pub fn advance(
        &mut self,
        ticks: u64,
        forward: &mut impl FnMut(Vec<MicroChunkSnapshot>) -> Result<()>,
    ) -> Result<()> {
        for _ in 0..ticks {
            self.handle.frame(self.period, InputSample::default());

            loop {
                match self.handle.recv_timeout(TICK_WAIT) {
                    Ok(push @ Push::Tick(_)) => {
                        self.apply(push, forward);

                        break;
                    }
                    Ok(push) => self.apply(push, forward),
                    Err(RecvTimeoutError::Timeout) => {
                        bail!("a tick did not report within {TICK_WAIT:?}");
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        bail!("the simulation thread stopped");
                    }
                }
            }
        }

        Ok(())
    }

    fn wait_ready(
        &mut self,
        forward: &mut impl FnMut(Vec<MicroChunkSnapshot>) -> Result<()>,
    ) -> Result<()> {
        let deadline = Instant::now()
            .checked_add(READY_WAIT)
            .unwrap_or_else(Instant::now);

        loop {
            if matches!(&self.phase, HostPhase::Ready) {
                return Ok(());
            }

            match self.handle.recv_timeout(READY_POLL) {
                Ok(push) => self.apply(push, forward),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        self.phase = HostPhase::Degraded;
                        bail!("the simulation never reported readiness");
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.phase = HostPhase::Degraded;
                    bail!("the simulation thread stopped");
                }
            }
        }
    }

    fn drain(
        &mut self,
        forward: &mut impl FnMut(Vec<MicroChunkSnapshot>) -> Result<()>,
    ) -> Result<()> {
        loop {
            match self.handle.try_recv() {
                Ok(push) => self.apply(push, forward),
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => bail!("the simulation thread stopped"),
            }
        }
    }

    #[must_use]
    pub fn ready(&self) -> bool {
        matches!(&self.phase, HostPhase::Ready)
    }

    #[must_use]
    pub fn frame_state(&self, now: Instant) -> PlayerState {
        if self.previous.feet == self.current.feet {
            return self.current;
        }

        let elapsed = now.saturating_duration_since(self.applied_at);
        let advanced = self.remainder.saturating_add(elapsed);
        let alpha = (advanced.as_secs_f32() / self.period.as_secs_f32()).clamp(0.0, 1.0);

        PlayerState {
            feet: self.previous.feet.lerp(self.current.feet, alpha),
            grounded: self.current.grounded,
        }
    }

    fn apply(
        &mut self,
        push: Push,
        forward: &mut impl FnMut(Vec<MicroChunkSnapshot>) -> Result<()>,
    ) {
        match push {
            Push::ActivationBatch(batch) => forward_batch(forward, batch),
            Push::Ready { player } => {
                self.previous = player;
                self.current = player;
                self.remainder = Duration::ZERO;
                self.applied_at = Instant::now();

                if matches!(&self.phase, HostPhase::Waiting | HostPhase::Degraded) {
                    self.phase = HostPhase::Ready;
                }
            }
            Push::Tick(tick) => {
                if let Some(batch) = tick.report.batch {
                    forward_batch(forward, batch);
                }

                if tick.report.discarded > 0 {
                    warn!(
                        "atlas_rt: dropped {} ticks past the catch-up cap",
                        tick.report.discarded
                    );
                }

                self.previous = self.current;
                self.current = tick.player;
                self.remainder = tick.remainder;
                self.applied_at = Instant::now();
            }
        }
    }
}

fn forward_batch(
    forward: &mut impl FnMut(Vec<MicroChunkSnapshot>) -> Result<()>,
    batch: Vec<MicroChunkSnapshot>,
) {
    if let Err(error) = forward(batch) {
        error!("atlas_rt: dropped a failed batch: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use glam::{IVec3, Vec3};

    use atlas_rt::sim::TickEnd;
    use atlas_rt::world::diff::edit::{VoxelChange, VoxelEdit, edit_world};

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(2);
    const SETTLE: Duration = Duration::from_millis(150);

    fn spawn_with(
        world: World,
        snapshots: Vec<MicroChunkSnapshot>,
        tracked: TrackedCoords,
    ) -> (SimHost, Arc<RwLock<World>>) {
        let world = Arc::new(RwLock::new(world));

        let host = SimHost::spawn(
            Arc::clone(&world),
            PlayerProfile::default(),
            Handover {
                snapshots,
                tracked,
                materials: PhysicalMaterialTable::default(),
                granular_cells: None,
                emitter: None,
            },
        )
        .unwrap_or_else(|error| panic!("the host must spawn: {error}"));

        (host, world)
    }

    fn period() -> Duration {
        PlayerProfile::default().tick_period()
    }

    fn ready_host() -> (SimHost, Arc<RwLock<World>>) {
        let (mut host, world) = spawn_with(World::default(), Vec::new(), TrackedCoords::default());

        host.start();
        host.drive(
            Duration::from_millis(1),
            InputSample::default(),
            &mut |_batch| Ok(()),
        )
        .unwrap_or_else(|error| panic!("the sim must report readiness: {error}"));

        (host, world)
    }

    fn take_tick(host: &SimHost) -> TickEnd {
        match host.handle.recv_timeout(TIMEOUT) {
            Ok(Push::Tick(tick)) => tick,
            Ok(push) => panic!("expected a tick, got {push:?}"),
            Err(error) => panic!("the sim must push: {error}"),
        }
    }

    #[derive(Default)]
    struct Collector {
        batches: Vec<Vec<MicroChunkSnapshot>>,
    }

    impl Collector {
        fn capture(&mut self) -> impl FnMut(Vec<MicroChunkSnapshot>) -> Result<()> + '_ {
            move |batch| {
                self.batches.push(batch);

                Ok(())
            }
        }
    }

    #[test]
    fn readiness_arrives_after_the_activation_batch() {
        let mut world = World::default();
        let loaded = edit_world(
            &mut world,
            &[VoxelEdit {
                position: IVec3::new(0, 0, 0),
                change: VoxelChange::Set(1),
            }],
            &TrackedCoords::default(),
        )
        .unwrap_or_else(|error| panic!("the load edit must apply: {error}"));

        let load_size = loaded.snapshots.len();
        let (mut host, _world) = spawn_with(world, loaded.snapshots, loaded.tracked);

        host.start();

        let mut collector = Collector::default();

        host.drive(
            Duration::from_millis(1),
            InputSample::default(),
            &mut collector.capture(),
        )
        .unwrap_or_else(|error| panic!("the sim must report readiness: {error}"));

        assert!(host.ready());
        assert_eq!(
            collector.batches.len(),
            1,
            "the activation batch reaches the renderer before readiness"
        );
        assert_eq!(
            collector.batches.first().map(Vec::len),
            Some(load_size),
            "the loader's snapshots ride the activation batch"
        );
    }

    #[test]
    fn a_frame_shorter_than_a_tick_pushes_nothing() {
        let (host, _world) = ready_host();

        host.handle
            .frame(period().div_f64(2.0), InputSample::default());

        thread::sleep(SETTLE);

        match host.handle.try_recv() {
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => panic!("the simulation thread stopped"),
            Ok(push) => panic!("expected no push from a sub-tick frame, got {push:?}"),
        }
    }

    #[test]
    fn a_tick_without_edits_advances_the_pose_and_pushes_no_batch() {
        let (mut host, _world) = ready_host();
        let before = host.frame_state(Instant::now());

        host.handle
            .frame(period(), InputSample::from_local(0.0, 0.0, 1.0, None));

        let tick = take_tick(&host);
        let feet = tick.player.feet;

        assert!(tick.report.batch.is_none(), "no edits means no batch");
        assert_ne!(feet, before.feet, "the forward sample moved the feet");

        let mut collector = Collector::default();

        host.apply(Push::Tick(tick), &mut collector.capture());

        assert!(collector.batches.is_empty());
        assert_eq!(
            host.frame_state(Instant::now() + period()).feet,
            feet,
            "the frame reaches the tick's own pose once alpha clamps at one"
        );
    }

    #[test]
    fn the_first_tick_interpolates_from_the_readiness_pose() {
        let (mut host, _world) = ready_host();

        let held = host.frame_state(Instant::now()).feet;

        host.handle
            .frame(period(), InputSample::from_local(0.0, 0.0, 1.0, None));

        let tick = take_tick(&host);
        let pose = tick.player.feet;

        assert!(
            tick.snap,
            "the sim flags the first update after activation, and readiness has already snapped it"
        );
        assert_ne!(held, pose, "the forward sample moved the feet");

        let stamped = Instant::now();

        host.apply(Push::Tick(tick), &mut |_batch| Ok(()));

        let first = host.frame_state(stamped).feet;

        assert_ne!(
            first, pose,
            "the first tick starts from the readiness pose instead of snapping to its own"
        );
        assert_ne!(
            first, held,
            "the sub-tick remainder starts the interpolation within the same frame"
        );

        assert_eq!(
            host.frame_state(stamped + period()).feet,
            pose,
            "alpha reaches one a tick after the push"
        );
    }

    #[test]
    fn a_later_tick_push_interpolates_between_the_two_tick_poses() {
        let (mut host, _world) = ready_host();

        let step = InputSample::from_local(0.0, 0.0, 1.0, None);

        host.handle.frame(period(), step);
        let first = take_tick(&host);
        let from = first.player.feet;
        host.apply(Push::Tick(first), &mut |_batch| Ok(()));

        host.handle.frame(period(), step);
        let second = take_tick(&host);
        let to = second.player.feet;

        assert!(!second.snap, "only the first push snaps");
        assert_ne!(from, to, "the forward sample moved the feet");

        let stamped = Instant::now();
        host.apply(Push::Tick(second), &mut |_batch| Ok(()));

        let between = host.frame_state(stamped).feet;

        const EPSILON: f32 = 0.00001;
        let low = from.min(to) - Vec3::splat(EPSILON);
        let high = from.max(to) + Vec3::splat(EPSILON);

        assert!(
            between.cmpge(low).all() && between.cmple(high).all(),
            "the feet stay between the two tick poses: {between:?}"
        );
        assert_ne!(
            between, to,
            "a push past the first one interpolates instead of snapping"
        );
    }

    #[test]
    fn the_push_after_activation_renders_one_pose_for_a_whole_tick() {
        let (host, _world) = ready_host();

        let early = host.frame_state(Instant::now()).feet;
        let late = host.frame_state(Instant::now() + period()).feet;

        assert_ne!(
            early,
            Vec3::ZERO,
            "the readiness reply replaced the host's idle pose"
        );
        assert_eq!(
            early, late,
            "activation is the only unbounded gap, so it holds one pose"
        );
    }

    #[test]
    fn a_command_commits_at_the_first_tick_that_runs() {
        let (mut host, world) = ready_host();
        let position = IVec3::new(0, 400, 500);

        host.handle.command(VoxelEdit {
            position,
            change: VoxelChange::Set(1),
        });

        host.handle.frame(period(), InputSample::default());

        let tick = take_tick(&host);

        assert!(
            tick.report.batch.is_some(),
            "the command's batch rides its tick"
        );

        let mut collector = Collector::default();

        host.apply(Push::Tick(tick), &mut collector.capture());

        assert_eq!(collector.batches.len(), 1, "the batch is forwarded once");

        let held = world
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get_voxel(&position);

        assert_eq!(held, Some(1), "the command landed in the World");
    }
}
