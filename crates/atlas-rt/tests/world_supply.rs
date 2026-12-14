//! A World supply, driven through its public interface from outside the crate.
//!
//! A supply is synchronous and returns plain data, so a test reaches it with no
//! window, no GPU and no thread of its own. Both entry points are covered here:
//! a `.vox` load and a Generation.

use atlas_rt::world::{
    generation::GenerationParams,
    load::{
        progress::Progress,
        supply::{SuppliedWorld, WorldSource, generate, load},
    },
};
use glam::IVec3;

/// A tracked fixture inside the lattice. Its `MATL` chunks put `_alpha` 1.0 on
/// material 2 and 0.5 on materials 3, 4 and 6, so the effective Palette it
/// produces carries content that can be told from the raw one.
const WORLD: &str = "assets/test/matl-alpha.vox";

/// The names the in-memory sources report, so an error can be checked to name
/// the source that produced it.
const MALFORMED: &str = "in-memory malformed world";

/// The tracked fixture as the shared file source, read with its sibling
/// override path.
fn fixture() -> WorldSource {
    WorldSource::file(WORLD, WORLD)
}

#[test]
fn a_file_source_that_cannot_read_fails_with_an_error_that_names_the_source() {
    let source = WorldSource::file("assets/test/no-such-fixture.vox", "a missing world");

    let reason = std::fs::read("assets/test/no-such-fixture.vox")
        .err()
        .unwrap_or_else(|| panic!("the fixture must not exist"))
        .to_string();

    assert_eq!(
        source
            .read()
            .err()
            .unwrap_or_else(|| panic!("a missing file must fail")),
        reason,
        "the read reason is the filesystem's own text"
    );

    let text = format!(
        "{:#}",
        load(&source, usize::MAX, &Progress::load_path())
            .err()
            .unwrap_or_else(|| panic!("a missing file must fail"))
    );

    assert!(text.contains("could not open a missing world"), "{text}");
    assert!(text.contains(&reason), "the reason survives: {text}");
}

fn supplied(source: &WorldSource) -> SuppliedWorld {
    load(source, usize::MAX, &Progress::load_path())
        .unwrap_or_else(|error| panic!("{} must load: {error:#}", source.name()))
}

fn refused(source: &WorldSource) -> String {
    let error = load(source, usize::MAX, &Progress::load_path())
        .err()
        .unwrap_or_else(|| panic!("{} must fail", source.name()));

    format!("{error:#}")
}

#[test]
fn a_malformed_world_fails_with_an_error_that_names_the_source() {
    let source = WorldSource::bytes(MALFORMED, vec![0xde, 0xad, 0xbe, 0xef]);
    let text = refused(&source);

    assert!(
        text.contains(MALFORMED),
        "the error names the source: {text}"
    );
    assert!(text.contains("could not parse"), "{text}");
}

/// The Seed and extent the Generation tests run at: small enough to finish
/// quickly, wide enough to fill more than one Micro-chunk.
const SEED: u64 = 0x5EED;
const EXTENT: IVec3 = IVec3::splat(64);

const fn small() -> GenerationParams {
    GenerationParams::new(SEED, EXTENT)
}

fn generated(params: GenerationParams) -> SuppliedWorld {
    generate(params, &Progress::generate_path())
        .unwrap_or_else(|error| panic!("the generation must supply: {error:#}"))
}

#[test]
fn a_generation_carries_granular_cells_where_a_vox_load_carries_none() {
    assert!(
        generated(small()).granular_cells.is_some(),
        "a Generation hands its precomputed Falling granular cells on, so activation does not scan"
    );
    assert!(
        supplied(&fixture()).granular_cells.is_none(),
        "a .vox load seeds the queue by scanning, not from a list"
    );
}

#[test]
fn a_generation_with_a_negative_extent_fails_with_an_error_that_names_the_reason() {
    let error = generate(
        GenerationParams::new(SEED, IVec3::new(0, -1, 0)),
        &Progress::generate_path(),
    )
    .err()
    .unwrap_or_else(|| panic!("a negative extent must fail"));

    assert_eq!(
        format!("{error:#}"),
        "the extent [0, -1, 0] has a negative component",
        "the generator's reason reaches the caller intact"
    );
}
