use glam::{IVec3, Vec3};

use crate::sim::profile::PlayerProfile;
use crate::world::grid::in_lattice;

use super::field::Field;

const EPSILON: f32 = 1.0e-3;

const CONTACT: f32 = 1.1e-2;

#[derive(Clone, Copy, Debug)]
pub(in crate::sim) enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    const ACROSS: [[Self; 2]; 3] = [[Self::Y, Self::Z], [Self::X, Self::Z], [Self::X, Self::Y]];

    const fn across(self) -> [Self; 2] {
        Self::ACROSS[self as usize]
    }

    pub(in crate::sim) fn coordinate(self, cell: IVec3) -> i32 {
        cell.to_array()[self as usize]
    }

    pub(in crate::sim) fn get(self, position: Vec3) -> f32 {
        position.to_array()[self as usize]
    }

    pub(in crate::sim) fn set(self, position: Vec3, value: f32) -> Vec3 {
        let mut values = position.to_array();
        values[self as usize] = value;
        Vec3::from_array(values)
    }

    fn extent(self, profile: PlayerProfile) -> (f32, f32) {
        let behind = match self {
            Self::X => profile.width * 0.5,
            Self::Y => 0.0,
            Self::Z => profile.depth * 0.5,
        };
        let ahead = if matches!(self, Self::Y) {
            profile.body_height
        } else {
            behind
        };

        (behind, ahead)
    }

    pub(in crate::sim) fn min(self, feet: Vec3, profile: PlayerProfile) -> f32 {
        self.get(feet) - self.extent(profile).0
    }

    pub(in crate::sim) fn max(self, feet: Vec3, profile: PlayerProfile) -> f32 {
        self.get(feet) + self.extent(profile).1
    }
}

pub(in crate::sim) fn bounds(feet: Vec3, profile: PlayerProfile) -> (Vec3, Vec3) {
    let half = Vec3::new(profile.width * 0.5, 0.0, profile.depth * 0.5);
    let max = Vec3::new(
        feet.x + half.x,
        feet.y + profile.body_height,
        feet.z + half.z,
    );

    (feet - half, max)
}

pub(in crate::sim) fn sweep(
    field: &Field,
    feet: Vec3,
    profile: PlayerProfile,
    axis: Axis,
    delta: f32,
) -> (Vec3, Option<IVec3>) {
    if delta == 0.0 {
        return (feet, None);
    }

    let (behind, ahead) = axis.extent(profile);
    let lo = axis.get(feet) - behind;
    let hi = axis.get(feet) + ahead;
    let [first, second] = axis.across();
    let mut ranges = [(0i32, 0i32); 3];
    let range = |low: f32, high: f32| (low.floor() as i32 - 1, high.floor() as i32 + 1);

    ranges[axis as usize] = range(lo.min(hi + delta), hi.max(lo + delta));

    for current in [first, second] {
        ranges[current as usize] = range(current.min(feet, profile), current.max(feet, profile));
    }

    let positive = delta > 0.0;
    let mut limit = if positive { hi + delta } else { lo + delta };
    let mut contact: Option<IVec3> = None;
    let first_min = first.min(feet, profile);
    let first_max = first.max(feet, profile);
    let second_min = second.min(feet, profile);
    let second_max = second.max(feet, profile);

    for x in ranges[0].0..=ranges[0].1 {
        for y in ranges[1].0..=ranges[1].1 {
            for z in ranges[2].0..=ranges[2].1 {
                let cell = IVec3::new(x, y, z);

                if !field.blocks(cell)
                    || !spans(first.coordinate(cell) as f32, first_min, first_max)
                    || !spans(second.coordinate(cell) as f32, second_min, second_max)
                {
                    continue;
                }

                let face = axis.coordinate(cell) as f32;
                let stop = if positive { face } else { face + 1.0 };
                let reachable = if positive {
                    stop >= hi - EPSILON && stop < hi + delta && stop < limit
                } else {
                    stop <= lo + EPSILON && stop > lo + delta && stop > limit
                };

                if reachable {
                    limit = stop;
                    contact = Some(cell);
                }
            }
        }
    }

    let feet = match contact {
        None => axis.set(feet, axis.get(feet) + delta),
        Some(_) if positive => axis.set(feet, limit - ahead),
        Some(_) => axis.set(feet, limit + behind),
    };

    (feet, contact)
}

pub(in crate::sim) fn overlapping<'a>(
    field: &'a Field<'a>,
    feet: Vec3,
    profile: PlayerProfile,
) -> impl Iterator<Item = IVec3> + 'a {
    let (min, max) = bounds(feet, profile);

    hits(field, min, max)
}

fn hits<'a>(field: &'a Field<'a>, min: Vec3, max: Vec3) -> impl Iterator<Item = IVec3> + 'a {
    cells(min + Vec3::splat(EPSILON), max - Vec3::splat(EPSILON))
        .filter(move |cell| field.blocks(*cell))
}

pub(in crate::sim) fn blocked(field: &Field, min: Vec3, max: Vec3) -> bool {
    hits(field, min, max).next().is_some()
}

pub(in crate::sim) fn grounded(field: &Field, feet: Vec3, profile: PlayerProfile) -> bool {
    let face = feet.y.round();

    if (face - feet.y).abs() >= CONTACT {
        return false;
    }

    let (min, max) = bounds(feet, profile);
    let row = face as i32 - 1;
    let xs = span(min.x, max.x);
    let zs = span(min.z, max.z);
    let over_z = |x: i32| zs.clone().all(|z| field.blocks(IVec3::new(x, row, z)));
    let over_x = |z: i32| xs.clone().all(|x| field.blocks(IVec3::new(x, row, z)));
    let held = xs
        .clone()
        .any(|x| zs.clone().any(|z| field.blocks(IVec3::new(x, row, z))));

    held || (xs.start() == xs.end()
        && over_z(xs.start().saturating_sub(1))
        && over_z(xs.end().saturating_add(1)))
        || (zs.start() == zs.end()
            && over_x(zs.start().saturating_sub(1))
            && over_x(zs.end().saturating_add(1)))
}

fn span(min: f32, max: f32) -> std::ops::RangeInclusive<i32> {
    ((min + EPSILON).floor() as i32)..=((max - EPSILON).floor() as i32)
}

pub(in crate::sim) fn step_rise(
    field: &Field,
    feet: Vec3,
    profile: PlayerProfile,
    contact: IVec3,
) -> Option<f32> {
    if profile.step_height == 0 {
        return None;
    }

    let column = IVec3::new(contact.x, 0, contact.z);
    let lo = feet.y.round() as i32;
    let hi = (feet.y + profile.step_height as f32 - 1.0 + EPSILON).floor() as i32;
    let bottom = (lo..=hi).find(|&y| field.blocks(column.with_y(y)))?;
    let top = (bottom + 1..)
        .take_while(|&y| in_lattice(column.with_y(y)) && field.blocks(column.with_y(y)))
        .last()
        .unwrap_or(bottom)
        + 1;

    let rise = top as f32 - feet.y;

    (rise >= EPSILON && rise <= profile.step_height as f32 + EPSILON).then_some(rise)
}

fn spans(value: f32, min: f32, max: f32) -> bool {
    value < max - EPSILON && value + 1.0 > min + EPSILON
}

pub(in crate::sim) fn footprint(
    feet: Vec3,
    profile: PlayerProfile,
    bottom: f32,
    top: f32,
) -> impl Iterator<Item = IVec3> {
    let (min, max) = bounds(feet, profile);

    cells(
        Vec3::new(min.x, feet.y - bottom, min.z),
        Vec3::new(max.x, feet.y + top, max.z),
    )
}

fn cells(min: Vec3, max: Vec3) -> impl Iterator<Item = IVec3> {
    let start = min.floor().as_ivec3();
    let end = max.ceil().as_ivec3() - IVec3::ONE;

    (start.x..=end.x).flat_map(move |x| {
        (start.y..=end.y).flat_map(move |y| (start.z..=end.z).map(move |z| IVec3::new(x, y, z)))
    })
}
