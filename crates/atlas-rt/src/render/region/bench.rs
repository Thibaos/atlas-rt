mod rebuild_bench {
    use std::time::Instant;

    use glam::IVec3;
    use rustc_hash::FxHashMap;

    use crate::{
        render::{
            context::RenderContext,
            region::{queue::RendererInput, residency::RegionStore},
        },
        world::{
            World,
            diff::snapshot::{MicroChunkSnapshot, emit_snapshots},
            grid::region_index_of,
            micro::MicroChunk,
        },
    };

    const PATH: &str = "assets/church.vox";
    const REPEATS: usize = 5;

    fn by_region(snapshots: &[MicroChunkSnapshot]) -> FxHashMap<IVec3, Vec<MicroChunkSnapshot>> {
        let mut regions: FxHashMap<IVec3, Vec<MicroChunkSnapshot>> = FxHashMap::default();

        for snapshot in snapshots {
            regions
                .entry(region_index_of(snapshot.global_coords))
                .or_default()
                .push(snapshot.clone());
        }

        regions
    }

    fn paint(snapshots: Vec<MicroChunkSnapshot>) -> Vec<MicroChunkSnapshot> {
        snapshots
            .into_iter()
            .map(|snapshot| {
                let materials = snapshot
                    .chunk
                    .materials()
                    .iter()
                    .map(|material| material.wrapping_add(1))
                    .collect();

                MicroChunkSnapshot {
                    global_coords: snapshot.global_coords,
                    chunk: MicroChunk::new(*snapshot.chunk.mask(), materials)
                        .expect("advancing every material keeps the count"),
                }
            })
            .collect()
    }

    fn reshape(snapshots: Vec<MicroChunkSnapshot>) -> Vec<MicroChunkSnapshot> {
        snapshots
            .into_iter()
            .map(|snapshot| {
                let mut mask = *snapshot.chunk.mask();
                let mut materials = snapshot.chunk.materials().to_vec();
                let Some(first) = mask.first_mut() else {
                    return snapshot;
                };

                if *first & 1 != 0 {
                    if snapshot.occupied_count() <= 1 {
                        return snapshot;
                    }

                    *first &= !1;
                    materials.remove(0);
                } else {
                    *first |= 1;
                    materials.insert(0, 7);
                }

                MicroChunkSnapshot {
                    global_coords: snapshot.global_coords,
                    chunk: MicroChunk::new(mask, materials)
                        .expect("the toggled cell adds or drops its material"),
                }
            })
            .collect()
    }

    #[test]
    #[ignore = "gpu: cargo test --release gpu_rebuild_timings -- --ignored --nocapture"]
    fn gpu_rebuild_timings() {
        let gpu = match RenderContext::new_headless() {
            Ok(gpu) => gpu,
            Err(error) => {
                println!("no headless device ({error}), skipping");

                return;
            }
        };

        println!(
            "device          {}",
            gpu.device.physical_device().properties().device_name
        );

        let data = dot_vox::load(PATH).unwrap();
        let world = World::new(&data);
        let snapshots = emit_snapshots(&world).unwrap();
        let mut regions = by_region(&snapshots);
        let mut region_list: Vec<IVec3> = regions.keys().copied().collect();

        region_list.sort_unstable_by_key(IVec3::to_array);

        println!("voxels          {}", world.voxel_count());
        println!("snapshots       {}", snapshots.len());
        println!("regions         {}", region_list.len());

        let input = RendererInput::new().unwrap();
        let mut store = RegionStore::new_empty(&gpu).unwrap();

        input.submit_batch(snapshots).unwrap();

        let wait = Instant::now();
        input.wait_until_idle().unwrap();
        let pack = wait.elapsed();

        let start = Instant::now();
        store
            .rebuild(&gpu, input.take_applied_packs().unwrap())
            .unwrap();
        let apply = start.elapsed();

        println!("load            pack {pack:>10.3?} apply {apply:>10.3?}");

        let widest = region_list
            .iter()
            .copied()
            .max_by_key(|region| regions[region].len())
            .unwrap_or(IVec3::ZERO);
        let chunks = regions.get(&widest).map_or(0, Vec::len);

        println!();
        println!(
            "{:<7} {:<6} {:>10} {:>10} {:>10}",
            "rebuild", "pass", "pack", "apply", "total"
        );

        let transforms: [(&str, fn(Vec<MicroChunkSnapshot>) -> Vec<MicroChunkSnapshot>); 2] =
            [("paint", paint), ("shape", reshape)];

        for (kind, transform) in transforms {
            for pass in 0..REPEATS {
                let batch = transform(regions.remove(&widest).unwrap_or_default());

                input.submit_batch(batch.clone()).unwrap();

                let wait = Instant::now();
                input.wait_until_idle().unwrap();
                let pack = wait.elapsed();

                let start = Instant::now();
                store
                    .rebuild(&gpu, input.take_applied_packs().unwrap())
                    .unwrap();
                let apply = start.elapsed();

                regions.insert(widest, batch);

                println!(
                    "{kind:<7} {pass:<6} {pack:>10.3?} {apply:>10.3?} {:>10.3?}",
                    pack + apply
                );
            }
        }

        println!("widest region   {widest} with {chunks} chunks");
    }
}
