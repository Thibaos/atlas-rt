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
top-left corner, updated every 500 ms.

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
