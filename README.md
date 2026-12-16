# atlas-rt

A real-time voxel renderer using hardware ray tracing (Vulkan RT pipelines,
vulkano). Renders sparse voxel worlds loaded from `.vox` files or generated
from a Seed.

See [GLOSSARY.md](GLOSSARY.md) for the domain vocabulary and
[docs/adr/](docs/adr/) for the decisions.

## Build and run

`cargo build --workspace` builds both crates. `cargo build -p atlas-rt` skips
the GDExtension and its Godot dependency.

`cargo run -p atlas-rt -- --help` lists every standalone flag. A run with no
world flags generates terrain from a random Seed and logs that Seed, so a
logged Seed repeats a World.

The standalone window draws the current frame rate as `<n> fps` in the
top-left corner, updated every 500 ms. Below it it draws the camera position
as `POS <x> <y> <z>` and the forward direction as `DIR <x> <y> <z>`, each
coordinate to two decimals and updated every frame.

## Render modes

`--mode` picks what the ray pass paints. `voxel` is the default and carries
every renderer feature, currently the Sun trace, Sky ambient and single-layer
transparency. `plain` renders primary visibility only: one primary trace, the
first hit's Palette entry, or the Background on a miss, with no secondary
trace. `hull` and `normal` are debug-build diagnostics. The Godot view takes
the same modes as codes 0 to 3 through `set_render_mode`, and both capture
scripts take the mode by name with `-Mode`.

`--benchmark <frames>` renders that many frames on the headless embedded path,
after a warmup, then prints mean frame time, frames per second and p95 frame
time. The mode, AO sample count, extent and camera are printed with the result.
`--position x,y,z` places the offscreen camera at a point in the map for
either `--capture` or `--benchmark`; it looks down negative Z unless
`--target x,y,z` aims it, while `--eye x,y,z` still requires `--target`.

    cargo run --release -p atlas-rt -- --mode plain --benchmark 120 --size 1920x1080 --seed 42 --extent 512 --no-sim

Only the fixtures under `crates/atlas-rt/assets/test/` are tracked. The large
worlds, such as `castle.vox` and `sponza.vox`, are per-checkout and absent
from a fresh clone.

## Captures

`--capture <path>` saves one frame instead of opening a window. The image is
the same World, simulation and pipeline the example renders, with the ACES fit
and gamma 2.2 applied. Two captures with the same flags write the same bytes,
so a change shows up as a pixel diff.

`scripts/capture-standalone.ps1` builds first, wraps the flags and prints the
image path. `scripts/capture-godot.ps1` does the same for the Godot example.
Both expose headless rendering without a window.

## Layout

- `crates/atlas-rt`: the renderer library and the standalone binary, with
  `shaders/` and `assets/` beside it.
- `crates/atlas-rt-godot`: the GDExtension, with the Godot example project
  under `examples/project`.
