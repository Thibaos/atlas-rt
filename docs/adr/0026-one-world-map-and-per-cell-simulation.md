# One World map and per-cell simulation

The simplification pass cut production source from 14,712 to 7,340 physical
lines and `if`/`match`/`else` keywords from 747 to 364 while keeping the
acceptance suite and a headless capture green. It removed structures that no
longer justified their code.

`World` is one `BTreeMap<[i32; 3], MicroChunk>` keyed by Micro-chunk origin.
The loader writes directly into it, with no `RegionStore`, packed Region index,
offset table, free list or probe fallback. The renderer still derives Regions
and packs them from Snapshots.

`UpdateQueue` is two ordered sets of cell keys, one ready and one for the next
tick. The simulation has no chunk-mask queue, run translation, post-tick chunk
overlay or whole-chunk rewrite. A tick applies per-cell edits through
`edit_world`.

The renderer keeps one input worker and one build task. The separate
acceleration, allocation, rebuild and residency decision modules are merged
into the region residency module, and pass-through task wrappers are gone.

The Godot view renders on the main thread through `EmbeddedPipeline::run_frame`
and has no worker thread. The standalone debug Tab mode cycle, frame and tick
telemetry and clipping logs are removed. The undocumented `job_status` and
`set_view` Godot exports are removed; the other job and view exports remain.

The blanket `pedantic` and `nursery` lint groups are replaced by a short list in
the workspace lint tables. It keeps the panic and unwrap bans, adds
`excessive_nesting`, `wildcard_enum_match_arm`, `let_underscore_must_use` and
`too_many_lines`, and sets thresholds in `clippy.toml`. The external AI-slop
linters found in `docs/research/ai-linting-rules.md` target other languages or
are syntax-only, so none is added as a dependency.

## Considered Options

- **Keep the Region store and its parallel loader.** Rejected. The partition,
  staging and probe paths cost more code than they saved on the large scenes,
  and one ordered map is simpler to reason about and iterate.
- **Keep the chunk-mask queue, runs and whole-chunk commit.** Rejected. The
  per-cell path is the oracle, and the rewritten fast path spread a second
  representation through the queue, field and commit code.
- **Add a third-party AI-slop linter.** Rejected. The Rust tool reviewed is
  syntax-only and new, the others target other languages, and Clippy already
  covers the panic, nesting and boundary rules worth enforcing.
- **Keep file-per-stage render modules.** Rejected. Several files only
  forwarded constructors or one decision; merging them kept the same types and
  removed indirection.

## Status

accepted (2026-12-14). Supersedes
[0024](0024-chunk-mask-ticks.md) and the World storage claims in
[0004](0004-sharded-world-map.md) and
[0016](0016-world-microchunk-storage-format.md). The per-cell overlay and
commit path in [0020](0020-in-tick-drain.md) are in force again. Removes the
frame log recorded in [0023](0023-a-running-world-can-rain.md).
