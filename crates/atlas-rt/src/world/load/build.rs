use dot_vox::{DotVoxData, Voxel};

use super::scene_graph::{VoxelPlacement, placements};
use crate::world::{World, grid};

struct Plan<'scene> {
    batches: Vec<(VoxelPlacement, &'scene [Voxel])>,
    clipped: usize,
    attempts: usize,
}

pub(in crate::world) fn load(
    voxel_data: &DotVoxData,
    budget: usize,
) -> Result<(World, usize), usize> {
    let plan = Plan::new(voxel_data);
    let attempts = plan.attempts;

    if attempts > budget {
        return Err(attempts);
    }

    Ok(plan.into_world())
}

pub(in crate::world) fn load_unbudgeted(voxel_data: &DotVoxData) -> (World, usize) {
    Plan::new(voxel_data).into_world()
}

impl<'scene> Plan<'scene> {
    fn new(voxel_data: &'scene DotVoxData) -> Self {
        let mut clipped = 0usize;
        let mut attempts = 0u64;
        let mut batches: Vec<(VoxelPlacement, &[Voxel])> = Vec::new();

        for (translation, rotation, size, voxels) in placements(voxel_data) {
            let placement = VoxelPlacement::new(translation, rotation, size);

            if placement.misses_lattice() {
                clipped = clipped.saturating_add(voxels.len());

                continue;
            }

            attempts = attempts.saturating_add(placement.in_lattice_capacity(voxels.len() as u64));
            batches.push((placement, voxels));
        }

        Self {
            batches,
            clipped,
            attempts: usize::try_from(attempts).unwrap_or(usize::MAX),
        }
    }

    fn into_world(self) -> (World, usize) {
        let mut world = World::default();
        let mut clipped = self.clipped;

        for (placement, voxels) in &self.batches {
            for voxel in *voxels {
                let position = placement.place(*voxel);

                if grid::in_lattice(position) {
                    world.set_voxel(position, voxel.i);
                } else {
                    clipped += 1;
                }
            }
        }

        (world, clipped)
    }
}
