use std::collections::BTreeSet;

use glam::IVec3;

use crate::world::World;
use crate::world::material::{PhysicalMaterialTable, Rule};

type CellKey = [i32; 3];

const fn cell_key(cell: IVec3) -> CellKey {
    [cell.y, cell.x, cell.z]
}

const fn cell_position(key: CellKey) -> IVec3 {
    IVec3::new(key[1], key[0], key[2])
}

#[derive(Clone, Debug, Default)]
pub(in crate::sim) struct UpdateQueue {
    pub(in crate::sim) ready: BTreeSet<CellKey>,
    pub(in crate::sim) next: BTreeSet<CellKey>,
}

impl UpdateQueue {
    pub(in crate::sim) fn seed(
        &mut self,
        world: &World,
        table: &PhysicalMaterialTable,
        granular_cells: Option<&[IVec3]>,
    ) {
        self.ready.clear();
        self.next.clear();

        if let Some(cells) = granular_cells {
            self.ready.extend(cells.iter().copied().map(cell_key));
        } else {
            for (position, voxel) in world.iter_voxels() {
                if table.get(voxel).rule == Rule::FallingGranular {
                    self.ready.insert(cell_key(position));
                }
            }
        }
    }

    pub(in crate::sim) fn len(&self) -> usize {
        self.ready.len() + self.next.len()
    }

    pub(in crate::sim) fn contains(&self, cell: IVec3) -> bool {
        let key = cell_key(cell);

        self.ready.contains(&key) || self.next.contains(&key)
    }

    pub(in crate::sim) fn unserved(&self) -> impl Iterator<Item = IVec3> + '_ {
        self.ready.iter().map(|key| cell_position(*key))
    }

    pub(in crate::sim) fn begin_tick(&mut self) {
        if self.ready.is_empty() {
            std::mem::swap(&mut self.ready, &mut self.next);
        }
    }

    pub(in crate::sim) fn wake(&mut self, cell: IVec3) {
        let key = cell_key(cell);

        if !self.ready.contains(&key) {
            self.next.insert(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::material::parse_override;

    fn table() -> PhysicalMaterialTable {
        parse_override("material 1 falling_granular solid=true")
            .unwrap_or_else(|rejections| panic!("{rejections:?}"))
    }

    fn world_with(cells: &[(IVec3, u8)]) -> World {
        let mut world = World::default();

        for (position, material) in cells {
            world.set_voxel(*position, *material);
        }

        world
    }

    fn mixed_world() -> World {
        world_with(&[
            (IVec3::new(1, 2, 3), 1),
            (IVec3::new(4, 5, 6), 0),
            (IVec3::new(-1, 0, 0), 1),
        ])
    }

    fn unserved(queue: &UpdateQueue) -> Vec<IVec3> {
        queue.unserved().collect()
    }

    fn order(queue: &UpdateQueue) -> Vec<IVec3> {
        queue
            .ready
            .iter()
            .chain(&queue.next)
            .map(|key| cell_position(*key))
            .collect()
    }

    #[test]
    fn a_scan_seeds_every_falling_granular_cell() {
        let mut queue = UpdateQueue::default();

        queue.seed(&mixed_world(), &table(), None);

        assert_eq!(queue.len(), 2);
        assert!(queue.contains(IVec3::new(1, 2, 3)));
        assert!(queue.contains(IVec3::new(-1, 0, 0)));
        assert!(!queue.contains(IVec3::new(4, 5, 6)));
    }

    #[test]
    fn a_provided_list_seeds_the_same_cells_as_the_scan() {
        let world = mixed_world();
        let table = table();
        let listed = [IVec3::new(1, 2, 3), IVec3::new(-1, 0, 0)];

        let mut scanned = UpdateQueue::default();
        scanned.seed(&world, &table, None);

        let mut seeded = UpdateQueue::default();
        seeded.seed(&world, &table, Some(&listed));

        assert_eq!(order(&seeded), order(&scanned));
    }

    #[test]
    fn a_seed_holds_every_cell_for_the_first_tick() {
        let mut queue = UpdateQueue::default();

        queue.seed(&mixed_world(), &table(), None);

        assert_eq!(
            unserved(&queue),
            vec![IVec3::new(-1, 0, 0), IVec3::new(1, 2, 3)]
        );
        assert!(queue.next.is_empty());

        queue.begin_tick();

        assert_eq!(unserved(&queue).len(), 2);
    }

    #[test]
    fn the_unserved_half_iterates_in_drain_order() {
        let mut queue = UpdateQueue::default();
        let cells = [
            IVec3::new(1, 5, 0),
            IVec3::new(0, 4, 9),
            IVec3::new(0, 4, 1),
            IVec3::new(3, 4, 1),
            IVec3::new(0, 6, 0),
            IVec3::new(0, 4, 1),
            IVec3::new(-1, 4, -1),
            IVec3::new(-9, 4, 0),
            IVec3::new(8, 4, 0),
            IVec3::new(9, 4, 8),
            IVec3::new(1, 3, 0),
        ];

        queue.seed(&World::default(), &table(), Some(&cells));

        assert_eq!(
            unserved(&queue),
            vec![
                IVec3::new(1, 3, 0),
                IVec3::new(-9, 4, 0),
                IVec3::new(-1, 4, -1),
                IVec3::new(0, 4, 1),
                IVec3::new(0, 4, 9),
                IVec3::new(3, 4, 1),
                IVec3::new(8, 4, 0),
                IVec3::new(9, 4, 8),
                IVec3::new(1, 5, 0),
                IVec3::new(0, 6, 0),
            ]
        );
    }

    #[test]
    fn a_destination_waits_for_the_next_tick() {
        let mut queue = UpdateQueue::default();

        queue.wake(IVec3::new(0, 5, 0));
        queue.begin_tick();
        queue.next.insert([4, 0, 0]);

        assert_eq!(unserved(&queue), vec![IVec3::new(0, 5, 0)]);
        assert!(queue.contains(IVec3::new(0, 4, 0)));
        assert_eq!(queue.len(), 2);

        queue.ready.clear();
        queue.begin_tick();

        assert_eq!(unserved(&queue), vec![IVec3::new(0, 4, 0)]);
    }

    #[test]
    fn a_wake_of_a_queued_cell_leaves_it_in_place() {
        let mut queue = UpdateQueue::default();

        queue.wake(IVec3::new(0, 5, 0));
        queue.wake(IVec3::new(0, 5, 0));

        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn a_wake_of_a_cell_the_queue_does_not_hold_waits_for_the_next_tick() {
        let mut queue = UpdateQueue::default();

        queue.begin_tick();
        queue.wake(IVec3::new(0, 3, 0));

        assert!(unserved(&queue).is_empty());
        assert!(queue.contains(IVec3::new(0, 3, 0)));
    }

    #[test]
    fn a_wake_after_the_tick_served_the_cell_queues_it_again() {
        let mut queue = UpdateQueue::default();
        let cell = IVec3::new(0, 5, 0);

        queue.wake(cell);
        queue.begin_tick();
        queue.ready.clear();
        queue.wake(cell);

        assert!(unserved(&queue).is_empty());
        assert!(queue.contains(cell));

        queue.begin_tick();

        assert_eq!(unserved(&queue), vec![cell]);
    }

    #[test]
    fn a_settled_cell_leaves_the_queue() {
        let mut queue = UpdateQueue::default();

        queue.wake(IVec3::new(0, 4, 0));
        queue.begin_tick();
        queue.ready.clear();

        assert_eq!(queue.len(), 0);
        assert!(!queue.contains(IVec3::new(0, 4, 0)));
    }
}
