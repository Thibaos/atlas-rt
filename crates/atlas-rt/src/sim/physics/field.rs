use glam::IVec3;
use rustc_hash::FxHashMap;

use crate::world::World;
use crate::world::grid::in_lattice;
use crate::world::material::{PhysicalMaterialTable, Rule};

use super::queue::UpdateQueue;

pub(in crate::sim) struct Field<'a> {
    world: &'a World,
    table: &'a PhysicalMaterialTable,
    queued: &'a UpdateQueue,
    overlay: FxHashMap<IVec3, Option<u8>>,
}

impl<'a> Field<'a> {
    pub(in crate::sim) fn new(
        world: &'a World,
        table: &'a PhysicalMaterialTable,
        queued: &'a UpdateQueue,
    ) -> Self {
        Self {
            world,
            table,
            queued,
            overlay: FxHashMap::default(),
        }
    }

    pub(in crate::sim) fn material(&self, cell: IVec3) -> Option<u8> {
        if !in_lattice(cell) {
            return None;
        }

        match self.overlay.get(&cell).copied() {
            None => self.world.get_voxel(&cell),
            Some(None) => None,
            Some(Some(material)) => Some(material),
        }
    }

    pub(in crate::sim) fn grain(&self, cell: IVec3) -> Option<u8> {
        let material = self.material(cell)?;

        (self.table.get(material).rule == Rule::FallingGranular).then_some(material)
    }

    pub(in crate::sim) fn open(&self, cell: IVec3) -> bool {
        in_lattice(cell) && self.material(cell).is_none()
    }

    pub(in crate::sim) fn supports(&self, cell: IVec3) -> bool {
        if !in_lattice(cell) {
            return true;
        }

        let Some(material) = self.material(cell) else {
            return false;
        };

        let physical = self.table.get(material);

        !(physical.rule == Rule::FallingGranular
            && (self.queued.contains(cell)
                || (matches!(self.overlay.get(&cell), Some(Some(_)))
                    && self.world.get_voxel(&cell).is_none())))
            && (physical.solid || physical.rule == Rule::FallingGranular)
    }

    pub(in crate::sim) fn blocks(&self, cell: IVec3) -> bool {
        if !in_lattice(cell) {
            return true;
        }

        self.world.get_voxel(&cell).is_some_and(|material| {
            let physical = self.table.get(material);

            physical.solid
                && !(physical.rule == Rule::FallingGranular && self.queued.contains(cell))
        })
    }

    pub(in crate::sim) fn apply_move(&mut self, src: IVec3, dst: IVec3, material: u8) {
        self.overlay.insert(src, None);
        self.overlay.insert(dst, Some(material));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::material::parse_override;

    const GRAIN: u8 = 2;
    const SOLID: u8 = 1;

    fn table() -> PhysicalMaterialTable {
        parse_override(&format!("material {GRAIN} falling_granular solid=true"))
            .unwrap_or_else(|rejections| panic!("{rejections:?}"))
    }

    fn world_of(cells: &[(IVec3, u8)]) -> World {
        let mut world = World::default();

        for (position, material) in cells {
            world.set_voxel(*position, *material);
        }

        world
    }

    #[test]
    fn an_overlay_move_vacates_the_source_and_fills_the_destination() {
        let src = IVec3::new(0, 1, 0);
        let dst = IVec3::new(0, 0, 0);
        let world = world_of(&[(src, GRAIN), (IVec3::new(3, 0, 0), SOLID)]);
        let queue = UpdateQueue::default();
        let table = table();
        let mut field = Field::new(&world, &table, &queue);

        field.apply_move(src, dst, GRAIN);

        assert_eq!(field.material(src), None);
        assert_eq!(field.material(dst), Some(GRAIN));
        assert_eq!(field.material(IVec3::new(3, 0, 0)), Some(SOLID));
        assert_eq!(field.material(IVec3::new(0, 0, 1)), None);
    }

    #[test]
    fn a_grain_in_flight_supports_nothing_above_it() {
        let src = IVec3::new(0, 1, 0);
        let dst = IVec3::new(0, 0, 0);
        let world = world_of(&[(src, GRAIN)]);
        let mut queue = UpdateQueue::default();

        queue.wake(src);

        let table = table();
        let mut field = Field::new(&world, &table, &queue);

        assert!(!field.supports(src));

        field.apply_move(src, dst, GRAIN);

        assert!(field.grain(dst).is_some());
        assert!(!field.supports(dst));
    }

    #[test]
    fn blocks_reads_the_world_and_queue_not_the_overlay() {
        let grain = IVec3::new(0, 0, 0);
        let world = world_of(&[(grain, GRAIN)]);
        let mut queue = UpdateQueue::default();

        assert!(Field::new(&world, &table(), &queue).blocks(grain));

        queue.wake(grain);

        let table = table();

        assert!(!Field::new(&world, &table, &queue).blocks(grain));

        let empty = IVec3::new(0, 1, 0);
        let queue = UpdateQueue::default();
        let mut field = Field::new(&world, &table, &queue);

        field.apply_move(grain, empty, GRAIN);

        assert!(!field.blocks(empty));
    }

    #[test]
    fn a_plain_solid_cell_supports_and_blocks() {
        let cell = IVec3::new(0, 0, 0);
        let world = world_of(&[(cell, SOLID)]);
        let queue = UpdateQueue::default();
        let table = table();
        let field = Field::new(&world, &table, &queue);

        assert!(field.supports(cell));
        assert!(field.blocks(cell));
        assert!(field.blocks(IVec3::new(2048, 0, 0)));
        assert!(!field.open(cell));
        assert!(field.open(IVec3::new(0, 1, 0)));
    }
}
