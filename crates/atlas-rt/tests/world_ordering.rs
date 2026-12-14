use atlas_rt::{
    render::region::{
        pack::{RegionData, pack_regions},
        queue::RendererInput,
    },
    world::{
        diff::{
            batch::{TrackedCoords, plan_load},
            snapshot::MicroChunkSnapshot,
        },
        grid::region_index_of,
        micro::MicroChunk,
    },
};
use glam::IVec3;

fn snapshot(coords: IVec3, material: u8) -> MicroChunkSnapshot {
    let mut mask = [0u8; 64];
    mask[0] = 1;

    MicroChunkSnapshot {
        global_coords: coords,
        chunk: MicroChunk::new(mask, vec![material]).unwrap(),
    }
}

/// Drains the queue's packed regions; a second call yields nothing.
fn resident_regions(input: &RendererInput) -> Vec<RegionData> {
    input.packed_regions().unwrap()
}

fn coords_set(coords: &[IVec3]) -> TrackedCoords {
    coords.iter().copied().collect()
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

fn load(
    input: &RendererInput,
    tracked: &TrackedCoords,
    incoming: Vec<MicroChunkSnapshot>,
) -> TrackedCoords {
    let planned = plan_load(incoming, tracked);

    input.submit_batch(planned.snapshots).unwrap();
    input.wait_until_idle().unwrap();

    planned.tracked
}

#[test]
fn a_second_load_replaces_the_first() {
    let input = RendererInput::new().unwrap();

    let shared = IVec3::new(0, 0, 0);
    let first_only = IVec3::new(256, 0, 0);
    let second_only = IVec3::new(8, 0, 0);

    let tracked = load(
        &input,
        &TrackedCoords::default(),
        vec![snapshot(shared, 1), snapshot(first_only, 2)],
    );

    let tracked = load(
        &input,
        &tracked,
        vec![snapshot(shared, 7), snapshot(second_only, 3)],
    );

    let regions = resident_regions(&input);

    assert_geometry(&regions, &[snapshot(shared, 7), snapshot(second_only, 3)]);
    assert!(
        !regions
            .iter()
            .any(|region| region.region_index == region_index_of(first_only)),
        "the outgoing world's exclusive region must be gone"
    );
    assert_eq!(
        tracked,
        coords_set(&[shared, second_only]),
        "the tracked set afterwards describes the incoming world exactly"
    );
}
