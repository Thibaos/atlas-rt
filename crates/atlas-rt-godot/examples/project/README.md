# AtlasRtView example project wiring

1. Build the extension from the workspace root. Build the whole workspace, or
   just this crate with `-p atlas-rt-godot`:

        cargo build --release

   Then copy the library Godot loads (see "Locating the library" below).

2. Open the project with the custom template binary:

        <godot-cloned>\bin\godot.windows.template_release.x86_64.exe --path .

3. The init log line names the backend. When zero-copy misses the probe the
   log records the reason and the view draws no frame. There is no retry in v1.

The engine build. The custom fork used for the runs behind the loading
work is:

    C:\Users\Thiba\Desktop\dev\godot-fork\godot\bin\godot.windows.editor.x86_64.exe

It reports `4.7.2.stable.custom_build` and carries the `VulkanHooksBridge`
module, which is what the zero-copy probe needs. The stock binary at
`C:\Users\Thiba\Desktop\Godot\stable\godot4.exe` does not have that module:
the probe logs `init probe failed: VulkanHooksBridge singleton missing` and
the view draws no frame. A failed probe does not crash the view, since the
probe picks the backend and not whether the view coordinates at all, but a
run on the stock binary is not a run of the delivery path the fork exists for.

Driving the example without a hand on the keyboard. Add a small `Node` to
`main.tscn` and drive it from `_process`: find `atlas`, emit `pressed` on a
button in `UI/HBoxContainer`, and read `atlas.view.job_status_name()`,
`job_progress()`, and `job_error()`. A node in the scene sees the real
startup path, the real init probe, and the real `frame_post_draw`
connection, which a `SceneTree` script run with `--script` does not: it
opens its own tree, so the startup world is the one it loads itself. Emit
`pressed` rather than synthesizing input, and have the node quit the tree
when its sequence is done, since nothing else will end the run.

Locating the library. `atlas_rt.gdextension` names `res://lib/atlas_rt_godot.dll`,
so the build's output has to land in `lib/` before Godot sees it:

        copy target\debug\atlas_rt_godot.dll crates\atlas-rt-godot\examples\project\lib\

Name the profile you actually built, `target\debug` for `cargo build` and
`target\release` for `cargo build --release`. `lib/` is gitignored, so the copy
is per-checkout setup and the project does not carry the binary.

Scene layout. main.tscn hosts a Camera3D; main.gd adds an AtlasRtView
full-rect that reads the camera each tick and loads a .vox world.
fly_camera.gd is the Godot demo camera, kept close to upstream; its doc
block follows upstream's style, not this repo's.

World loading. The view reads a world file on a background thread so the
game keeps drawing while it is read, parsed, built, and queued. That
thread can make no Godot call, so the view resolves the path with
`ProjectSettings.globalize_path` on the main thread and the loader reads
it with `std::fs`. `res://` therefore resolves to a real file, which an
exported project does not have: worlds shipped inside a `.pck` are out of
reach until the load moves to a res:// source that reads on the main
thread.

The material-alpha fixture is `crates/atlas-rt/assets/test/matl-alpha.vox`.
The example project's `worlds/` directory is ignored, so copy that fixture
there for a local Godot visual check.

Loading screen. `scripts/loading_overlay.gd` is a full-rect Control that
reads the view's status, progress, and error string each frame, and
`main.gd` adds one above the pause UI. The world buttons tell it a load is
starting, and the atlas passthroughs call the view and nothing else: the
old wrapper's clear-then-load pair is refused by the view's one-job rule.
A load suppresses the outgoing world at the call, so the overlay covers
the blank viewport until the frame that carries the new world is admitted,
which is also when the status settles to `ready` and the overlay goes
away. A failed load leaves the overlay up with the reason, and the world
that was resident stays gone.

Display path. The extension publishes raw linear radiance and does no
display encoding, so the host owns it: main.gd attaches
`atlas_composite.gdshader` as a ShaderMaterial on the view, which applies
ACES, gamma 2.2, and a dithered 8-bit store. That shader is the reference
host wiring to copy into a game, and the extension drives its `mode`
uniform from the render mode it is rendering, so debug modes stay
ungraded and exact.

One coupling to respect: the shader's `target_linear` uniform must match
the project's 2D color space. Leave it false under the default SDR canvas
(`rendering/viewport/hdr_2d` off); set it true only alongside
`rendering/viewport/hdr_2d = true`. Nothing on the engine side can detect
a mismatch, and getting it wrong double-encodes or skips the sRGB encode.
Enabling that project setting also converts every other 2D draw in the
viewport to linear, so scope it deliberately.

## Headless captures

`scripts/capture-godot.ps1` at the repository root saves one frame of this
project to a PNG and quits, with no window. It builds the extension, copies it
into `lib/`, and runs:

    <godot> --headless --path <project> -- --capture <png> [--world <name>]
        [--mode <mode>] [--frames <n>] [--size <width>x<height>]
        [--eye x,y,z --target x,y,z]

`--world` takes `castle`, `bistro`, `sponza` or `nuke` for the files under
`worlds/`, `sand-ball`, or `generated`; naming none leaves the startup World.
`--mode` takes `voxel`, `plain`, `hull` or `normal`.
`--frames` is how long the settled World is left alone before the image is
taken, `--size` defaults to 1280x720, and `--eye` with `--target` aims the
scene camera, which the fixed World types need.

The driver is `scripts/capture.gd`, a node in `main.tscn` that does nothing
unless `--capture` names a path. It is a node rather than a scene of its own
because the autoload `Main` starts the example either way; this way the capture
waits on the view a run builds instead of standing up a second one.

A headless run draws no frame at all by itself. `DisplayServerHeadless` reports
`can_any_window_draw` as false, so `Main::iteration` skips
`RenderingServer::draw` unless something registers as an additional output. The
driver registers itself with `DisplayServer.register_additional_output`, which
keeps `draw` running, and with it the `frame_post_draw` signal the view renders
on. The viewport is 64 by 64 in headless mode until something sets the root
window size, which the driver does from `--size`.

The init probe still fails, and logs that once: with no engine Vulkan device
there is nothing to import the delivery image into, so the view records the
failure and stops handing frames to Godot. Nothing else needs the engine's
device. The frame the capture saves is read back on atlas-rt's own device, with
the same ACES fit and gamma the composite shader applies, less the shader's
8-bit dither, which reads as a moiré in a still image.

Two captures with the same flags write the same bytes, so a change to the
renderer shows up as a pixel diff.
