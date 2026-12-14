#![allow(clippy::must_use_candidate)]

pub mod budget;
pub mod diff;
mod floor;
pub mod generation;
pub mod grid;
pub mod load;
pub mod material;
pub mod micro;
pub mod palette;
pub mod rain;
pub mod raycast;
pub mod sand_ball;
pub mod vocabulary;
pub mod vox;

use std::collections::{BTreeMap, btree_map::Entry};

use dot_vox::DotVoxData;
use glam::IVec3;

use micro::MicroChunk;

#[derive(Debug, Default)]
pub struct World {
    chunks: BTreeMap<[i32; 3], MicroChunk>,
}

impl World {
    pub fn new(voxel_data: &DotVoxData) -> Self {
        load::build::load_unbudgeted(voxel_data).0
    }

    pub fn contains(&self, position: &IVec3) -> bool {
        self.get_voxel(position).is_some()
    }

    pub fn get_voxel(&self, position: &IVec3) -> Option<u8> {
        grid::assert_in_lattice(*position);
        let origin = grid::grid_origin(*position, grid::MICRO_CHUNK_LENGTH);
        let chunk = self.chunks.get(&origin.to_array())?;
        let cell = micro::mask_index(*position - origin);

        if !micro::occupied_cell(chunk.mask(), cell) {
            return None;
        }

        Some(chunk.materials()[micro::rank(chunk.mask(), cell)])
    }

    pub(crate) fn set_voxel(&mut self, position: IVec3, material: u8) {
        grid::assert_in_lattice(position);
        let origin = grid::grid_origin(position, grid::MICRO_CHUNK_LENGTH);
        let chunk = self
            .chunks
            .entry(origin.to_array())
            .or_insert_with(MicroChunk::empty);

        chunk.set(micro::mask_index(position - origin), material);
    }

    pub(crate) fn clear_voxel(&mut self, position: IVec3) {
        grid::assert_in_lattice(position);
        let origin = grid::grid_origin(position, grid::MICRO_CHUNK_LENGTH);

        let mut entry = match self.chunks.entry(origin.to_array()) {
            Entry::Occupied(entry) => entry,
            Entry::Vacant(_) => return,
        };

        entry.get_mut().clear(micro::mask_index(position - origin));

        if entry.get().materials().is_empty() {
            entry.remove();
        }
    }

    pub fn iter_voxels(&self) -> impl Iterator<Item = (IVec3, u8)> + '_ {
        self.chunks
            .iter()
            .flat_map(|(origin, chunk)| chunk.voxels(IVec3::from_array(*origin)))
    }

    pub fn voxel_bounds(&self) -> Option<(IVec3, IVec3)> {
        self.iter_voxels().fold(None, |bounds, (position, _)| {
            Some(match bounds {
                Some((low, high)) => (low.min(position), high.max(position)),
                None => (position, position),
            })
        })
    }

    pub fn voxel_count(&self) -> usize {
        self.chunks
            .values()
            .map(|chunk| chunk.materials().len())
            .sum()
    }

    pub(crate) fn chunk_entry(&self, origin: IVec3) -> Option<&MicroChunk> {
        self.chunks.get(&origin.to_array())
    }

    pub(in crate::world) fn entries(&self) -> impl Iterator<Item = (IVec3, &MicroChunk)> + '_ {
        self.chunks
            .iter()
            .map(|(origin, chunk)| (IVec3::from_array(*origin), chunk))
    }

    pub(crate) fn write_chunk(&mut self, origin: IVec3, chunk: MicroChunk) -> bool {
        if chunk.materials().is_empty() {
            return false;
        }

        self.chunks.insert(origin.to_array(), chunk);
        true
    }
}

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod tests {
    use super::test_support::{ModelSpec, scene_fixture};
    use super::*;

    #[test]
    fn insert_and_contains() {
        let mut world = World::default();
        world.set_voxel(IVec3::new(1, 1, 1), 1);
        world.set_voxel(IVec3::new(-8, 19, -15), 2);
        assert!(world.contains(&IVec3::new(1, 1, 1)));
        assert!(world.contains(&IVec3::new(-8, 19, -15)));
        assert!(!world.contains(&IVec3::new(0, 0, 0)));
    }

    #[test]
    fn voxel_count_and_bounds() {
        let mut world = World::default();
        world.set_voxel(IVec3::new(0, 0, 0), 1);
        world.set_voxel(IVec3::new(5, -3, 2), 2);
        assert_eq!(world.voxel_count(), 2);
        assert_eq!(
            world.voxel_bounds(),
            Some((IVec3::new(0, -3, 0), IVec3::new(5, 0, 2)))
        );
    }

    #[test]
    fn world_extent_is_half_open() {
        let mut world = World::default();
        world.set_voxel(IVec3::new(-2048, 0, 0), 1);
        world.set_voxel(IVec3::new(2047, 0, 0), 2);
        assert!(world.contains(&IVec3::new(-2048, 0, 0)));
        assert!(world.contains(&IVec3::new(2047, 0, 0)));
    }

    #[test]
    #[should_panic(expected = "outside the ±2048 lattice")]
    fn insert_rejects_beyond_lattice() {
        let mut world = World::default();
        world.set_voxel(IVec3::new(2048, 0, 0), 1);
    }

    #[test]
    fn scene_path_flips_rows_without_underflow() {
        let data = scene_fixture(&[ModelSpec {
            size: (2, 2, 2),
            voxels: vec![
                dot_vox::Voxel {
                    x: 0,
                    y: 0,
                    z: 0,
                    i: 0,
                },
                dot_vox::Voxel {
                    x: 0,
                    y: 1,
                    z: 0,
                    i: 0,
                },
            ],
            rotation: 0b000_0100,
            translation: [0, 0, 0],
        }]);
        let world = World::new(&data);

        assert_eq!(world.voxel_count(), 2);
        assert!(world.contains(&IVec3::new(-1, -1, 0)));
        assert!(world.contains(&IVec3::new(-1, -1, 1)));
    }
}
