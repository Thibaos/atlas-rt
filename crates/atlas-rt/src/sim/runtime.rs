use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use glam::{IVec3, Vec2};
use tracing::error;

use crate::world::World;
use crate::world::diff::{
    batch::{TrackedCoords, plan_load},
    edit::{EditError, VoxelChange, VoxelEdit, edit_world},
    snapshot::MicroChunkSnapshot,
};
use crate::world::material::PhysicalMaterialTable;

use super::input::{InputSample, PlayerState};
use super::physics::queue::UpdateQueue;
use super::physics::rules::{self, ParityPolicy};
use super::physics::spawn::{floor_pose, pose};
use super::profile::PlayerProfile;

enum Message {
    Frame {
        elapsed: Duration,
        sample: InputSample,
    },
    Paused(bool),
    Command(VoxelEdit),
    Activation(Box<Activation>),
    Shutdown,
}

#[derive(Debug)]
pub struct Activation {
    pub world: World,
    pub snapshots: Vec<MicroChunkSnapshot>,
    pub tracked: TrackedCoords,
    pub materials: PhysicalMaterialTable,
    pub granular_cells: Option<Vec<IVec3>>,
    pub emitter: Option<crate::world::rain::Emitter>,
}

#[derive(Debug)]
pub enum Push {
    ActivationBatch(Vec<MicroChunkSnapshot>),
    Ready { player: PlayerState },
    Tick(TickEnd),
}

#[derive(Debug)]
pub struct TickEnd {
    pub player: PlayerState,
    pub remainder: Duration,
    pub snap: bool,
    pub report: UpdateReport,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Emission {
    pub emitted: usize,
    pub skipped: usize,
}

#[derive(Debug)]
pub struct UpdateReport {
    pub batch: Option<Vec<MicroChunkSnapshot>>,
    pub discarded: u64,
    pub processed: usize,
    pub queued: usize,
    pub emission: Emission,
    pub tick_time: Duration,
    pub commit_time: Duration,
}

pub fn spawn(
    world: Arc<RwLock<World>>,
    profile: PlayerProfile,
    parity: ParityPolicy,
) -> Result<Handle> {
    let (host, inbox) = mpsc::channel();
    let (pushes, outbox) = mpsc::channel();
    let shutdown = Arc::new(AtomicBool::new(false));

    let shared = Arc::clone(&world);
    let runtime = Runtime {
        world: shared,
        profile,
        parity,
        materials: PhysicalMaterialTable::default(),
        queue: UpdateQueue::default(),
        tracked: TrackedCoords::default(),
        commands: Vec::new(),
        rule_edits: Vec::new(),
        emitter: None,
        tick_count: 0,
        accumulated: Duration::ZERO,
        player: floor_pose(),
        controller: super::physics::controller::Controller::new(),
        movement: Vec2::ZERO,
        pushes,
        shutdown: Arc::clone(&shutdown),
        active: false,
        paused: false,
    };

    let thread = thread::Builder::new()
        .name(String::from("atlas-sim"))
        .spawn(move || runtime.run(&inbox))
        .context("failed to spawn the simulation thread")?;

    Ok(Handle {
        world,
        host,
        pushes: outbox,
        thread: Some(thread),
        shutdown,
    })
}

pub struct Handle {
    world: Arc<RwLock<World>>,
    host: mpsc::Sender<Message>,
    pushes: mpsc::Receiver<Push>,
    thread: Option<JoinHandle<()>>,
    shutdown: Arc<AtomicBool>,
}

impl Handle {
    #[must_use]
    pub const fn world(&self) -> &Arc<RwLock<World>> {
        &self.world
    }

    pub fn frame(&self, elapsed: Duration, sample: InputSample) {
        self.send(Message::Frame { elapsed, sample });
    }

    pub fn set_paused(&self, paused: bool) {
        self.send(Message::Paused(paused))
    }

    pub fn command(&self, edit: VoxelEdit) {
        self.send(Message::Command(edit))
    }

    pub fn activate(&self, activation: Activation) {
        self.send(Message::Activation(Box::new(activation)));
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Push, RecvTimeoutError> {
        self.pushes.recv_timeout(timeout)
    }

    pub fn try_recv(&self) -> Result<Push, TryRecvError> {
        self.pushes.try_recv()
    }

    fn send(&self, message: Message) {
        if self.host.send(message).is_err() {
            error!("atlas_rt: the simulation thread has stopped");
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);

        drop(self.host.send(Message::Shutdown));

        if self
            .thread
            .take()
            .is_some_and(|thread| thread.join().is_err())
        {
            error!("atlas_rt: the simulation thread panicked");
        }
    }
}

struct Runtime {
    world: Arc<RwLock<World>>,
    profile: PlayerProfile,
    parity: ParityPolicy,
    materials: PhysicalMaterialTable,
    queue: UpdateQueue,
    tracked: TrackedCoords,
    commands: Vec<VoxelEdit>,
    rule_edits: Vec<VoxelEdit>,
    emitter: Option<crate::world::rain::Emitter>,
    tick_count: u64,
    accumulated: Duration,
    player: PlayerState,
    controller: super::physics::controller::Controller,
    movement: Vec2,
    pushes: mpsc::Sender<Push>,
    shutdown: Arc<AtomicBool>,
    active: bool,
    paused: bool,
}

impl Runtime {
    #[expect(
        clippy::excessive_nesting,
        reason = "Frame coalescing nests its receive loop under the message loop"
    )]
    fn run(mut self, inbox: &mpsc::Receiver<Message>) {
        let mut deferred = None;

        while let Some(message) = deferred.take().or_else(|| inbox.recv().ok()) {
            if self.shutdown.load(Ordering::Acquire) {
                break;
            }

            match message {
                Message::Frame {
                    mut elapsed,
                    mut sample,
                } => {
                    while !self.shutdown.load(Ordering::Acquire) {
                        match inbox.try_recv() {
                            Ok(Message::Frame {
                                elapsed: next_elapsed,
                                sample: next_sample,
                            }) => {
                                elapsed = elapsed.saturating_add(next_elapsed);
                                sample.movement = next_sample.movement;
                                sample.jump_edge = sample.jump_edge.max(next_sample.jump_edge);
                            }
                            Ok(message) => {
                                deferred = Some(message);

                                break;
                            }
                            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                        }
                    }

                    self.on_frame(elapsed, sample);
                }
                Message::Paused(paused) => {
                    self.paused = paused;

                    if paused {
                        self.accumulated = Duration::ZERO;
                        self.controller.discard_jump();
                        self.movement = Vec2::ZERO;
                    }
                }
                Message::Command(command) => self.commands.push(command),
                Message::Activation(activation) => {
                    let activation = *activation;

                    if self.shutdown.load(Ordering::Acquire) {
                        return;
                    }

                    self.materials = activation.materials;
                    let outgoing = std::mem::take(&mut self.tracked);
                    let mut guard = self.world.write().unwrap_or_else(PoisonError::into_inner);

                    *guard = activation.world;
                    self.queue.seed(
                        &guard,
                        &self.materials,
                        activation.granular_cells.as_deref(),
                    );

                    let planned = plan_load(activation.snapshots, &outgoing);
                    let player = pose(&guard, self.profile, &self.materials, &self.queue);

                    drop(guard);

                    if self.shutdown.load(Ordering::Acquire) {
                        return;
                    }

                    self.tracked = planned.tracked;
                    self.tracked.extend(activation.tracked);
                    self.player = player;
                    self.emitter = activation.emitter;
                    self.tick_count = 0;
                    self.accumulated = Duration::ZERO;
                    self.controller = super::physics::controller::Controller::new();
                    self.active = true;

                    drop(self.pushes.send(Push::ActivationBatch(planned.snapshots)));
                    drop(self.pushes.send(Push::Ready { player }));
                }
                Message::Shutdown => break,
            }
        }
    }

    fn on_frame(&mut self, elapsed: Duration, sample: InputSample) {
        if !self.active || self.paused {
            return;
        }

        if let Some(edge) = sample.jump_edge {
            self.controller.buffer_jump(edge);
        }

        self.movement = sample.movement;

        self.accumulated = self.accumulated.saturating_add(elapsed);

        let period = self.profile.tick_period().as_nanos();
        let owed = self.accumulated.as_nanos() / period;
        let ticks = owed.min(5) as u32;
        let discarded = u64::try_from(owed - u128::from(ticks)).unwrap_or(u64::MAX);

        self.accumulated = Duration::from_nanos((self.accumulated.as_nanos() % period) as u64);

        for index in 0..ticks {
            if self.shutdown.load(Ordering::Acquire) {
                return;
            }

            let started = Instant::now();
            let guard = self.world.read().unwrap_or_else(PoisonError::into_inner);
            let mut queue = std::mem::take(&mut self.queue);

            {
                let field = super::physics::field::Field::new(&guard, &self.materials, &queue);

                self.controller.advance(
                    &field,
                    &mut self.player,
                    self.profile,
                    self.movement,
                    started,
                );
            }

            let (edits, processed) = rules::drain(&guard, &self.materials, &mut queue, self.parity);

            drop(guard);

            self.queue = queue;
            self.rule_edits = edits;
            let evaluated = started.elapsed();
            let (committed, batch, emission) = self.commit();

            let report = UpdateReport {
                batch,
                discarded: if index == 0 { discarded } else { 0 },
                processed,
                queued: self.queue.len(),
                emission,
                tick_time: evaluated,
                commit_time: committed,
            };

            self.tick_count += 1;

            drop(self.pushes.send(Push::Tick(TickEnd {
                player: self.player,
                remainder: self.accumulated,
                snap: index == 0 && self.tick_count == 1,
                report,
            })));
        }
    }

    fn commit(&mut self) -> (Duration, Option<Vec<MicroChunkSnapshot>>, Emission) {
        if self.rule_edits.is_empty() && self.commands.is_empty() && self.emitter.is_none() {
            return (Duration::ZERO, None, Emission::default());
        }

        let started = Instant::now();
        let shared = Arc::clone(&self.world);
        let mut merged = SnapshotFold::default();
        let emission;

        {
            let mut guard = shared.write().unwrap_or_else(PoisonError::into_inner);
            let rules = std::mem::take(&mut self.rule_edits);

            if !rules.is_empty()
                && let Err(error) = self.apply_edits(&mut guard, &rules, &mut merged, false)
            {
                self.queue.seed(&guard, &self.materials, None);
                debug_assert!(false, "a rule edit left the lattice: {error}");
                error!("atlas_rt: dropped a failed rule batch: {error}");
            }

            for command in std::mem::take(&mut self.commands) {
                if command.disagrees_with(&guard)
                    && let Err(error) = self.apply_edits(&mut guard, &[command], &mut merged, true)
                {
                    error!("atlas_rt: dropped a failed command batch: {error}");
                }
            }

            emission = if let Some(emitter) = self.emitter.as_ref() {
                let planted = emitted(self.tick_count, emitter);
                let mut emission = Emission::default();
                let edits: Vec<VoxelEdit> = planted
                    .into_iter()
                    .filter_map(|position| {
                        let occupied = guard.get_voxel(&position).is_some();

                        emission.skipped += occupied as usize;

                        (!occupied).then_some(VoxelEdit {
                            position,
                            change: VoxelChange::Set(
                                crate::world::vocabulary::Material::Sand.index(),
                            ),
                        })
                    })
                    .collect();

                if !edits.is_empty() {
                    match self.apply_edits(&mut guard, &edits, &mut merged, true) {
                        Ok(()) => emission.emitted = edits.len(),
                        Err(error) => error!("atlas_rt: dropped a failed rain batch: {error}"),
                    }
                }

                emission
            } else {
                Emission::default()
            };
        }

        let elapsed = started.elapsed();
        let pushed = (!merged.merged.is_empty()).then_some(merged.merged);

        (elapsed, pushed, emission)
    }

    fn apply_edits(
        &mut self,
        guard: &mut World,
        edits: &[VoxelEdit],
        merged: &mut SnapshotFold,
        wake_edited: bool,
    ) -> std::result::Result<(), EditError> {
        let batch = edit_world(guard, edits, &self.tracked)?;

        self.tracked = batch.tracked;
        merged.merge(batch.snapshots);

        if wake_edited {
            edits
                .iter()
                .flat_map(|edit| {
                    (0..4).map(move |height| edit.position.with_y(edit.position.y + height))
                })
                .filter(|cell| crate::world::grid::in_lattice(*cell))
                .for_each(|cell| self.queue.wake(cell));
        }

        Ok(())
    }
}

pub(super) fn emitted(tick: u64, emitter: &crate::world::rain::Emitter) -> Vec<IVec3> {
    let interval = emitter.interval.max(1);
    let phase = tick % interval;
    let mut ranked: Vec<(u64, usize)> = emitter
        .cells
        .iter()
        .enumerate()
        .filter_map(|(index, _)| {
            let cell = index as u64;

            (mix(cell) % interval == phase).then_some((mix(tick ^ mix(cell)), index))
        })
        .collect();

    ranked.sort_unstable();
    ranked.truncate(emitter.per_tick);

    ranked
        .into_iter()
        .map(|(_, index)| emitter.cells[index])
        .collect()
}

const fn mix(value: u64) -> u64 {
    let first = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let second = (first ^ (first >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);

    second ^ (second >> 31)
}

#[derive(Default)]
pub(super) struct SnapshotFold {
    pub(super) merged: Vec<MicroChunkSnapshot>,
    slots: rustc_hash::FxHashMap<IVec3, usize>,
}

impl SnapshotFold {
    pub(super) fn merge(&mut self, snapshots: Vec<MicroChunkSnapshot>) {
        for snapshot in snapshots {
            let coords = snapshot.global_coords;

            if let Some(&index) = self.slots.get(&coords) {
                self.merged[index] = snapshot;
            } else {
                self.slots.insert(coords, self.merged.len());
                self.merged.push(snapshot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::world::micro::MicroChunk;
    use crate::world::rain::Emitter;

    fn below(state: &mut u64, bound: u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;

        state.checked_rem(bound).unwrap_or_default()
    }

    fn snapshot(x: i32, z: i32, material: u8) -> MicroChunkSnapshot {
        let mut mask = [0u8; 64];

        if let Some(first) = mask.first_mut() {
            *first = 1;
        }

        MicroChunkSnapshot {
            global_coords: IVec3::new(x, 0, z),
            chunk: MicroChunk::new(mask, vec![material]).expect("one material, one cell"),
        }
    }

    fn merge_linear(merged: &mut Vec<MicroChunkSnapshot>, snapshots: Vec<MicroChunkSnapshot>) {
        for snapshot in snapshots {
            if let Some(slot) = merged
                .iter_mut()
                .find(|earlier| earlier.global_coords == snapshot.global_coords)
            {
                *slot = snapshot;
            } else {
                merged.push(snapshot);
            }
        }
    }

    #[test]
    fn a_chunk_touched_twice_keeps_its_last_snapshot() {
        let mut fold = SnapshotFold::default();

        fold.merge(vec![snapshot(0, 0, 1), snapshot(8, 0, 2)]);
        fold.merge(vec![snapshot(0, 0, 3)]);

        let merged = fold.merged;

        assert_eq!(merged.len(), 2, "the chunk reaches the renderer once");
        assert_eq!(
            merged.first().map(|snapshot| snapshot.global_coords),
            Some(IVec3::new(0, 0, 0))
        );
        assert_eq!(
            merged
                .first()
                .map(|snapshot| snapshot.chunk.materials().to_vec()),
            Some(vec![3]),
            "the later edit wins"
        );
        assert_eq!(
            merged.get(1).map(|snapshot| snapshot.global_coords),
            Some(IVec3::new(8, 0, 0))
        );
    }

    #[test]
    fn the_fold_matches_the_linear_scan_across_batches() {
        for case in 0..64u64 {
            let mut fold = SnapshotFold::default();
            let mut oracle: Vec<MicroChunkSnapshot> = Vec::new();
            let mut state = 0xB0_1D ^ case;

            for _ in 0..below(&mut state, 6) {
                let batch: Vec<MicroChunkSnapshot> = (0..below(&mut state, 8))
                    .map(|_| {
                        let x = i32::try_from(below(&mut state, 3))
                            .unwrap_or_default()
                            .saturating_mul(8);
                        let z = i32::try_from(below(&mut state, 3))
                            .unwrap_or_default()
                            .saturating_mul(8);
                        let material = u8::try_from(below(&mut state, 256)).unwrap_or_default();

                        snapshot(x, z, material)
                    })
                    .collect();

                fold.merge(batch.clone());
                merge_linear(&mut oracle, batch);
            }

            assert_eq!(fold.merged, oracle, "case {case}");
        }
    }

    const CELLS: usize = 800;
    const PER_TICK: usize = 128;
    const INTERVAL: u64 = 2;

    fn emitter() -> Emitter {
        let cells = (0..CELLS)
            .map(|index| {
                let across = i32::try_from(index % 32).unwrap_or(0);
                let down = i32::try_from(index / 32).unwrap_or(0);

                IVec3::new(across, 0, down)
            })
            .collect();

        Emitter {
            cells,
            interval: INTERVAL,
            per_tick: PER_TICK,
        }
    }

    fn planted(tick: u64) -> HashSet<IVec3> {
        emitted(tick, &emitter()).into_iter().collect()
    }

    #[test]
    fn a_tick_plants_the_per_tick_count() {
        let emitter = emitter();

        for tick in 0..64u64 {
            let cells = emitted(tick, &emitter);

            assert_eq!(
                cells.len(),
                PER_TICK,
                "tick {tick} planted {} cells",
                cells.len()
            );
            assert_eq!(
                cells.iter().collect::<HashSet<_>>().len(),
                PER_TICK,
                "tick {tick} planted a cell twice"
            );
        }
    }

    #[test]
    fn no_cell_is_planted_on_two_consecutive_ticks() {
        for tick in 0..64u64 {
            let now = planted(tick);
            let next = planted(tick.saturating_add(1));

            assert!(
                now.is_disjoint(&next),
                "a cell fired on ticks {tick} and {}",
                tick.saturating_add(1)
            );
        }
    }

    #[test]
    fn every_cell_is_planted_within_a_window() {
        let mut seen: HashSet<IVec3> = HashSet::new();

        for tick in 0..512u64 {
            seen.extend(emitted(tick, &emitter()));
        }

        assert_eq!(
            seen.len(),
            CELLS,
            "{} of the emitter's {CELLS} cells never fired",
            CELLS.saturating_sub(seen.len())
        );
    }

    #[test]
    fn the_same_tick_plants_the_same_cells() {
        let emitter = emitter();

        for tick in [0u64, 1, 7, 63, 200] {
            assert_eq!(emitted(tick, &emitter), emitted(tick, &emitter));
        }
    }
}
