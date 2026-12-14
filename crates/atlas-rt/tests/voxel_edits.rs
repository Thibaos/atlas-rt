use atlas_rt::{
    render::region::{
        pack::{RegionData, pack_regions},
        queue::RendererInput,
    },
    world::{
        World,
        diff::{
            batch::{Batch, TrackedCoords, plan_load},
            edit::{VoxelChange, VoxelEdit, edit_world},
            snapshot::{MicroChunkSnapshot, emit_snapshots},
        },
        grid::{MICRO_CHUNK_LENGTH, grid_origin},
        vox::open_bytes,
    },
};
use glam::IVec3;

const CHUNK: i32 = MICRO_CHUNK_LENGTH as i32;
const SET_SEED: u64 = 0x00ED_1705;
const LOADED_ASSET: &str = "assets/test/edit-seam.vox";

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

fn set(position: IVec3, material: u8) -> VoxelEdit {
    VoxelEdit {
        position,
        change: VoxelChange::Set(material),
    }
}

fn clear(position: IVec3) -> VoxelEdit {
    VoxelEdit {
        position,
        change: VoxelChange::Clear,
    }
}

/// Drains the queue's packed regions; a second call yields nothing.
fn resident_regions(input: &RendererInput) -> Vec<RegionData> {
    input.packed_regions().unwrap()
}

fn geometry_matches(actual: &[RegionData], expected: &[MicroChunkSnapshot]) -> bool {
    let Ok(want) = pack_regions(expected) else {
        return false;
    };

    if actual.len() != want.len() {
        return false;
    }

    actual.iter().zip(&want).all(|(got, want)| {
        got.region_index == want.region_index
            && got.blocks == want.blocks
            && got.aabbs == want.aabbs
    })
}

fn assert_geometry(actual: &[RegionData], expected: &[MicroChunkSnapshot]) {
    let want = pack_regions(expected).unwrap();

    assert_eq!(actual.len(), want.len(), "resident region count");

    for (got, want) in actual.iter().zip(&want) {
        assert_eq!(got.region_index, want.region_index);
        assert_eq!(
            got.blocks.len(),
            want.blocks.len(),
            "region {} block byte count",
            got.region_index
        );
        assert!(
            got.blocks == want.blocks,
            "region {} blocks differ from the direct pack of the expected snapshots",
            got.region_index
        );
        assert_eq!(got.aabbs, want.aabbs, "region {} aabbs", got.region_index);
    }
}

fn assert_matches_world(input: &RendererInput, world: &World) {
    let emitted = emit_snapshots(world).unwrap();

    assert_geometry(&resident_regions(input), &emitted);
}

fn submit_edit(
    input: &RendererInput,
    world: &mut World,
    edits: &[VoxelEdit],
    tracked: &TrackedCoords,
) -> Batch {
    let batch = edit_world(world, edits, tracked).unwrap();

    input.submit_batch(batch.snapshots.clone()).unwrap();
    input.wait_until_idle().unwrap();

    batch
}

fn submit_load(
    input: &RendererInput,
    incoming: Vec<MicroChunkSnapshot>,
    tracked: &TrackedCoords,
) -> TrackedCoords {
    let planned = plan_load(incoming, tracked);

    input.submit_batch(planned.snapshots).unwrap();
    input.wait_until_idle().unwrap();

    planned.tracked
}

fn chunk_cells(origin: IVec3) -> Vec<IVec3> {
    let mut cells = Vec::with_capacity(512);

    for z in 0..CHUNK {
        for y in 0..CHUNK {
            for x in 0..CHUNK {
                cells.push(origin + IVec3::new(x, y, z));
            }
        }
    }

    cells
}

/// Chunk origins clustered well inside the lattice, so every cell of every
/// chunk is a legal edit position.
fn chunk_origins(rng: &mut Rng, count: usize) -> Vec<IVec3> {
    let mut origins = Vec::with_capacity(count);

    while origins.len() < count {
        let origin = IVec3::new(
            (rng.below(4) as i32 - 1).saturating_mul(CHUNK),
            (rng.below(4) as i32 - 1).saturating_mul(CHUNK),
            (rng.below(4) as i32 - 1).saturating_mul(CHUNK),
        );

        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }

    origins
}

fn random_position(rng: &mut Rng, origins: &[IVec3]) -> IVec3 {
    let origin = origins[rng.below(origins.len() as u64) as usize];
    let local = IVec3::new(
        rng.below(CHUNK as u64) as i32,
        rng.below(CHUNK as u64) as i32,
        rng.below(CHUNK as u64) as i32,
    );

    origin + local
}

fn random_set_edits(rng: &mut Rng, origins: &[IVec3]) -> Vec<VoxelEdit> {
    let count = rng.below(24).saturating_add(8) as usize;

    (0..count)
        .map(|_| {
            let material = u8::try_from(rng.below(256)).unwrap_or(u8::MAX);

            set(random_position(rng, origins), material)
        })
        .collect()
}

fn random_mixed_edits(rng: &mut Rng, origins: &[IVec3]) -> Vec<VoxelEdit> {
    let count = rng.below(24).saturating_add(8) as usize;

    (0..count)
        .map(|_| {
            let position = random_position(rng, origins);

            if rng.below(3) == 0 {
                clear(position)
            } else {
                let material = u8::try_from(rng.below(256)).unwrap_or(u8::MAX);

                set(position, material)
            }
        })
        .collect()
}

#[test]
fn randomized_edits_match_a_fresh_emission() {
    let mut rng = Rng::new(SET_SEED);

    for case in 0..16u32 {
        let input = RendererInput::new().unwrap();
        let mut world = World::default();
        let mut tracked = TrackedCoords::default();
        let origins = chunk_origins(&mut rng, 3);
        let context = format!("case {case}");

        let created = random_set_edits(&mut rng, &origins);
        let batch = submit_edit(&input, &mut world, &created, &tracked);
        tracked = batch.tracked;

        let mixed = random_mixed_edits(&mut rng, &origins);
        let batch = submit_edit(&input, &mut world, &mixed, &tracked);
        tracked = batch.tracked;

        let emitted = emit_snapshots(&world).unwrap();

        assert!(
            geometry_matches(&resident_regions(&input), &emitted),
            "{context}: resident regions do not match pack_regions of a fresh emission"
        );
        assert!(
            !tracked.is_empty(),
            "{context}: the sequence must leave tracked content"
        );
    }
}

#[test]
fn a_loaded_world_edited_matches_a_fresh_emission() {
    let input = RendererInput::new().unwrap();
    let bytes = std::fs::read(LOADED_ASSET)
        .unwrap_or_else(|error| panic!("could not read {LOADED_ASSET}: {error}"));
    let data = open_bytes(&bytes).unwrap_or_else(|error| panic!("{error:#}"));
    let mut world = World::new(&data);

    let mut tracked = submit_load(
        &input,
        emit_snapshots(&world).unwrap(),
        &TrackedCoords::default(),
    );

    let Some(first) = world.iter_voxels().next().map(|(position, _)| position) else {
        panic!("the loaded asset must hold at least one voxel");
    };

    let origin = grid_origin(first, MICRO_CHUNK_LENGTH);
    let cells = chunk_cells(origin);
    let edits: Vec<VoxelEdit> = cells
        .iter()
        .enumerate()
        .map(|(index, position)| {
            if index % 5 == 0 {
                clear(*position)
            } else {
                set(
                    *position,
                    u8::try_from((index % 200) as u64 + 1).unwrap_or(u8::MAX),
                )
            }
        })
        .collect();

    let batch = submit_edit(&input, &mut world, &edits, &tracked);
    tracked = batch.tracked;

    let added = origin + IVec3::new(CHUNK, 0, 0);
    let batch = submit_edit(&input, &mut world, &[set(added, 9)], &tracked);

    assert!(
        batch
            .tracked
            .contains(&grid_origin(added, MICRO_CHUNK_LENGTH)),
        "the new chunk beside the loaded content is tracked"
    );
    assert_matches_world(&input, &world);
}
