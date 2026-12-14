use std::collections::HashMap;
use std::ops::Neg;

use dot_vox::{Dict, DotVoxData, Frame, Model, Rotation, SceneNode, ShapeModel, Size, Voxel};
use glam::{
    DMat4, DQuat, DVec3, DVec4, IVec3, IVec4, Mat4, Quat, UVec3, Vec3A, Vec3Swizzles, Vec4Swizzles,
};
use tracing::info;

use std::hash::{Hash, Hasher};

use rustc_hash::FxHasher;

use super::World;
use super::grid;
use super::load::build::load_unbudgeted;
use super::load::scene_graph::{PlacedModel, VoxelPlacement, placements};

#[derive(Debug)]
pub(crate) struct ModelSpec {
    pub(crate) size: (u32, u32, u32),
    pub(crate) voxels: Vec<Voxel>,
    pub(crate) rotation: u8,
    pub(crate) translation: [i32; 3],
}

pub(crate) fn scene_fixture(specs: &[ModelSpec]) -> DotVoxData {
    let children: Vec<u32> = (0..specs.len()).map(|k| (2 * k + 1) as u32).collect();
    let mut scenes = vec![SceneNode::Group {
        attributes: Dict::new(),
        children,
    }];

    let mut models = Vec::new();
    for (k, spec) in specs.iter().enumerate() {
        let mut frame = Dict::new();
        frame.insert("_r".to_owned(), spec.rotation.to_string());
        frame.insert(
            "_t".to_owned(),
            format!(
                "{} {} {}",
                spec.translation[0], spec.translation[1], spec.translation[2]
            ),
        );

        scenes.push(SceneNode::Transform {
            attributes: Dict::new(),
            frames: vec![Frame::new(frame)],
            child: (2 * k + 2) as u32,
            layer_id: 0,
        });
        scenes.push(SceneNode::Shape {
            attributes: Dict::new(),
            models: vec![ShapeModel {
                model_id: k as u32,
                attributes: Dict::new(),
            }],
        });
        models.push(Model {
            size: Size {
                x: spec.size.0,
                y: spec.size.1,
                z: spec.size.2,
            },
            voxels: spec.voxels.clone(),
        });
    }

    DotVoxData {
        version: 200,
        index_map: Vec::new(),
        models,
        palette: Vec::new(),
        materials: Vec::new(),
        scenes,
        layers: Vec::new(),
    }
}

const TRANSLATIONS: &[i32] = &[
    0, 1, -1, 3, -3, 2047, -2047, 2048, -2048, 2049, -2049, 100_000, -100_000, 1_000_000,
    -1_000_000,
];

pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub(crate) fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

pub(crate) fn rotation_bytes() -> Vec<u8> {
    (0u8..128)
        .filter(|byte| {
            let first = byte & 0b11;
            let second = (byte >> 2) & 0b11;
            first != 0b11 && second != 0b11 && first != second
        })
        .collect()
}

pub(crate) fn u8_below(rng: &mut Rng, bound: u64) -> u8 {
    u8::try_from(rng.below(bound)).unwrap_or(u8::MAX)
}

pub(super) fn expect_error<T, E>(result: Result<T, E>, message: &str) -> E {
    match result {
        Ok(_) => panic!("{message}"),
        Err(error) => error,
    }
}

fn random_size(rng: &mut Rng) -> (u32, u32, u32) {
    let mut axis = || {
        if rng.below(8) == 0 {
            250 + rng.below(7) as u32
        } else {
            1 + rng.below(8) as u32
        }
    };
    (axis(), axis(), axis())
}

fn random_voxels(rng: &mut Rng, size: (u32, u32, u32)) -> Vec<Voxel> {
    let count = 1 + rng.below(12) as usize;
    (0..count)
        .map(|_| Voxel {
            x: rng.below(size.0 as u64) as u8,
            y: rng.below(size.1 as u64) as u8,
            z: rng.below(size.2 as u64) as u8,
            i: rng.below(256) as u8,
        })
        .collect()
}

fn random_translation(rng: &mut Rng) -> [i32; 3] {
    let mut pick = || {
        if rng.below(2) == 0 {
            TRANSLATIONS[rng.below(TRANSLATIONS.len() as u64) as usize]
        } else {
            (rng.below(4_000_001) as i64 - 2_000_000) as i32
        }
    };
    [pick(), pick(), pick()]
}

fn collected_models(data: &DotVoxData) -> Vec<PlacedModel<'_>> {
    placements(data)
}

fn rounded(value: f64) -> i32 {
    (value + 0.5).floor() as i32
}

fn legacy_float_transform(translation: IVec3, rotation: Rotation, size: UVec3) -> Mat4 {
    use std::ops::{Add, Mul, Sub};

    let mut translation = translation.as_vec3a().xzy();
    translation.z *= -1.0;

    let (quat, scale) = rotation.to_quat_scale();
    let quat = Quat::from_array(quat);
    let quat = Quat::from_xyzw(quat.x, quat.z, -quat.y, quat.w);
    let scale = Vec3A::from_array(scale).xzy();

    let mut offset = Vec3A::new(
        if size.x.is_multiple_of(2) { 0.0 } else { 0.5 },
        if size.z.is_multiple_of(2) { 0.0 } else { 0.5 },
        if size.y.is_multiple_of(2) { 0.0 } else { -0.5 },
    );

    offset = quat.mul_vec3a(offset);

    let center = quat.mul_vec3a(size.xzy().as_vec3a().mul(0.5));

    Mat4::from_scale_rotation_translation(
        scale.into(),
        quat,
        translation.sub(center.mul(scale)).add(offset).into(),
    )
}

fn exact_oracle_transform(translation: IVec3, rotation: Rotation, size: UVec3) -> DMat4 {
    let (quat, scale) = rotation.to_quat_scale();
    let quat = DQuat::from_xyzw(
        f64::from(quat[0]),
        f64::from(quat[1]),
        f64::from(quat[2]),
        f64::from(quat[3]),
    );
    let quat = DQuat::from_xyzw(quat.x, quat.z, -quat.y, quat.w);
    let scale = DVec3::new(
        f64::from(scale[0]),
        f64::from(scale[2]),
        f64::from(scale[1]),
    );

    let translation = DVec3::new(
        f64::from(translation.x),
        f64::from(translation.z),
        -f64::from(translation.y),
    );

    let mut offset = DVec3::new(
        if size.x & 1 == 1 { 0.5 } else { 0.0 },
        if size.z & 1 == 1 { 0.5 } else { 0.0 },
        if size.y & 1 == 1 { -0.5 } else { 0.0 },
    );
    offset = quat.mul_vec3(offset);

    let center =
        quat.mul_vec3(DVec3::new(f64::from(size.x), f64::from(size.z), f64::from(size.y)) * 0.5);

    DMat4::from_scale_rotation_translation(scale, quat, translation - center * scale + offset)
}

fn exact_oracle_map(data: &DotVoxData) -> HashMap<IVec3, u8> {
    let mut map = HashMap::new();
    for (translation, rotation, size, voxels) in collected_models(data) {
        let transform = exact_oracle_transform(translation, rotation, size);
        for voxel in voxels {
            let local = DVec3::new(
                f64::from(voxel.x),
                f64::from(voxel.z),
                f64::from(size.y) - f64::from(voxel.y) - 1.0,
            );
            let placed = transform.mul_vec4(DVec4::new(local.x, local.y, local.z, 1.0));
            let position = IVec3::new(rounded(placed.x), rounded(placed.y), -rounded(placed.z));
            if grid::in_lattice(position) {
                map.insert(position, voxel.i);
            }
        }
    }
    map
}

fn legacy_float_map(data: &DotVoxData) -> HashMap<IVec3, u8> {
    let mut map = HashMap::new();
    for (translation, rotation, size, voxels) in collected_models(data) {
        let transform = legacy_float_transform(translation, rotation, size);
        for voxel in voxels.iter().copied() {
            let local = UVec3::new(
                u32::from(voxel.x),
                u32::from(voxel.z),
                size.y.strict_sub(u32::from(voxel.y)).strict_sub(1),
            )
            .as_ivec3();
            let position = IVec4::new(local.x, local.y, local.z, 1).as_vec4();
            let position = (transform.mul_vec4(position)).xyz().as_ivec3();
            let position = IVec3::new(position.x, position.y, position.z.neg());
            if grid::in_lattice(position) {
                map.insert(position, voxel.i);
            }
        }
    }
    map
}

fn production_map(data: &DotVoxData) -> HashMap<IVec3, u8> {
    World::new(data).iter_voxels().collect()
}

#[test]
fn a_scene_less_model_keeps_its_direct_model_coordinates() {
    let data = DotVoxData {
        version: 150,
        index_map: Vec::new(),
        models: vec![Model {
            size: Size { x: 3, y: 2, z: 4 },
            voxels: vec![Voxel {
                x: 2,
                y: 1,
                z: 3,
                i: 7,
            }],
        }],
        palette: Vec::new(),
        materials: Vec::new(),
        scenes: Vec::new(),
        layers: Vec::new(),
    };

    assert_eq!(production_map(&data).get(&IVec3::new(2, 3, 1)), Some(&7));
}

pub(crate) fn random_specs(rng: &mut Rng, rotation: u8) -> Vec<ModelSpec> {
    let mut specs = Vec::new();
    for _ in 0..(1 + rng.below(4)) {
        let size = random_size(rng);
        specs.push(ModelSpec {
            size,
            voxels: random_voxels(rng, size),
            rotation,
            translation: random_translation(rng),
        });
    }
    specs
}

#[test]
fn integer_placement_matches_exact_oracle_on_randomized_scenes() {
    let mut rng = Rng::new(0x5EED_2024);
    let valid_rotations = rotation_bytes();

    for rotation in &valid_rotations {
        for _ in 0..8 {
            let specs = random_specs(&mut rng, *rotation);
            let data = scene_fixture(&specs);
            assert_eq!(
                production_map(&data),
                exact_oracle_map(&data),
                "rotation {rotation:#010b}, specs {specs:?}"
            );
        }
    }

    for _ in 0..32 {
        let specs: Vec<ModelSpec> = (0..(1 + rng.below(4)))
            .map(|_| {
                let size = random_size(&mut rng);
                ModelSpec {
                    size,
                    voxels: random_voxels(&mut rng, size),
                    rotation: valid_rotations[rng.below(valid_rotations.len() as u64) as usize],
                    translation: random_translation(&mut rng),
                }
            })
            .collect();
        let data = scene_fixture(&specs);
        assert_eq!(
            production_map(&data),
            exact_oracle_map(&data),
            "specs {specs:?}"
        );
    }
}

#[test]
fn integer_placement_matches_legacy_float_on_exact_quaternion_classes() {
    let exact_pairs = [(0u8, 1u8), (1, 2), (2, 0)];
    let mut rng = Rng::new(0x00C0_FFEE);

    for rotation in rotation_bytes() {
        let pair = (rotation & 0b11, (rotation >> 2) & 0b11);
        if !exact_pairs.contains(&pair) {
            continue;
        }

        for _ in 0..8 {
            let specs = random_specs(&mut rng, rotation);
            let data = scene_fixture(&specs);
            assert_eq!(
                production_map(&data),
                legacy_float_map(&data),
                "rotation {rotation:#010b}, specs {specs:?}"
            );
        }
    }
}

#[test]
#[ignore = "asset: cargo test --release church_matches_legacy_float_path -- --ignored --nocapture"]
fn church_matches_legacy_float_path() {
    let data = dot_vox::load("assets/church.vox").unwrap();
    assert_eq!(production_map(&data), legacy_float_map(&data));
}

#[test]
#[ignore = "asset: cargo test --release bistro_matches_legacy_float_path -- --ignored --nocapture"]
fn bistro_matches_legacy_float_path() {
    let data = dot_vox::load("assets/bistro.vox").unwrap();
    assert_eq!(production_map(&data), legacy_float_map(&data));
}

#[test]
fn placement_known_example_from_legacy_pipeline() {
    let specs = [ModelSpec {
        size: (1, 1, 1),
        voxels: vec![Voxel {
            x: 0,
            y: 0,
            z: 0,
            i: 7,
        }],
        rotation: 0b0001,
        translation: [5, 7, 9],
    }];
    let world = World::new(&scene_fixture(&specs));

    assert_eq!(world.voxel_count(), 1);
    assert_eq!(
        world.get_voxel(&IVec3::new(5, 8, 6)),
        Some(7),
        "the legacy pipeline evaluates this origin voxel to m = (5, 8, -6), so the world position after the final z negation is (5, 8, 6)"
    );
}

fn serial_map(data: &DotVoxData) -> HashMap<IVec3, u8> {
    let mut map = HashMap::new();

    for (translation, rotation, size, voxels) in collected_models(data) {
        let placement = VoxelPlacement::new(translation, rotation, size);

        for voxel in voxels {
            let position = placement.place(*voxel);

            if grid::in_lattice(position) {
                map.insert(position, voxel.i);
            }
        }
    }

    map
}

fn serial_bounds(map: &HashMap<IVec3, u8>) -> Option<(IVec3, IVec3)> {
    map.keys().copied().fold(None, |bounds, position| {
        Some(match bounds {
            Some((min, max)) => (min.min(position), max.max(position)),
            None => (position, position),
        })
    })
}

fn assert_matches_serial(data: &DotVoxData, case: &str) {
    let world = World::new(data);
    let serial = serial_map(data);

    assert_eq!(world.voxel_count(), serial.len(), "voxel count, {case}");
    assert_eq!(
        world.voxel_bounds(),
        serial_bounds(&serial),
        "bounds, {case}"
    );
    assert_eq!(
        world.iter_voxels().collect::<HashMap<IVec3, u8>>(),
        serial,
        "content, {case}"
    );
}

#[test]
fn a_placement_off_the_lattice_is_clipped() {
    let specs = [ModelSpec {
        size: (2, 2, 2),
        voxels: vec![Voxel {
            x: 0,
            y: 0,
            z: 0,
            i: 7,
        }],
        rotation: 0b0001,
        translation: [100_000, 0, 0],
    }];
    let data = scene_fixture(&specs);
    let world = World::new(&data);

    assert_eq!(
        world.voxel_count(),
        0,
        "a placement entirely off the lattice lands nowhere"
    );
}

fn serial_clipped(data: &DotVoxData) -> usize {
    collected_models(data)
        .into_iter()
        .map(|(translation, rotation, size, voxels)| {
            let placement = VoxelPlacement::new(translation, rotation, size);

            voxels
                .iter()
                .filter(|voxel| !grid::in_lattice(placement.place(**voxel)))
                .count()
        })
        .fold(0usize, usize::saturating_add)
}

#[test]
fn randomized_scenes_clip_what_the_serial_oracle_drops() {
    let mut rng = Rng::new(0x0C11_9ED0);
    let valid_rotations = rotation_bytes();
    let mut total = 0usize;

    for rotation in &valid_rotations {
        for _ in 0..8 {
            let specs = random_specs(&mut rng, *rotation);
            let data = scene_fixture(&specs);
            let clipped = load_unbudgeted(&data).1;

            assert_eq!(
                clipped,
                serial_clipped(&data),
                "clipped count, rotation {rotation:#010b}, specs {specs:?}"
            );

            total = total.saturating_add(clipped);
        }
    }

    assert!(
        total > 0,
        "the randomised translations reach the lattice edges and beyond, so the builds must clip"
    );
}

fn content_hash(map: &HashMap<IVec3, u8>) -> u64 {
    let mut hash = 0u64;

    for (position, voxel) in map {
        let mut hasher = FxHasher::default();
        position.hash(&mut hasher);
        hash ^= hasher.finish().wrapping_add(u64::from(*voxel));
    }

    hash
}

fn load_asset(path: &str) -> DotVoxData {
    match dot_vox::load(path) {
        Ok(data) => data,
        Err(error) => panic!("failed to load {path}: {error}"),
    }
}

#[test]
fn parallel_load_matches_serial_oracle_on_randomized_scenes() {
    let mut rng = Rng::new(0x0501_10AD);
    let valid_rotations = rotation_bytes();

    for rotation in &valid_rotations {
        for _ in 0..4 {
            let specs = random_specs(&mut rng, *rotation);
            let data = scene_fixture(&specs);
            assert_matches_serial(
                &data,
                &format!("rotation {rotation:#010b}, specs {specs:?}"),
            );
        }
    }

    let mut rotations = valid_rotations.iter().copied().cycle();

    for _ in 0..64 {
        let specs: Vec<ModelSpec> = (0..(1 + rng.below(4)))
            .map(|_| {
                let size = random_size(&mut rng);
                ModelSpec {
                    size,
                    voxels: random_voxels(&mut rng, size),
                    rotation: rotations.next().unwrap_or(0b0001),
                    translation: random_translation(&mut rng),
                }
            })
            .collect();
        let data = scene_fixture(&specs);
        assert_matches_serial(&data, &format!("specs {specs:?}"));
    }
}

#[test]
fn overlapping_models_keep_the_last_serial_write() {
    let specs = [
        ModelSpec {
            size: (2, 2, 2),
            voxels: vec![Voxel {
                x: 1,
                y: 1,
                z: 1,
                i: 3,
            }],
            rotation: 0b0001,
            translation: [0, 0, 0],
        },
        ModelSpec {
            size: (2, 2, 2),
            voxels: vec![Voxel {
                x: 1,
                y: 1,
                z: 1,
                i: 9,
            }],
            rotation: 0b0001,
            translation: [0, 0, 0],
        },
    ];
    let data = scene_fixture(&specs);
    let map = production_map(&data);

    assert_eq!(map, serial_map(&data));
    assert_eq!(
        map.values().collect::<Vec<_>>(),
        vec![&9],
        "the second model's material wins the shared position"
    );
}

#[test]
#[ignore = "asset: cargo test --release church_matches_parallel_load -- --ignored --nocapture"]
fn church_matches_parallel_load() {
    asset_differential("assets/church.vox");
}

#[test]
#[ignore = "asset: cargo test --release bistro_matches_parallel_load -- --ignored --nocapture"]
fn bistro_matches_parallel_load() {
    asset_differential("assets/bistro.vox");
}

fn asset_differential(path: &str) {
    let data = load_asset(path);
    let parallel_map = production_map(&data);
    let serial = serial_map(&data);

    assert_eq!(
        parallel_map.len(),
        serial.len(),
        "voxel count diverged from the serial oracle for {path}"
    );
    assert_eq!(
        parallel_map, serial,
        "content diverged from the serial oracle for {path}"
    );

    let parallel_hash = content_hash(&parallel_map);
    assert_eq!(
        parallel_hash,
        content_hash(&serial),
        "content hash diverged from the serial oracle for {path}"
    );
    info!(
        "{path}: {} voxels, content hash {parallel_hash:016x}",
        parallel_map.len()
    );
}
