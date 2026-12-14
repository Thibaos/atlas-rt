use glam::IVec3;

use crate::world::World;
use crate::world::diff::edit::{VoxelChange, VoxelEdit};
use crate::world::material::PhysicalMaterialTable;

use super::field::Field;
use super::queue::UpdateQueue;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParityPolicy {
    #[default]
    Alternate,
    AlwaysNegative,
}

pub(in crate::sim) type Drained = (Vec<VoxelEdit>, usize);

pub(in crate::sim) fn drain(
    world: &World,
    table: &PhysicalMaterialTable,
    queue: &mut UpdateQueue,
    parity: ParityPolicy,
) -> Drained {
    queue.begin_tick();

    let mut edits = Vec::new();
    let mut destinations = Vec::new();
    let mut woken = Vec::new();
    let mut processed = 0usize;

    {
        let mut field = Field::new(world, table, queue);

        for src in queue.unserved() {
            processed += 1;

            let Some(material) = field.grain(src) else {
                continue;
            };

            let below = src.with_y(src.y - 1);
            let dst = if field.open(below) {
                Some(below)
            } else if field.supports(below) {
                diagonal(&field, src, parity)
            } else {
                None
            };

            let Some(dst) = dst else {
                wake(&field, &mut woken, src.with_y(src.y + 1));

                continue;
            };

            field.apply_move(src, dst, material);
            edits.push(VoxelEdit {
                position: src,
                change: VoxelChange::Clear,
            });
            edits.push(VoxelEdit {
                position: dst,
                change: VoxelChange::Set(material),
            });
            destinations.push(dst);

            let above = src.y + 1;

            for x in [src.x, src.x - 1, src.x + 1] {
                wake(&field, &mut woken, IVec3::new(x, above, src.z));
            }
        }
    }

    queue.ready.clear();

    for cell in woken {
        queue.wake(cell);
    }

    for cell in destinations {
        queue.next.insert([cell.y, cell.x, cell.z]);
    }

    (edits, processed)
}

fn diagonal(field: &Field, src: IVec3, parity: ParityPolicy) -> Option<IVec3> {
    let order = if src.x.rem_euclid(2) == src.z.rem_euclid(2) {
        [0usize, 2]
    } else {
        [2, 0]
    };

    for side in order {
        let coordinate = if side == 0 { src.x } else { src.z };
        let near_first = parity == ParityPolicy::AlwaysNegative || coordinate.rem_euclid(2) == 1;

        for step in if near_first { [-1, 1] } else { [1, -1] } {
            let flank = if side == 0 {
                src.with_x(src.x + step)
            } else {
                src.with_z(src.z + step)
            };
            let target = flank.with_y(src.y - 1);

            if field.open(target) && field.open(flank) {
                return Some(target);
            }
        }
    }

    None
}

fn wake(field: &Field, requeued: &mut Vec<IVec3>, cell: IVec3) {
    if field.grain(cell).is_some() {
        requeued.push(cell);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::diff::batch::TrackedCoords;
    use crate::world::diff::edit::edit_world;
    use crate::world::material::parse_override;

    const GRAIN: u8 = 2;
    const PILLAR: u8 = 1;
    const FLOOR_Y: i32 = -8;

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

    fn queued(world: &World) -> UpdateQueue {
        let mut queue = UpdateQueue::default();

        queue.seed(world, &table(), None);

        queue
    }

    fn order(queue: &UpdateQueue) -> Vec<IVec3> {
        queue
            .ready
            .iter()
            .chain(&queue.next)
            .map(|key| IVec3::new(key[1], key[0], key[2]))
            .collect()
    }

    fn clear(x: i32, y: i32, z: i32) -> VoxelEdit {
        VoxelEdit {
            position: IVec3::new(x, y, z),
            change: VoxelChange::Clear,
        }
    }

    fn set(x: i32, y: i32, z: i32, material: u8) -> VoxelEdit {
        VoxelEdit {
            position: IVec3::new(x, y, z),
            change: VoxelChange::Set(material),
        }
    }

    fn row() -> World {
        let mut cells = Vec::new();

        for x in 0..5 {
            cells.push((IVec3::new(x, 5, 0), GRAIN));
        }

        world_of(&cells)
    }

    fn column() -> World {
        let mut cells = Vec::new();

        for y in 1..=5 {
            cells.push((IVec3::new(0, y, 0), GRAIN));
        }

        world_of(&cells)
    }

    fn sphere(radius: i32, floor_y: i32) -> World {
        let mut cells = Vec::new();

        for x in -radius..=radius {
            for z in -radius..=radius {
                cells.push((IVec3::new(x, floor_y, z), PILLAR));
            }
        }

        for x in -radius..=radius {
            for y in -radius..=radius {
                for z in -radius..=radius {
                    if x * x + y * y + z * z <= radius * radius {
                        cells.push((IVec3::new(x, y + 8, z), GRAIN));
                    }
                }
            }
        }

        world_of(&cells)
    }

    fn vertical_span(cells: &[IVec3]) -> i32 {
        let lowest = cells.iter().map(|cell| cell.y).min();
        let highest = cells.iter().map(|cell| cell.y).max();

        highest.unwrap_or_default() - lowest.unwrap_or_default()
    }

    fn held(world: &World) -> Vec<IVec3> {
        let mut cells: Vec<IVec3> = world
            .iter_voxels()
            .filter(|(_, material)| *material == GRAIN)
            .map(|(position, _)| position)
            .collect();

        cells.sort_unstable_by_key(|cell| cell.to_array());

        cells
    }

    fn step(world: &mut World, queue: &mut UpdateQueue) -> Vec<VoxelEdit> {
        let edits = drain(world, &table(), queue, ParityPolicy::Alternate).0;

        edit_world(world, &edits, &TrackedCoords::default())
            .unwrap_or_else(|error| panic!("the edits must apply: {error}"));

        edits
    }

    #[test]
    fn a_tick_serves_every_queued_cell() {
        let world = row();
        let mut queue = queued(&world);
        let drained = drain(&world, &table(), &mut queue, ParityPolicy::Alternate);

        assert_eq!(drained.1, 5);
        assert_eq!(drained.0.len(), 10);
        assert!(queue.unserved().next().is_none());
        assert_eq!(queue.len(), 5);
    }

    #[test]
    fn a_column_advances_every_grain_one_cell_in_one_tick() {
        let mut world = column();
        let mut queue = queued(&world);
        let edits = drain(&world, &table(), &mut queue, ParityPolicy::Alternate).0;

        assert_eq!(
            edits,
            vec![
                clear(0, 1, 0),
                set(0, 0, 0, GRAIN),
                clear(0, 2, 0),
                set(0, 1, 0, GRAIN),
                clear(0, 3, 0),
                set(0, 2, 0, GRAIN),
                clear(0, 4, 0),
                set(0, 3, 0, GRAIN),
                clear(0, 5, 0),
                set(0, 4, 0, GRAIN),
            ]
        );

        edit_world(&mut world, &edits, &TrackedCoords::default())
            .unwrap_or_else(|error| panic!("the edits must apply: {error}"));

        assert_eq!(
            held(&world),
            (0..5).map(|y| IVec3::new(0, y, 0)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_sphere_falls_with_an_unchanged_span_and_one_cell_per_grain() {
        let mut world = sphere(3, FLOOR_Y);
        let mut queue = queued(&world);
        let resting = held(&world);
        let resting_span = vertical_span(&resting);
        let lowest = resting.iter().map(|cell| cell.y).min().unwrap_or_default();
        let landing = lowest - (FLOOR_Y + 1);

        for tick in 1..=landing {
            step(&mut world, &mut queue);

            let fallen: Vec<IVec3> = resting
                .iter()
                .map(|cell| cell.with_y(cell.y - tick))
                .collect();

            assert_eq!(held(&world), fallen);
            assert_eq!(vertical_span(&fallen), resting_span);
        }

        assert_eq!(
            held(&world)
                .iter()
                .map(|cell| cell.y)
                .min()
                .unwrap_or_default(),
            FLOOR_Y + 1
        );
    }

    #[test]
    fn a_grain_takes_the_diagonal_an_earlier_move_vacated_in_the_same_tick() {
        let world = world_of(&[
            (IVec3::new(4, 1, 6), PILLAR),
            (IVec3::new(6, 1, 6), PILLAR),
            (IVec3::new(7, 1, 6), GRAIN),
            (IVec3::new(4, 2, 6), GRAIN),
            (IVec3::new(6, 2, 6), GRAIN),
        ]);
        let mut queue = queued(&world);
        let edits = drain(&world, &table(), &mut queue, ParityPolicy::Alternate).0;

        assert_eq!(
            edits,
            vec![
                clear(7, 1, 6),
                set(7, 0, 6, GRAIN),
                clear(4, 2, 6),
                set(5, 1, 6, GRAIN),
                clear(6, 2, 6),
                set(7, 1, 6, GRAIN),
            ]
        );
        assert_eq!(
            order(&queue),
            vec![
                IVec3::new(7, 0, 6),
                IVec3::new(5, 1, 6),
                IVec3::new(7, 1, 6),
                IVec3::new(6, 2, 6),
            ]
        );
    }

    #[test]
    fn a_move_wakes_the_settled_grain_above_it() {
        let world = world_of(&[(IVec3::new(0, 2, 0), GRAIN), (IVec3::new(0, 1, 0), GRAIN)]);
        let mut queue = UpdateQueue::default();

        queue.wake(IVec3::new(0, 1, 0));

        let edits = drain(&world, &table(), &mut queue, ParityPolicy::Alternate).0;

        assert_eq!(edits, vec![clear(0, 1, 0), set(0, 0, 0, GRAIN)]);
        assert!(queue.contains(IVec3::new(0, 2, 0)));
    }

    fn scattered() -> World {
        let mut cells = Vec::new();

        for x in [0, 4, 8, 12, 16, 20] {
            cells.push((IVec3::new(x, 5, 0), GRAIN));
        }

        world_of(&cells)
    }

    #[test]
    fn a_tick_serves_every_grain_once_and_queues_their_destinations() {
        let mut world = scattered();
        let mut queue = queued(&world);

        assert_eq!(queue.len(), 6);

        step(&mut world, &mut queue);

        assert_eq!(
            held(&world),
            (0..6)
                .map(|index| IVec3::new(index * 4, 4, 0))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            order(&queue),
            (0..6)
                .map(|index| IVec3::new(index * 4, 4, 0))
                .collect::<Vec<_>>()
        );

        step(&mut world, &mut queue);

        assert!(held(&world).iter().all(|cell| cell.y == 3));
    }

    #[test]
    fn a_sequence_repeats_exactly() {
        let mut first_world = row();
        let mut first = queued(&first_world);
        let mut second_world = row();
        let mut second = queued(&second_world);

        for _ in 0..6 {
            let edits = step(&mut first_world, &mut first);
            let repeat = step(&mut second_world, &mut second);

            assert_eq!(edits, repeat);
            assert_eq!(order(&first), order(&second));
        }
    }
}
