use glam::{IVec3, Mat4, Vec3, Vec4};

use crate::render::pipeline::PROJ_FAR;
use crate::world::World;
use crate::world::grid::in_lattice;

const AXES: [IVec3; 3] = [IVec3::X, IVec3::Y, IVec3::Z];

#[derive(Clone, Copy, Debug)]
pub struct Ray {
    pub origin: Vec3,
    pub direction: Vec3,
    pub t_max: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct VoxelHit {
    pub voxel: IVec3,
    pub normal: IVec3,
    pub t: f32,
    pub material: u8,
}

impl Ray {
    pub fn new(origin: Vec3, direction: Vec3) -> Self {
        Self {
            origin,
            direction: direction.normalize_or_zero(),
            t_max: f32::INFINITY,
        }
    }

    pub const fn with_max_distance(self, t_max: f32) -> Self {
        Self { t_max, ..self }
    }
}

impl World {
    pub fn raycast(&self, ray: Ray) -> Option<VoxelHit> {
        raycast(self, ray)
    }
}

pub fn screen_center_ray(proj_inverse: Mat4, view_inverse: Mat4) -> Ray {
    let origin = view_inverse.transform_point3(Vec3::ZERO);
    let eye = proj_inverse
        .mul_vec4(Vec4::new(0.0, 0.0, -1.0, 1.0))
        .truncate()
        .normalize_or_zero();
    let direction = view_inverse.transform_vector3(eye).normalize_or_zero();

    Ray {
        origin,
        direction,
        t_max: PROJ_FAR,
    }
}

fn crossed_normal(axis: usize, direction: Vec3) -> IVec3 {
    let mut normal = [0i32; 3];
    normal[axis] = 1 - 2 * i32::from(direction.to_array()[axis] > 0.0);

    IVec3::from_array(normal)
}

fn raycast(world: &World, ray: Ray) -> Option<VoxelHit> {
    let Ray {
        origin,
        direction,
        t_max,
    } = ray;

    let start = origin.floor().as_ivec3();

    in_lattice(start).then_some(())?;

    let mut current = start;
    let origin_components = origin.to_array();
    let direction_components = direction.to_array();
    let start_axis = direction_components
        .iter()
        .position(|component| *component != 0.0)
        .unwrap_or(2);
    let start_components = start.to_array();
    let mut steps = [1i32; 3];
    let mut next = [f32::INFINITY; 3];
    let mut delta = [f32::INFINITY; 3];

    for axis in 0..3 {
        let component = direction_components[axis];

        if component == 0.0 {
            continue;
        }

        let positive = component > 0.0;
        steps[axis] = 2 * i32::from(positive) - 1;
        let boundary = (start_components[axis] + i32::from(positive)) as f32;
        next[axis] = (boundary - origin_components[axis]) / component;
        delta[axis] = steps[axis] as f32 / component;
    }

    let mut entered: Option<usize> = None;
    let mut entry_t = 0.0;

    loop {
        let material = world.get_voxel(&current);

        if let Some(material) = material {
            let normal = crossed_normal(entered.unwrap_or(start_axis), direction);

            return Some(VoxelHit {
                voxel: current,
                normal,
                t: entry_t,
                material,
            });
        }

        for axis in 0..3 {
            while next[axis] < entry_t {
                next[axis] += delta[axis];
            }
        }

        let mut axis = 0;

        for index in 1..3 {
            if next[index] < next[axis] {
                axis = index;
            }
        }

        let crossing = next[axis];

        (crossing < t_max).then_some(())?;

        let stepped = current + AXES[axis] * steps[axis];

        in_lattice(stepped).then_some(())?;

        next[axis] = crossing + delta[axis];
        current = stepped;
        entered = Some(axis);
        entry_t = crossing;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{camera::camera_view, pipeline::PROJ_NEAR};

    const FOV: f32 = std::f32::consts::FRAC_PI_2;
    const TOLERANCE: f32 = 1.0e-3;

    fn world_with(voxels: &[(IVec3, u8)]) -> World {
        let mut world = World::default();

        for (position, material) in voxels {
            world.set_voxel(*position, *material);
        }

        world
    }

    fn near(actual: f32, expected: f32) -> bool {
        (actual - expected).abs() < TOLERANCE
    }

    fn landed_on_the_named_face(hit: &VoxelHit, ray: &Ray) {
        let landed = ray.origin + ray.direction * hit.t;
        let inside = landed - hit.voxel.as_vec3();
        let [x, y, z] = [inside.x, inside.y, inside.z];
        let x_edge = near(x, 0.0) || near(x, 1.0);
        let y_edge = near(y, 0.0) || near(y, 1.0);
        let z_edge = near(z, 0.0) || near(z, 1.0);
        let reached = if hit.normal.x != 0 {
            x_edge
        } else if hit.normal.y != 0 {
            y_edge
        } else {
            z_edge
        };
        let within = [x, y, z]
            .into_iter()
            .all(|axis| axis > -TOLERANCE && axis < 1.0 + TOLERANCE);

        assert!(
            reached && within,
            "the hit point {landed:?} is not on the {:?} face of {:?}",
            hit.normal,
            hit.voxel
        );
    }

    fn hit(world: &World, ray: Ray) -> VoxelHit {
        let origin = ray.origin;

        world
            .raycast(ray)
            .unwrap_or_else(|| panic!("expected a hit from {origin:?}"))
    }

    #[test]
    fn a_ray_down_an_axis_hits_the_voxel_on_it() {
        let world = world_with(&[(IVec3::ZERO, 7)]);
        let result = hit(&world, Ray::new(Vec3::new(-5.0, 0.5, 0.5), Vec3::X));

        assert_eq!(result.voxel, IVec3::ZERO);
        assert_eq!(result.normal, IVec3::new(-1, 0, 0));
        assert!(near(result.t, 5.0));
        assert_eq!(result.material, 7);
    }

    #[test]
    fn a_ray_that_misses_reports_nothing() {
        let world = world_with(&[(IVec3::ZERO, 7)]);

        assert!(
            world
                .raycast(Ray::new(Vec3::new(-5.0, 4.5, 0.5), Vec3::X))
                .is_none()
        );
        assert!(
            World::default()
                .raycast(Ray::new(Vec3::ZERO, Vec3::X))
                .is_none()
        );
    }

    #[test]
    fn a_wall_reports_its_first_voxel() {
        let world = world_with(&[(IVec3::ZERO, 3), (IVec3::X, 4)]);
        let result = hit(&world, Ray::new(Vec3::new(-5.0, 0.5, 0.5), Vec3::X));

        assert_eq!(result.voxel, IVec3::ZERO);
        assert_eq!(result.material, 3);
    }

    #[test]
    fn an_origin_on_a_cell_boundary_belongs_to_the_cell_it_heads_into() {
        let world = world_with(&[(IVec3::new(0, 400, 500), 9)]);
        let forward = hit(&world, Ray::new(Vec3::new(0.0, 400.5, 500.5), Vec3::X));

        assert_eq!(forward.voxel, IVec3::new(0, 400, 500));
        assert_eq!(forward.normal, IVec3::new(-1, 0, 0));
        assert!(near(forward.t, 0.0));

        let backward = hit(&world, Ray::new(Vec3::new(0.0, 400.5, 500.5), Vec3::NEG_X));

        assert_eq!(backward.voxel, IVec3::new(0, 400, 500));
        assert_eq!(backward.normal, IVec3::new(1, 0, 0));
        assert!(near(backward.t, 0.0));
    }

    #[test]
    fn an_origin_inside_a_voxel_hits_it_at_zero() {
        let world = world_with(&[(IVec3::ZERO, 11)]);
        let result = hit(&world, Ray::new(Vec3::new(0.5, 0.5, 0.5), Vec3::X));

        assert_eq!(result.voxel, IVec3::ZERO);
        assert_eq!(result.normal, IVec3::new(-1, 0, 0));
        assert!(near(result.t, 0.0));
    }

    #[test]
    fn a_ray_parallel_to_a_face_hits_the_cell_it_starts_on() {
        let world = world_with(&[(IVec3::ZERO, 5)]);
        let result = hit(&world, Ray::new(Vec3::new(0.5, 0.5, 0.5), Vec3::Y));

        assert_eq!(result.voxel, IVec3::ZERO);
        assert_eq!(result.normal, IVec3::new(0, -1, 0));
        assert!(near(result.t, 0.0));
    }

    #[test]
    fn a_ray_short_of_the_voxel_reports_nothing() {
        let world = world_with(&[(IVec3::ZERO, 7)]);
        let ray = Ray::new(Vec3::new(-5.0, 0.5, 0.5), Vec3::X).with_max_distance(4.0);

        assert!(world.raycast(ray).is_none());
    }

    #[test]
    fn an_origin_outside_the_lattice_reports_nothing() {
        let world = world_with(&[(IVec3::ZERO, 7)]);
        let far = Vec3::splat(5000.0);

        assert!(world.raycast(Ray::new(far, Vec3::X)).is_none());
    }

    #[test]
    fn the_constructor_normalizes_the_direction() {
        let ray = Ray::new(Vec3::ZERO, Vec3::new(0.0, 0.0, 12.0));

        assert!(near(ray.direction.length(), 1.0));
        assert!(near(ray.direction.z, 1.0));
    }

    #[test]
    fn a_shortest_path_crossing_two_axes_enters_through_the_later_face() {
        let world = world_with(&[(IVec3::ZERO, 3)]);
        let origin = Vec3::new(-1.5, 1.5, 0.5);
        let ray = Ray::new(origin, Vec3::new(1.0, -1.0, 0.0));
        let result = hit(&world, ray);

        assert_eq!(result.voxel, IVec3::ZERO);
        assert_eq!(result.normal, IVec3::new(-1, 0, 0));
        assert!(near(result.t, 1.5 * 2.0_f32.sqrt()));
        landed_on_the_named_face(&result, &ray);
    }

    #[test]
    fn a_hit_lands_on_the_face_its_normal_names() {
        let world = world_with(&[(IVec3::ZERO, 7)]);
        let origin = Vec3::new(-5.0, 0.5, 0.5);
        let ray = Ray::new(origin, Vec3::X);
        let result = hit(&world, ray);

        assert_eq!(result.normal, IVec3::new(-1, 0, 0));
        assert!(
            result.normal.as_vec3().dot(ray.direction) < 0.0,
            "the normal {:?} does not face the ray {ray:?}",
            result.normal
        );

        landed_on_the_named_face(&result, &ray);
    }

    #[test]
    fn a_material_survives_as_a_palette_index() {
        let world = world_with(&[(IVec3::new(0, 400, 500), 200)]);
        let ray = Ray::new(Vec3::new(5.0, 400.5, 500.5), Vec3::NEG_X);

        assert_eq!(u32::from(hit(&world, ray).material), 200);
    }

    #[test]
    fn the_center_ray_follows_the_cameras_forward_axis() {
        let eye = Vec3::new(31.0, 300.0, 500.0);
        let axes = [Vec3::X, Vec3::Y, Vec3::Z];
        let view = camera_view(eye, axes);
        let proj =
            glam::camera::lh::proj::vulkan::perspective(FOV, 16.0 / 9.0, PROJ_NEAR, PROJ_FAR);
        let ray = screen_center_ray(proj.inverse(), view.inverse());

        assert!(near(ray.origin.distance(eye), 0.0));
        assert!(near(ray.direction.distance(Vec3::Z), 0.0));
    }
}
