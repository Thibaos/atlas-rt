use std::time::{Duration, Instant};

use glam::IVec3;

use crate::world::World;
use crate::world::diff::batch::TrackedCoords;
use crate::world::diff::edit::edit_world;
use crate::world::diff::snapshot::{MicroChunkSnapshot, emit_snapshots};
use crate::world::generation::{GenerationParams, generate};
use crate::world::grid::MICRO_CHUNK_LENGTH;
use crate::world::load::progress::Progress;
use crate::world::material::PhysicalMaterialTable;
use crate::world::micro::MicroChunk;

use super::ParityPolicy;
use super::physics::queue::UpdateQueue;
use super::physics::rules::drain;
use super::runtime::SnapshotFold;

const FOLD_BUDGET: Duration = Duration::from_millis(250);
const FOLD_SNAPSHOTS: usize = 1 << 20;
const FOLD_CHUNKS: usize = FOLD_SNAPSHOTS / 2;
const CHUNK_AXIS: usize = 512;
const CHUNK_PLANE: usize = CHUNK_AXIS * CHUNK_AXIS;

fn snapshot(chunk: usize, material: u8) -> MicroChunkSnapshot {
    let edge = i32::try_from(MICRO_CHUNK_LENGTH).unwrap_or_default();
    let half = i32::try_from(CHUNK_AXIS)
        .unwrap_or_default()
        .saturating_mul(edge)
        .saturating_div(2);
    let axis = |value: usize| {
        i32::try_from(value)
            .unwrap_or_default()
            .saturating_mul(edge)
            .saturating_sub(half)
    };
    let origin = IVec3::new(
        axis(chunk % CHUNK_AXIS),
        axis((chunk / CHUNK_PLANE) % CHUNK_AXIS),
        axis((chunk / CHUNK_AXIS) % CHUNK_AXIS),
    );
    let mut mask = [0u8; 64];

    if let Some(first) = mask.first_mut() {
        *first = 1;
    }

    MicroChunkSnapshot {
        global_coords: origin,
        chunk: MicroChunk::new(mask, vec![material]).expect("one material, one cell"),
    }
}

fn batch() -> Vec<MicroChunkSnapshot> {
    (0..FOLD_SNAPSHOTS)
        .map(|index| {
            let material = u8::try_from(index % 256).unwrap_or_default();

            snapshot(index % FOLD_CHUNKS, material)
        })
        .collect()
}

#[test]
#[ignore = "bench: cargo test --release snapshot_fold_timings -- --ignored --nocapture"]
fn snapshot_fold_timings() {
    let snapshots = batch();
    let mut fold = SnapshotFold::default();

    let started = Instant::now();
    fold.merge(snapshots);
    let elapsed = started.elapsed();

    assert_eq!(
        fold.merged.len(),
        FOLD_CHUNKS,
        "each Micro-chunk reaches the renderer once"
    );
    println!(
        "{FOLD_SNAPSHOTS} snapshots over {FOLD_CHUNKS} chunks folded in {elapsed:.3?} \
         (budget {FOLD_BUDGET:.3?})"
    );
    assert!(
        elapsed <= FOLD_BUDGET,
        "the fold took {elapsed:.3?}, over budget {FOLD_BUDGET:.3?}"
    );
}

const SURFACE_SEED: u64 = 0x5EED_1234;
const SURFACE_EXTENTS: [i32; 4] = [512, 1024, 2048, 4096];

const SETTLE_TICKS: usize = 20_000;

struct SurfaceRun {
    extent: i32,
    voxels: usize,
    grains: usize,
    first_moves: usize,
    moves: usize,
    settle_ticks: Option<usize>,
    settle: Duration,
}

fn commit_tick(
    world: &mut World,
    table: &PhysicalMaterialTable,
    queue: &mut UpdateQueue,
    tracked: &mut TrackedCoords,
) -> usize {
    let (edits, _) = drain(world, table, queue, ParityPolicy::Alternate);
    let moves = edits.len() / 2;

    if edits.is_empty() {
        return 0;
    }

    let batch = edit_world(world, &edits, tracked)
        .unwrap_or_else(|error| panic!("the tick's edits must apply: {error}"));

    *tracked = batch.tracked;

    moves
}

fn measure_surface(extent: i32) -> SurfaceRun {
    let generated = generate(
        &Progress::generate_path(),
        GenerationParams::new(SURFACE_SEED, IVec3::splat(extent)),
    )
    .unwrap_or_else(|error| panic!("the {extent} extent must generate: {error}"));

    let grains = generated.granular_cells.len();
    let voxels = generated.world.voxel_count();
    let table = generated.materials;
    let mut world = generated.world;
    let mut queue = UpdateQueue::default();
    let snapshots = emit_snapshots(&world)
        .unwrap_or_else(|error| panic!("the {extent} snapshots must emit: {error}"));
    let mut tracked: TrackedCoords = snapshots
        .iter()
        .filter(|snapshot| snapshot.occupied_count() > 0)
        .map(|snapshot| snapshot.global_coords)
        .collect();

    drop(snapshots);
    queue.seed(&world, &table, Some(&generated.granular_cells));

    let started = Instant::now();
    let mut ticks = 0usize;
    let mut moves = 0usize;
    let mut first_moves = 0usize;

    while queue.len() > 0 && ticks < SETTLE_TICKS {
        let this_tick = commit_tick(&mut world, &table, &mut queue, &mut tracked);

        if ticks == 0 {
            first_moves = this_tick;
        }

        moves = moves.saturating_add(this_tick);
        ticks = ticks.saturating_add(1);
    }

    let settle = started.elapsed();
    let settle_ticks = (queue.len() == 0).then_some(ticks);

    SurfaceRun {
        extent,
        voxels,
        grains,
        first_moves,
        moves,
        settle_ticks,
        settle,
    }
}

fn print_surface_run(run: &SurfaceRun) {
    let share = 100.0 * run.first_moves as f64 / run.grains.max(1) as f64;
    let ticks = run
        .settle_ticks
        .map_or_else(|| format!(">{SETTLE_TICKS}"), |ticks| ticks.to_string());

    println!(
        "{:>9} {:>12} {:>10} {:>11} {:>6.1}% {:>12} {:>11.3?} {:>12}",
        run.extent, run.voxels, run.grains, run.first_moves, share, ticks, run.settle, run.moves
    );
}

#[test]
#[ignore = "bench: cargo test --release generation_first_tick_timings -- --ignored --nocapture (ATLAS_BENCH_SURFACE_EXTENT pins one extent edge)"]
fn generation_first_tick_timings() {
    let extents: Vec<i32> = std::env::var("ATLAS_BENCH_SURFACE_EXTENT").map_or_else(
        |_| SURFACE_EXTENTS.to_vec(),
        |edge| {
            let extent = edge
                .parse::<i32>()
                .unwrap_or_else(|error| panic!("the extent edge must be an integer: {error}"));

            vec![extent]
        },
    );

    println!(
        "ticks         one tick drains the whole queue, {SETTLE_TICKS} ticks at most before the queue is reported undrained"
    );
    println!(
        "{:>9} {:>12} {:>10} {:>11} {:>7} {:>12} {:>11} {:>12}",
        "extent", "voxels", "grains", "first moves", "share", "settle ticks", "settle", "moves"
    );

    for extent in extents {
        print_surface_run(&measure_surface(extent));
    }
}
