use std::{error::Error, fmt, fmt::Display};

use glam::IVec3;

use crate::world::grid::MICRO_CHUNK_LENGTH;

pub const MICRO_EDGE: usize = MICRO_CHUNK_LENGTH as usize;
pub const MICRO_AREA: usize = MICRO_EDGE * MICRO_EDGE;
pub const MICRO_CELLS: usize = MICRO_EDGE * MICRO_AREA;
pub const MICRO_BYTES: usize = MICRO_CELLS / MICRO_EDGE;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicroChunk {
    mask: [u8; MICRO_BYTES],
    materials: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicroChunkError {
    MaterialCount { occupied: usize, given: usize },
}

impl MicroChunk {
    pub fn new(mask: [u8; MICRO_BYTES], materials: Vec<u8>) -> Result<Self, MicroChunkError> {
        let occupied = occupied_count(&mask);

        if occupied != materials.len() {
            return Err(MicroChunkError::MaterialCount {
                occupied,
                given: materials.len(),
            });
        }

        Ok(Self { mask, materials })
    }

    pub const fn empty() -> Self {
        Self {
            mask: [0u8; MICRO_BYTES],
            materials: Vec::new(),
        }
    }

    pub const fn mask(&self) -> &[u8; MICRO_BYTES] {
        &self.mask
    }

    pub fn materials(&self) -> &[u8] {
        &self.materials
    }

    pub(crate) fn set(&mut self, cell: usize, material: u8) {
        let rank = rank(&self.mask, cell);

        if occupied_cell(&self.mask, cell) {
            self.materials[rank] = material;
        } else {
            self.materials.insert(rank, material);
            set_cell(&mut self.mask, cell, true);
        }
    }

    pub(crate) fn clear(&mut self, cell: usize) {
        if occupied_cell(&self.mask, cell) {
            self.materials.remove(rank(&self.mask, cell));
            set_cell(&mut self.mask, cell, false);
        }
    }

    pub(crate) fn voxels(&self, origin: IVec3) -> impl Iterator<Item = (IVec3, u8)> + '_ {
        let mut rank = 0;

        (0..MICRO_CELLS).filter_map(move |cell| {
            if !occupied_cell(&self.mask, cell) {
                return None;
            }

            let material = self.materials[rank];
            rank += 1;

            Some((origin + cell_offset(cell), material))
        })
    }
}

impl Display for MicroChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::MaterialCount { occupied, given } => {
                write!(
                    f,
                    "the mask marks {occupied} cells but carries {given} materials"
                )
            }
        }
    }
}

impl Error for MicroChunkError {}

pub(crate) fn occupied_cell(mask: &[u8], index: usize) -> bool {
    mask[index / MICRO_EDGE] & (1u8 << (index % MICRO_EDGE)) != 0
}

pub(crate) fn set_cell(mask: &mut [u8], cell: usize, occupied: bool) {
    let slot = &mut mask[cell / MICRO_EDGE];
    let bit = 1u8 << (cell % MICRO_EDGE);

    if occupied {
        *slot |= bit;
    } else {
        *slot &= !bit;
    }
}

pub(crate) fn occupied_count(mask: &[u8]) -> usize {
    mask.iter().map(|byte| byte.count_ones() as usize).sum()
}

pub(crate) fn cell_offset(index: usize) -> IVec3 {
    IVec3::new(
        (index % MICRO_EDGE) as i32,
        ((index / MICRO_EDGE) % MICRO_EDGE) as i32,
        (index / MICRO_AREA) as i32,
    )
}

pub(crate) fn mask_index(local: IVec3) -> usize {
    local.x as usize + (local.y as usize) * MICRO_EDGE + (local.z as usize) * MICRO_AREA
}

pub(crate) fn rank(mask: &[u8], cell: usize) -> usize {
    let byte = cell / MICRO_EDGE;
    let bit = cell % MICRO_EDGE;
    let below: usize = mask[..byte]
        .iter()
        .map(|value| value.count_ones() as usize)
        .sum();
    let partial = mask[byte] & ((1u8 << bit) - 1);

    below + partial.count_ones() as usize
}

#[cfg(test)]
mod tests {
    use super::{MICRO_BYTES, MICRO_CELLS, MicroChunk, rank};

    fn mask_from_cells(cells: &[usize]) -> [u8; MICRO_BYTES] {
        let mut mask = [0u8; MICRO_BYTES];

        for cell in cells {
            let byte = cell.strict_div(8);
            let bit = u32::try_from(cell.strict_rem(8)).unwrap_or(0);

            if let Some(slot) = mask.get_mut(byte) {
                *slot |= 1u8.wrapping_shl(bit);
            }
        }

        mask
    }

    #[test]
    fn rank_counts_the_set_bits_below_every_cell() {
        let cases: [&[usize]; 3] = [&[0, 7, 8, 63, 64, 300, 511], &[1, 62, 65, 510], &[255, 256]];

        for cells in cases {
            let mask = mask_from_cells(cells);

            for cell in 0..MICRO_CELLS {
                let below = cells.iter().filter(|&&set| set < cell).count();

                assert_eq!(rank(&mask, cell), below, "cells {cells:?} at cell {cell}");
            }
        }
    }

    #[test]
    fn the_constructor_rejects_a_material_count_the_mask_disagrees_with() {
        let mask = mask_from_cells(&[0, 7, 8, 64]);
        let occupied = 4usize;

        for given in [occupied - 1, occupied + 1] {
            let error = MicroChunk::new(mask, vec![0u8; given])
                .expect_err("a count the mask disagrees with must be rejected");

            assert_eq!(
                error.to_string(),
                format!("the mask marks {occupied} cells but carries {given} materials"),
                "the rejection carries the wording the edit path displays"
            );
        }
    }

    #[test]
    fn the_constructor_accepts_one_material_per_occupied_cell() {
        let mask = mask_from_cells(&[0, 7, 8, 64]);
        let chunk = MicroChunk::new(mask, vec![9, 8, 7, 6]).expect("the count matches");

        assert_eq!(chunk.mask(), &mask);
        assert_eq!(chunk.materials(), [9, 8, 7, 6]);
        assert_eq!(chunk.materials().len(), 4);
    }
}
