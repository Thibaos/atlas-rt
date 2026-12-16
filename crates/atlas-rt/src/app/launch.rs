use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    str::FromStr,
};

use glam::{IVec3, Vec3};

use atlas_rt::{
    render::pipeline::task::{DEFAULT_AO_SAMPLES, RenderMode},
    world::generation::GenerationParams,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorldRequest {
    Load(String),
    Generate(GenerationParams),
    SandBall,
    Raining,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorldType {
    Terrain,
    SandBall,
    Raining,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub request: WorldRequest,
    pub ao_samples: u32,
    pub render_mode: RenderMode,
    pub free_camera: bool,
    pub no_sim: bool,
    pub capture: Option<CaptureRequest>,
    pub benchmark: Option<BenchmarkRequest>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaptureRequest {
    pub path: String,
    pub extent: [u32; 2],
    pub ticks: u64,
    pub camera: Option<[Vec3; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BenchmarkRequest {
    pub frames: u32,
    pub extent: [u32; 2],
    pub ticks: u64,
    pub camera: Option<[Vec3; 2]>,
}

pub const DEFAULT_CAPTURE_EXTENT: [u32; 2] = [1280, 720];

pub enum Command {
    Launch(Launch),
    Help,
}

pub const HELP: &str = "\
Usage: atlas-rt [OPTIONS]

World:
  --world <path>            Load a .vox file under crates/atlas-rt/assets/
  --world-type <type>       terrain (default), sand-ball, or raining
  --seed <integer>          Generate a world from this signed or unsigned seed
  --extent <integer>        Bound generated terrain to a square of this many cells

Render:
  --mode <mode>             Render mode: voxel (default), plain, hull or normal
  --ao <integer>            Ambient occlusion samples, 0 to 16 (default 4)

Simulation and camera:
  --fly                     Free the camera and keep the simulation running
  --no-sim                  Run no simulation thread

Offscreen:
  --capture <path>          Render one frame to a PNG and exit
  --benchmark <frames>      Time this many frames headlessly and exit
  --size <width>x<height>   Offscreen extent (default 1280x720)
  --ticks <n>               Simulation ticks before the offscreen frames (default 0)
  --position <x,y,z>        Offscreen camera position, looking down -Z unless --target
  --eye <x,y,z>             Offscreen camera position (needs --target)
  --target <x,y,z>          Offscreen camera target (needs --eye or --position)

Other:
  --help                    Show this help and exit
";

pub fn parse(args: &[String]) -> Result<Command, String> {
    if args.iter().any(|arg| arg == "--help") {
        return Ok(Command::Help);
    }

    let mut world = None;
    let mut world_type = None;
    let mut seed = None;
    let mut extent = None;
    let mut ao_samples = DEFAULT_AO_SAMPLES;
    let mut render_mode = None;
    let mut capture = None;
    let mut benchmark = None;
    let mut size = None;
    let mut ticks = None;
    let mut eye = None;
    let mut position = None;
    let mut target = None;
    let free_camera = args.iter().any(|arg| arg == "--fly");
    let no_sim = args.iter().any(|arg| arg == "--no-sim");

    let mut index = 0;

    while let Some(flag) = args.get(index) {
        let value = value_after(args, index);

        match flag.as_str() {
            "--world" => world = Some(value?.to_owned()),
            "--world-type" => world_type = Some(parse_world_type(value?)?),
            "--seed" => seed = Some(parse_seed(value?)?),
            "--extent" => extent = Some(parse_int(value?, "extent")?),
            "--mode" => render_mode = Some(parse_render_mode(value?)?),
            "--ao" => ao_samples = parse_ao(value?)?,
            "--capture" => capture = Some(value?.to_owned()),
            "--benchmark" => benchmark = Some(parse_frames(value?)?),
            "--size" => size = Some(parse_size(value?)?),
            "--ticks" => ticks = Some(parse_int(value?, "tick count")?),
            "--position" => position = Some(parse_point(value?, "--position")?),
            "--eye" => eye = Some(parse_point(value?, "--eye")?),
            "--target" => target = Some(parse_point(value?, "--target")?),
            _ => {
                index += 1;
                continue;
            }
        }

        index += 2;
    }

    let request = match (world, world_type, seed) {
        (Some(_), Some(_), _) => return Err("a world file and a world type conflict".into()),
        (_, Some(WorldType::SandBall), _) => WorldRequest::SandBall,
        (_, Some(WorldType::Raining), _) => WorldRequest::Raining,
        (_, _, Some(seed)) => WorldRequest::Generate(generation_params(seed, extent)),
        (Some(_), _, None) if extent.is_some() => {
            return Err("a world file and an extent conflict".into());
        }
        (Some(world), _, None) => WorldRequest::Load(world),
        (None, _, None) => WorldRequest::Generate(generation_params(random_seed(), extent)),
    };

    let (capture, benchmark) = offscreen_requests(
        capture, benchmark, size, ticks, position, eye, target, no_sim,
    )?;

    Ok(Command::Launch(Launch {
        request,
        ao_samples,
        render_mode: render_mode.unwrap_or_default(),
        free_camera,
        no_sim,
        capture,
        benchmark,
    }))
}

fn offscreen_requests(
    capture_path: Option<String>,
    benchmark_frames: Option<u32>,
    size: Option<[u32; 2]>,
    ticks: Option<u64>,
    position: Option<Vec3>,
    eye: Option<Vec3>,
    target: Option<Vec3>,
    no_sim: bool,
) -> Result<(Option<CaptureRequest>, Option<BenchmarkRequest>), String> {
    if capture_path.is_some() && benchmark_frames.is_some() {
        return Err("--capture and --benchmark conflict".into());
    }

    let offscreen = capture_path.is_some() || benchmark_frames.is_some();

    if position.is_some() && eye.is_some() {
        return Err("--position and --eye conflict".into());
    }

    if !offscreen
        && (size.is_some()
            || ticks.is_some()
            || position.is_some()
            || eye.is_some()
            || target.is_some())
    {
        return Err(
            "--size, --ticks, --position, --eye and --target need --capture or --benchmark".into(),
        );
    }

    if no_sim && ticks.is_some_and(|ticks| ticks > 0) {
        return Err("--ticks needs the simulation, which --no-sim disables".into());
    }

    let camera = if let Some(position) = position {
        let target = target.unwrap_or(position + Vec3::NEG_Z);
        if position == target {
            return Err("--position and --target must differ".into());
        }
        Some([position, target])
    } else {
        match (eye, target) {
            (Some(eye), Some(target)) if eye != target => Some([eye, target]),
            (Some(_), Some(_)) => return Err("--eye and --target must differ".into()),
            (None, None) => None,
            _ => return Err("--eye and --target must be given together".into()),
        }
    };
    let extent = size.unwrap_or(DEFAULT_CAPTURE_EXTENT);
    let ticks = ticks.unwrap_or(0);
    let capture = capture_path.map(|path| CaptureRequest {
        path,
        extent,
        ticks,
        camera,
    });
    let benchmark = benchmark_frames.map(|frames| BenchmarkRequest {
        frames,
        extent,
        ticks,
        camera,
    });

    Ok((capture, benchmark))
}

fn random_seed() -> u64 {
    RandomState::new().build_hasher().finish()
}

fn value_after(args: &[String], index: usize) -> Result<&str, String> {
    args.get(index + 1)
        .map(String::as_str)
        .ok_or_else(|| format!("{} needs a value", args[index]))
}

fn parse_seed(value: &str) -> Result<u64, String> {
    parse_int::<u64>(value, "seed")
        .or_else(|_| parse_int::<i64>(value, "seed").map(i64::cast_unsigned))
}

fn parse_int<T: FromStr>(value: &str, what: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("the {what} {value} is not an integer"))
}

fn parse_world_type(value: &str) -> Result<WorldType, String> {
    match value {
        "terrain" => Ok(WorldType::Terrain),
        "sand-ball" => Ok(WorldType::SandBall),
        "raining" => Ok(WorldType::Raining),
        _ => Err(format!(
            "the world type {value} is not terrain, sand-ball or raining"
        )),
    }
}

const MAX_AO_SAMPLES: u32 = 16;

fn parse_ao(value: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .ok()
        .filter(|samples| *samples <= MAX_AO_SAMPLES)
        .ok_or_else(|| format!("--ao takes 0 to {MAX_AO_SAMPLES}, not {value}"))
}

fn parse_render_mode(value: &str) -> Result<RenderMode, String> {
    match value {
        "voxel" => Ok(RenderMode::Voxel),
        "plain" => Ok(RenderMode::Plain),
        "hull" => Ok(RenderMode::Hull),
        "normal" => Ok(RenderMode::Normal),
        _ => Err(format!(
            "the render mode {value} is not voxel, plain, hull or normal"
        )),
    }
}

fn parse_frames(value: &str) -> Result<u32, String> {
    let frames = value
        .parse::<u32>()
        .map_err(|_| format!("the frame count {value} is not an integer"))?;

    (frames > 0)
        .then_some(frames)
        .ok_or_else(|| String::from("--benchmark needs at least one frame"))
}

fn parse_size(value: &str) -> Result<[u32; 2], String> {
    let refused = || format!("the size {value} is not WIDTHxHEIGHT");

    let (width, height) = value.split_once('x').ok_or_else(refused)?;
    let width = width.parse::<u32>().map_err(|_| refused())?;
    let height = height.parse::<u32>().map_err(|_| refused())?;

    (width > 0 && height > 0)
        .then_some([width, height])
        .ok_or_else(|| format!("the size {value} has no pixels"))
}

fn parse_point(value: &str, flag: &str) -> Result<Vec3, String> {
    let refused = || format!("{flag} {value} is not X,Y,Z");

    let mut parts = value.split(',');
    let mut number = || parts.next()?.trim().parse::<f32>().ok();

    let (Some(x), Some(y), Some(z)) = (number(), number(), number()) else {
        return Err(refused());
    };

    let point = Vec3::new(x, y, z);

    (parts.next().is_none() && point.is_finite())
        .then_some(point)
        .ok_or_else(refused)
}

const fn generation_params(seed: u64, extent: Option<i32>) -> GenerationParams {
    match extent {
        Some(edge) => GenerationParams::new(seed, IVec3::splat(edge)),
        None => GenerationParams::full_lattice(seed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn launch(values: &[&str]) -> Launch {
        match parse(&args(values)) {
            Ok(Command::Launch(launch)) => launch,
            Ok(Command::Help) => panic!("--help must not launch"),
            Err(error) => panic!("{error}"),
        }
    }

    #[test]
    fn help_flag_returns_help() {
        assert!(matches!(parse(&args(&["--help"])), Ok(Command::Help)));
        assert!(matches!(
            parse(&args(&["--help", "--seed", "7"])),
            Ok(Command::Help)
        ));
    }

    #[test]
    fn no_flags_generate_a_world_from_a_random_seed() {
        let launch = launch(&[]);
        let WorldRequest::Generate(params) = launch.request else {
            panic!("a run with no flags generates");
        };

        assert_eq!(params.extent, GenerationParams::full_lattice(0).extent);
        assert!(!launch.free_camera);
        assert!(!launch.no_sim);
        assert_eq!(launch.render_mode, RenderMode::Voxel);
        assert!(launch.benchmark.is_none());
    }

    #[test]
    fn the_random_seed_changes_between_runs() {
        let WorldRequest::Generate(first) = launch(&[]).request else {
            panic!("a run with no flags generates");
        };
        let WorldRequest::Generate(second) = launch(&[]).request else {
            panic!("a run with no flags generates");
        };

        assert_ne!(first.seed, second.seed);
    }

    #[test]
    fn a_world_flag_loads_that_file() {
        assert_eq!(
            launch(&["--world", "sponza.vox"]).request,
            WorldRequest::Load(String::from("sponza.vox"))
        );
    }

    #[test]
    fn fly_frees_the_camera_and_leaves_the_simulation_running() {
        let launch = launch(&["--fly"]);

        assert!(launch.free_camera);
        assert!(
            !launch.no_sim,
            "--fly is about the camera, not the simulation"
        );
    }

    #[test]
    fn no_sim_spawns_no_simulation_without_freeing_the_camera() {
        let launch = launch(&["--no-sim"]);

        assert!(launch.no_sim);
        assert!(!launch.free_camera);
    }

    #[test]
    fn a_seed_flag_generates_with_that_seed() {
        assert_eq!(
            launch(&["--seed", "42"]).request,
            WorldRequest::Generate(GenerationParams::full_lattice(42))
        );
    }

    #[test]
    fn a_mode_flag_selects_the_render_mode() {
        assert_eq!(launch(&["--mode", "voxel"]).render_mode, RenderMode::Voxel);
        assert_eq!(launch(&["--mode", "plain"]).render_mode, RenderMode::Plain);
        assert_eq!(launch(&["--mode", "hull"]).render_mode, RenderMode::Hull);
        assert_eq!(
            launch(&["--mode", "normal"]).render_mode,
            RenderMode::Normal
        );
    }

    #[test]
    fn an_unrecognized_mode_names_the_accepted_values() {
        let refused = parse(&args(&["--mode", "bright"]))
            .err()
            .unwrap_or_else(|| panic!("an unrecognized mode must be refused"));

        assert_eq!(
            refused,
            "the render mode bright is not voxel, plain, hull or normal"
        );
    }

    #[test]
    fn a_raining_world_type_builds_the_rain() {
        assert_eq!(
            launch(&["--world-type", "raining"]).request,
            WorldRequest::Raining
        );
    }

    #[test]
    fn the_rain_ignores_a_seed_and_an_extent() {
        assert_eq!(
            launch(&["--world-type", "raining", "--seed", "7", "--extent", "128"]).request,
            WorldRequest::Raining
        );
    }

    #[test]
    fn a_world_type_beside_a_world_is_refused() {
        assert!(parse(&args(&["--world", "sponza.vox", "--world-type", "raining"])).is_err());
    }

    #[test]
    fn an_unrecognized_world_type_names_the_accepted_values() {
        let refused = parse(&args(&["--world-type", "bogus"]))
            .err()
            .unwrap_or_else(|| panic!("an unrecognized world type must be refused"));

        assert_eq!(
            refused, "the world type bogus is not terrain, sand-ball or raining",
            "the reason lists every accepted value"
        );
    }

    #[test]
    fn a_seed_outranks_a_world() {
        assert_eq!(
            launch(&["--world", "sponza.vox", "--seed", "7"]).request,
            WorldRequest::Generate(GenerationParams::full_lattice(7))
        );
    }

    #[test]
    fn a_negative_seed_names_the_same_bits() {
        assert_eq!(
            launch(&["--seed", "-1"]).request,
            WorldRequest::Generate(GenerationParams::full_lattice(u64::MAX))
        );
    }

    #[test]
    fn an_unsigned_seed_keeps_its_full_range() {
        assert_eq!(
            launch(&["--seed", "18446744073709551615"]).request,
            WorldRequest::Generate(GenerationParams::full_lattice(u64::MAX))
        );
    }

    #[test]
    fn an_extent_flag_builds_a_square_extent() {
        assert_eq!(
            launch(&["--seed", "7", "--extent", "128"]).request,
            WorldRequest::Generate(GenerationParams::new(7, IVec3::splat(128)))
        );
    }

    #[test]
    fn an_extent_alone_bounds_a_generated_world() {
        let WorldRequest::Generate(params) = launch(&["--extent", "128"]).request else {
            panic!("an extent alone generates");
        };

        assert_eq!(params.extent, IVec3::splat(128));
    }

    #[test]
    fn an_extent_beside_a_world_is_refused() {
        let refused = parse(&args(&["--world", "sponza.vox", "--extent", "128"]));

        assert!(refused.is_err());
    }

    #[test]
    fn a_flag_without_a_value_is_refused() {
        assert!(parse(&args(&["--seed"])).is_err());
        assert!(parse(&args(&["--extent"])).is_err());
        assert!(parse(&args(&["--mode"])).is_err());
        assert!(parse(&args(&["--ao"])).is_err());
        assert!(parse(&args(&["--world"])).is_err());
        assert!(parse(&args(&["--benchmark"])).is_err());
        assert!(parse(&args(&["--position"])).is_err());
    }

    #[test]
    fn an_ao_flag_sets_the_sample_count() {
        assert_eq!(launch(&["--ao", "0"]).ao_samples, 0);
        assert_eq!(launch(&["--ao", "16"]).ao_samples, 16);
    }

    #[test]
    fn an_ao_above_sixteen_names_the_flag_and_the_range() {
        let refused = parse(&args(&["--ao", "17"]))
            .err()
            .unwrap_or_else(|| panic!("--ao 17 must be refused"));

        assert_eq!(refused, "--ao takes 0 to 16, not 17");
    }

    #[test]
    fn a_non_integer_seed_or_extent_is_refused() {
        assert!(parse(&args(&["--seed", "soon"])).is_err());
        assert!(parse(&args(&["--seed", "1", "--extent", "wide"])).is_err());
    }

    #[test]
    fn a_capture_flag_saves_to_that_path_with_the_defaults() {
        let capture = launch(&["--capture", "shot.png"]).capture;
        let Some(capture) = capture else {
            panic!("--capture saves a capture");
        };

        assert_eq!(capture.path, "shot.png");
        assert_eq!(capture.extent, DEFAULT_CAPTURE_EXTENT);
        assert_eq!(capture.ticks, 0);
        assert!(capture.camera.is_none());
    }

    #[test]
    fn a_benchmark_flag_takes_the_frame_count_with_the_defaults() {
        let benchmark = launch(&["--benchmark", "120"]).benchmark;
        let Some(benchmark) = benchmark else {
            panic!("--benchmark times frames");
        };

        assert_eq!(benchmark.frames, 120);
        assert_eq!(benchmark.extent, DEFAULT_CAPTURE_EXTENT);
        assert_eq!(benchmark.ticks, 0);
        assert!(benchmark.camera.is_none());
    }

    #[test]
    fn the_benchmark_takes_the_same_offscreen_flags_as_a_capture() {
        let benchmark = launch(&[
            "--benchmark",
            "60",
            "--mode",
            "plain",
            "--size",
            "640x360",
            "--ticks",
            "2",
            "--eye",
            "1,2,3",
            "--target",
            "4,5,6",
        ])
        .benchmark;
        let Some(benchmark) = benchmark else {
            panic!("--benchmark times frames");
        };

        assert_eq!(benchmark.frames, 60);
        assert_eq!(benchmark.extent, [640, 360]);
        assert_eq!(benchmark.ticks, 2);
        assert_eq!(
            benchmark.camera,
            Some([Vec3::new(1.0, 2.0, 3.0), Vec3::new(4.0, 5.0, 6.0)])
        );
    }

    #[test]
    fn a_position_places_the_offscreen_camera() {
        let benchmark = launch(&["--benchmark", "1", "--position", "1,2,3"]).benchmark;
        let Some(benchmark) = benchmark else {
            panic!("--benchmark times frames");
        };

        assert_eq!(
            benchmark.camera,
            Some([Vec3::new(1.0, 2.0, 3.0), Vec3::new(1.0, 2.0, 2.0)]),
            "a position with no target looks down negative Z"
        );

        let aimed = launch(&[
            "--benchmark",
            "1",
            "--position",
            "1,2,3",
            "--target",
            "4,5,6",
        ])
        .benchmark;
        let Some(aimed) = aimed else {
            panic!("--benchmark times frames");
        };

        assert_eq!(
            aimed.camera,
            Some([Vec3::new(1.0, 2.0, 3.0), Vec3::new(4.0, 5.0, 6.0)])
        );
    }

    #[test]
    fn a_position_and_an_eye_conflict() {
        assert!(
            parse(&args(&[
                "--benchmark",
                "1",
                "--position",
                "1,2,3",
                "--eye",
                "4,5,6",
                "--target",
                "7,8,9"
            ]))
            .is_err()
        );
    }

    #[test]
    fn a_position_looking_at_itself_is_refused() {
        assert!(
            parse(&args(&[
                "--benchmark",
                "1",
                "--position",
                "1,2,3",
                "--target",
                "1,2,3"
            ]))
            .is_err()
        );
    }

    #[test]
    fn a_benchmark_needs_at_least_one_frame() {
        assert!(parse(&args(&["--benchmark", "0"])).is_err());
        assert!(parse(&args(&["--benchmark", "soon"])).is_err());
    }

    #[test]
    fn a_capture_and_a_benchmark_conflict() {
        assert!(parse(&args(&["--capture", "shot.png", "--benchmark", "1"])).is_err());
    }

    #[test]
    fn the_capture_flags_reach_the_request() {
        let capture = launch(&[
            "--capture",
            "shot.png",
            "--size",
            "640x360",
            "--ticks",
            "130",
            "--eye",
            "1,2,3",
            "--target",
            "-4,5,6",
        ])
        .capture;
        let Some(capture) = capture else {
            panic!("--capture saves a capture");
        };

        assert_eq!(capture.extent, [640, 360]);
        assert_eq!(capture.ticks, 130);
        assert_eq!(
            capture.camera,
            Some([Vec3::new(1.0, 2.0, 3.0), Vec3::new(-4.0, 5.0, 6.0)])
        );
    }

    #[test]
    fn a_capture_takes_the_same_world_flags_as_a_windowed_run() {
        let launch = launch(&[
            "--capture",
            "shot.png",
            "--world-type",
            "sand-ball",
            "--fly",
        ]);

        assert_eq!(launch.request, WorldRequest::SandBall);
        assert!(launch.free_camera);
    }

    #[test]
    fn an_offscreen_flag_without_an_offscreen_run_is_refused() {
        for flag in ["--size", "--ticks", "--eye", "--target"] {
            assert!(
                parse(&args(&[flag, "1"])).is_err(),
                "{flag} names nothing on a run that opens a window"
            );
        }

        assert!(parse(&args(&["--position", "1,2,3"])).is_err());
    }

    #[test]
    fn an_eye_without_a_target_is_refused() {
        assert!(parse(&args(&["--capture", "shot.png", "--eye", "1,2,3"])).is_err());
        assert!(parse(&args(&["--capture", "shot.png", "--target", "1,2,3"])).is_err());
    }

    #[test]
    fn a_camera_looking_at_its_own_eye_is_refused() {
        assert!(
            parse(&args(&[
                "--capture",
                "shot.png",
                "--eye",
                "1,2,3",
                "--target",
                "1,2,3",
            ]))
            .is_err()
        );
    }

    #[test]
    fn ticks_beside_no_sim_are_refused() {
        assert!(
            parse(&args(&[
                "--capture",
                "shot.png",
                "--no-sim",
                "--ticks",
                "5"
            ]))
            .is_err()
        );
        assert!(
            parse(&args(&[
                "--capture",
                "shot.png",
                "--no-sim",
                "--ticks",
                "0"
            ]))
            .is_ok(),
            "a tick count of zero asks for nothing to advance"
        );
        assert!(parse(&args(&["--benchmark", "1", "--no-sim", "--ticks", "5"])).is_err());
    }

    #[test]
    fn a_point_that_is_not_three_numbers_is_refused() {
        for point in ["1,2", "1,2,3,4", "1,2,wide", "1;2;3", ""] {
            assert!(
                parse(&args(&[
                    "--capture",
                    "shot.png",
                    "--eye",
                    point,
                    "--target",
                    "0,0,0"
                ]))
                .is_err(),
                "the point {point} is not X,Y,Z"
            );
        }
    }

    #[test]
    fn a_size_that_is_not_width_by_height_is_refused() {
        for size in ["640", "640x", "x360", "widex360", "0x360", "640x0"] {
            assert!(
                parse(&args(&["--capture", "shot.png", "--size", size])).is_err(),
                "the size {size} names no extent"
            );
        }
    }
}
