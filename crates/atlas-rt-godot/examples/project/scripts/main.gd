class_name Atlas
extends Node2D

const TARGET_LINEAR := false

## The World a run opens on, so a capture that asks for the same one does not
## read it twice.
const STARTUP_WORLD := "castle"

const COMPOSITE_SHADER := preload("res://atlas_composite.gdshader")
const OVERLAY := preload("res://scripts/loading_overlay.gd")

const RENDER_MODES := {
	"voxel": 0,
	"hull": 1,
	"normal": 2,
	"plain": 3,
}

var view: AtlasRtView
var overlay: OVERLAY
var ui: Control

func _ready() -> void:
	await get_tree().process_frame

	process_mode = Node.PROCESS_MODE_ALWAYS

	var node: AtlasRtView = AtlasRtView.new()
	node.set_anchors_and_offsets_preset(Control.PRESET_FULL_RECT)

	var composite := ShaderMaterial.new()
	composite.shader = COMPOSITE_SHADER
	composite.set_shader_parameter("target_linear", TARGET_LINEAR)
	node.material = composite

	add_child(node)
	self.view = node

	var screen: OVERLAY = OVERLAY.new()
	add_child(screen)
	self.overlay = screen

	ui = get_node("/root/main/UI")

	var cam: Camera3D = get_node("/root/main/player/pivot/camera")
	node.set_camera(cam)
	node.load_world("res://worlds/%s.vox" % STARTUP_WORLD)

	set_mouse_captured(true)

func _input(event: InputEvent) -> void:
	if !(event is InputEventKey and event.is_pressed()):
		return

	if !Main.is_idle(): return

	if event.is_action("pause"):
		set_pause(!get_tree().paused)

func load_world(world_name: String) -> bool:
	if !view: return false
	if !view.load_world("res://worlds/" + world_name + ".vox"): return false

	set_pause(false)

	overlay.watch(world_name)

	return true

func generate_world() ->bool:
	if !view: return false
	if !view.generate_world(0, Vector3i(4096, 4096, 4096)): return false

	set_pause(false)

	overlay.watch()

	return true

func sand_ball() -> bool:
	if !view: return false
	if !view.sand_ball_world(): return false

	set_pause(false)

	overlay.watch()

	return true

func clear_world() -> bool:
	if !view: return false
	if !view.clear_world(): return false

	overlay.watch()

	return true

func is_idle() -> bool:
	return view.job_is_idle()

func set_render_mode(mode_name: String) -> bool:
	if !view: return false
	if !RENDER_MODES.has(mode_name):
		push_error("atlas: render mode %s unsupported" % mode_name)
		return false

	view.set_render_mode(RENDER_MODES[mode_name])

	return true

func set_pause(active: bool) -> void:
	var t := get_tree()
	t.paused = active
	ui.visible = active
	set_mouse_captured(!active)

func set_mouse_captured(enable: bool) -> void:
	if enable:
		Input.set_mouse_mode(Input.MOUSE_MODE_CAPTURED)
	else:
		Input.set_mouse_mode(Input.MOUSE_MODE_VISIBLE)
