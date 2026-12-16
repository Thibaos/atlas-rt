# Plain render mode and the full-feature default

The ray pass gains a production `Plain` Render mode beside the default
`Voxel` mode. `Voxel` is where every renderer feature lands: it already carries
the Sun trace, Sky ambient and single-layer Transparency, and later effects
join it. `Plain` stops after one primary trace: a hit stores its linearized
Palette entry and a miss stores the Background, with no shadow trace, no
Occlusion samples and no Transparency re-trace. It uses the Voxel hit group
and Composite, so a Plain frame differs from the same Voxel frame by the
shading work alone. The mode code is 3, leaving the existing Voxel, Hull and
Normal codes 0, 1 and 2 unchanged.

The mode is selectable on every path that can render: `--mode plain` on the
standalone binary, code 3 on the Godot view, `-Mode plain` on both capture
scripts, and the standalone `--benchmark` flag times frames of the selected
mode headlessly. `--position x,y,z` places the offscreen camera for either
standalone offscreen command, so a benchmark names the map area it measures.

## Considered Options

- **A second ray-tracing pipeline per feature set.** Rejected: a Render mode is
  one push-constant field and one early return in the raygen, so the
  acceleration structures, bindings and frame contract stay shared.
- **Make Plain the default and gate features one by one.** Rejected: Voxel is
  already the default, and every feature must reach it without a per-feature
  switch.
- **Let Plain reuse Hull's opaque hit group.** Rejected: Hull traces the
  trimmed Micro-chunk AABB and hashes coordinates, while Plain must paint the
  same committed voxel and Palette entry as Voxel.

## Consequences

- Plain paints transparent voxels as opaque first hits; it does not resolve
  Transparency with the Voxel re-trace.
- The capture path and the Godot composite shader apply ACES and gamma to
  Voxel and Plain; Hull and Normal still bypass Composite.
- The benchmark reports wall-clock time per frame on the headless embedded
  path for a named mode, extent, AO count and camera. It measures the ray
  pass, not window presentation.
- ADR 0010 and ADR 0025 remain in force for Voxel; their shading features stay
  off in Plain.

## Status

accepted (2026-12-16).
