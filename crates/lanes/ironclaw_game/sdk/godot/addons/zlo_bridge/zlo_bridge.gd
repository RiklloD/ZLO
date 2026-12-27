## ZLO Game Bridge for Godot 4.
##
## An autoload called `ZLO`. It links to ZLO only when ZLO started the game (or
## asked the editor for it), and never in a release build.
##
## - `ZLO.tune("Jump/height", 12.0, {"max": 40})` answers a number that can be
##   turned while playing. Read it every frame.
## - `ZLO.event("hit", "Knight hits Rat for 12", {"damage": 12})`
## - Entities are the visible nodes of the group `zlo`; without one, every
##   visible CanvasItem and Node3D with a script.
## - State to go back to: nodes of the group `zlo_state`. A node may bring
##   `zlo_save() -> Variant` and `zlo_load(state)`; else its transform and
##   exported variables are kept.
extends Node

const HZ := 60.0

var linked := false
var player := 1
var _url := ""
var _key := ""
var _params := {}
var _queue: Array = []
var _frame := 0
var _steps := 0
var _until := {}
var _sending := false
var _filming := false
var _film_at := 0.0
var _stream_until := 0.0
var _fps := 30.0
var _wide := 480
var _shots: Array = []
var _costs: Array = []
var _perf_at := 0.0
var _keep_at := 0.0
var _listen: HTTPRequest
var _send: HTTPRequest
var _film: HTTPRequest
var _inputs: Array = []
var _scene := ""
var _plan := {}


func _ready() -> void:
	process_mode = Node.PROCESS_MODE_ALWAYS
	if Engine.is_editor_hint() or not OS.is_debug_build():
		return
	_url = OS.get_environment("ZLO_GAME_LINK")
	_key = OS.get_environment("ZLO_GAME_KEY")
	player = maxi(1, OS.get_environment("ZLO_GAME_PLAYER").to_int())
	if _key.is_empty():
		_from_file()
	# Only this computer: the link carries the game's whole state.
	if _key.is_empty() or not _url.begins_with("http://127.0.0.1:"):
		return
	linked = true
	var given := OS.get_environment("ZLO_GAME_SEED").to_int()
	seed(given if given > 0 else 1)
	_listen = _request()
	_send = _request()
	_film = _request()
	_hello.call_deferred()
	_hear()


func _from_file() -> void:
	var text := FileAccess.get_file_as_string("res://zlo/local/link.json")
	var given: Variant = JSON.parse_string(text) if not text.is_empty() else null
	if given is Dictionary:
		_url = str(given.get("link", ""))
		_key = str(given.get("key", ""))


func _request() -> HTTPRequest:
	var r := HTTPRequest.new()
	r.process_mode = Node.PROCESS_MODE_ALWAYS
	r.timeout = 30.0
	add_child(r)
	return r


func tune(name: String, value: Variant, how := {}) -> Variant:
	if _params.has(name):
		return _params[name].value
	var cut := maxi(name.rfind("/"), name.rfind("."))
	var number := value is float or value is int
	var size := absf(float(value)) if number and value != 0 else 1.0
	_params[name] = {
		"name": name, "group": how.get("group", name.substr(0, cut) if cut > 0 else "Game"),
		"label": how.get("label", name.substr(cut + 1).capitalize()), "value": value, "default": value,
		"kind": "bool" if value is bool else "number" if number else "color" if value is Color else "choice",
		"min": how.get("min", -size * 3 if number and value < 0 else 0.0) if number else null,
		"max": how.get("max", size * 3) if number else null,
		"step": how.get("step", 1.0 if value is int else size / 100.0) if number else null,
		"unit": how.get("unit", ""), "choices": how.get("choices", []),
	}
	if linked:
		_tell_params.call_deferred()
	return value


func event(kind: String, text := "", data: Variant = {}, level := "info") -> void:
	if linked:
		_say({"t": "event", "at": _at(), "kind": kind, "text": text if text else kind, "data": _plain(data), "level": level})


func _at() -> float:
	return _frame * 1000.0 / HZ


func _say(message: Dictionary) -> void:
	_queue.append(message)
	if _queue.size() > 4000:
		_queue = _queue.slice(1000)


func _tell_params() -> void:
	var list: Array = []
	for p: Dictionary in _params.values():
		var q := p.duplicate()
		q.value = _plain(p.value)
		q["default"] = _plain(p["default"])
		list.append(q)
	_say({"t": "params", "list": list})


func _hello() -> void:
	var size := get_viewport().get_visible_rect().size
	_say({
		"t": "hello", "engine": "godot", "name": ProjectSettings.get_setting("application/config/name", "Game"),
		"scene": _scene_name(), "caps": ["pause", "step", "input", "pick", "entities", "tune", "snapshot", "restore", "scene"],
		"w": int(size.x), "h": int(size.y), "schema": "godot",
	})
	_tell_params()


func _scene_name() -> String:
	var scene := get_tree().current_scene
	return str(scene.name) if scene else ""


func _physics_process(_delta: float) -> void:
	if not linked:
		return
	if get_tree().paused:
		return
	_frame += 1
	for e: InputEvent in _plan.get(_frame, []):
		Input.parse_input_event(e)
	_plan.erase(_frame)
	if _steps > 0:
		_steps -= 1
		if _steps == 0:
			_hold(true)
	if _until.has(_frame):
		for answer: Callable in _until[_frame]:
			answer.call()
		_until.erase(_frame)


func _process(delta: float) -> void:
	if not linked:
		return
	var now := Time.get_ticks_msec() / 1000.0
	_costs.append(snappedf(maxf(Performance.get_monitor(Performance.TIME_PROCESS) + Performance.get_monitor(Performance.TIME_PHYSICS_PROCESS), 0.0) * 1000.0, 0.01))
	if now - _perf_at >= 0.25:
		_say({
			"t": "perf", "at": _at(), "fps": snappedf(_costs.size() / maxf(now - _perf_at, 0.001), 0.1), "ms": _costs,
			"draws": Performance.get_monitor(Performance.RENDER_TOTAL_DRAW_CALLS_IN_FRAME),
			"triangles": Performance.get_monitor(Performance.RENDER_TOTAL_PRIMITIVES_IN_FRAME),
			"entities": Performance.get_monitor(Performance.OBJECT_NODE_COUNT),
			"memory_mb": snappedf(Performance.get_monitor(Performance.MEMORY_STATIC) / 1048576.0, 0.1),
			"texture_mb": snappedf(Performance.get_monitor(Performance.RENDER_TEXTURE_MEM_USED) / 1048576.0, 0.1),
			"marks": {"process": snappedf(Performance.get_monitor(Performance.TIME_PROCESS) * 1000.0, 0.01), "physics": snappedf(Performance.get_monitor(Performance.TIME_PHYSICS_PROCESS) * 1000.0, 0.01)},
		})
		_costs = []
		_perf_at = now
		var scene := _scene_name()
		if scene != _scene:
			_scene = scene
			_say({"t": "scene", "name": scene})
	if now - _keep_at >= 1.0 and not get_tree().paused:
		_keep_at = now
		if not get_tree().get_nodes_in_group("zlo_state").is_empty():
			var snap := _snapshot()
			snap["t"] = "snap"
			_say(snap)
	if not _inputs.is_empty():
		_say({"t": "input", "events": _inputs})
		_inputs = []
	_flush()
	var every := 1.0 / _fps if now < _stream_until else 1.0
	if not _shots.is_empty() or now - _film_at >= every:
		_film_at = now
		_picture()


func _input(e: InputEvent) -> void:
	if not linked or get_tree().paused:
		return
	var out := {}
	if e is InputEventKey and not e.echo:
		out = {"k": "key", "type": "keydown" if e.pressed else "keyup", "code": OS.get_keycode_string(e.physical_keycode if e.physical_keycode else e.keycode)}
	elif e is InputEventMouseButton:
		out = {"k": "pointer", "type": "down" if e.pressed else "up", "button": e.button_index}
	elif e is InputEventMouseMotion:
		out = {"k": "pointer", "type": "move"}
	if out.is_empty():
		return
	if e is InputEventMouse:
		var size := get_viewport().get_visible_rect().size
		out["x"] = e.position.x / size.x
		out["y"] = e.position.y / size.y
	out["f"] = _frame + 1
	out["at"] = out.f * 1000.0 / HZ
	_inputs.append(out)


func _hold(on: bool) -> void:
	get_tree().paused = on
	_say({"t": "status", "paused": on, "at": _at(), "frame": _frame, "speed": Engine.time_scale, "replaying": false})


func _after(frames: int, answer: Callable) -> void:
	var at := _frame + maxi(frames, 1)
	if not _until.has(at):
		_until[at] = []
	_until[at].append(answer)


# ── what is there ────────────────────────────────────────────────────────────

func _nodes() -> Array:
	var named := get_tree().get_nodes_in_group("zlo")
	if not named.is_empty():
		return named
	var out: Array = []
	var open: Array = [get_tree().current_scene] if get_tree().current_scene else []
	while not open.is_empty() and out.size() < 800:
		var n: Node = open.pop_back()
		if (n is CanvasItem or n is Node3D) and n.get_script() and n.is_visible_in_tree():
			out.append(n)
		open.append_array(n.get_children())
	return out


func _box(n: Node) -> Array:
	var size := get_viewport().get_visible_rect().size
	if n is Control:
		var r: Rect2 = n.get_global_transform_with_canvas() * Rect2(Vector2.ZERO, n.size)
		return [r.position.x / size.x, r.position.y / size.y, r.size.x / size.x, r.size.y / size.y]
	if n is Node2D:
		var own := Rect2(-24, -24, 48, 48)
		for c: Node in [n] + n.get_children():
			if c is Sprite2D and c.texture:
				own = (c.transform if c != n else Transform2D()) * c.get_rect()
				break
			if c is AnimatedSprite2D and c.sprite_frames:
				var t: Texture2D = c.sprite_frames.get_frame_texture(c.animation, c.frame)
				if t:
					own = Rect2(c.position - t.get_size() / 2.0, t.get_size())
					break
		var r2: Rect2 = n.get_global_transform_with_canvas() * own
		return [r2.position.x / size.x, r2.position.y / size.y, r2.size.x / size.x, r2.size.y / size.y]
	if n is Node3D:
		var cam := get_viewport().get_camera_3d()
		if not cam or cam.is_position_behind(n.global_position):
			return []
		var half := 0.6
		for c: Node in [n] + n.get_children():
			if c is VisualInstance3D:
				half = maxf(c.get_aabb().size.length() / 2.0 * c.global_basis.get_scale().x, 0.05)
				break
		var mid := cam.unproject_position(n.global_position)
		var edge := cam.unproject_position(n.global_position + cam.global_basis.x * half)
		var r3 := maxf(absf(edge.x - mid.x), 4.0)
		return [(mid.x - r3) / size.x, (mid.y - r3) / size.y, r3 * 2 / size.x, r3 * 2 / size.y]
	return []


func _entity(n: Node, whole := false) -> Dictionary:
	var script: Script = n.get_script()
	var out := {
		"id": str(n.get_instance_id()), "type": script.get_global_name() if script and script.get_global_name() else n.get_class(),
		"name": str(n.name), "box": _box(n), "source": script.resource_path.trim_prefix("res://") if script else null,
		"state": _values(n, whole),
	}
	for c: Node in [n] + n.get_children():
		if c is AnimatedSprite2D:
			out["animation"] = str(c.animation)
		elif c is AnimationPlayer and c.is_playing():
			out["animation"] = c.current_animation
		elif c is Sprite2D and c.texture:
			out["texture"] = c.texture.resource_path.trim_prefix("res://")
	return out


func _values(n: Node, whole := true) -> Dictionary:
	var out := {}
	if n is Node2D or n is Node3D:
		out["position"] = _plain(n.position)
	if "velocity" in n:
		out["velocity"] = _plain(n.velocity)
	for p: Dictionary in n.get_property_list():
		if p.usage & PROPERTY_USAGE_SCRIPT_VARIABLE and out.size() < (80 if whole else 24):
			out[p.name] = _plain(n.get(p.name), 3 if whole else 1)
	return out


func _plain(v: Variant, depth := 4) -> Variant:
	match typeof(v):
		TYPE_NIL, TYPE_BOOL, TYPE_INT, TYPE_STRING:
			return v
		TYPE_FLOAT:
			return snappedf(v, 0.001) if is_finite(v) else str(v)
		TYPE_VECTOR2, TYPE_VECTOR2I:
			return [snappedf(v.x, 0.001), snappedf(v.y, 0.001)]
		TYPE_VECTOR3, TYPE_VECTOR3I:
			return [snappedf(v.x, 0.001), snappedf(v.y, 0.001), snappedf(v.z, 0.001)]
		TYPE_COLOR:
			return "#" + v.to_html(false)
		TYPE_DICTIONARY:
			var out := {}
			if depth > 0:
				for k: Variant in v:
					out[str(k)] = _plain(v[k], depth - 1)
			return out
		TYPE_ARRAY, TYPE_PACKED_INT32_ARRAY, TYPE_PACKED_FLOAT32_ARRAY, TYPE_PACKED_STRING_ARRAY, TYPE_PACKED_VECTOR2_ARRAY:
			var list: Array = []
			if depth > 0:
				for x: Variant in v:
					list.append(_plain(x, depth - 1))
			return list
		TYPE_OBJECT:
			if v is Node:
				return str(v.name)
			return v.resource_path if v is Resource else null
	return str(v)


func _under(x: float, y: float) -> Node:
	var best: Node = null
	var least := INF
	for n: Node in _nodes():
		var b := _box(n)
		if b.is_empty() or x < b[0] or y < b[1] or x > b[0] + b[2] or y > b[1] + b[3]:
			continue
		var area: float = b[2] * b[3]
		if area <= least * 1.6:
			best = n
			least = area
	return best


# ── state ────────────────────────────────────────────────────────────────────

func _snapshot() -> Dictionary:
	var states := {}
	for n: Node in get_tree().get_nodes_in_group("zlo_state"):
		var s: Variant
		if n.has_method("zlo_save"):
			s = n.zlo_save()
		else:
			s = {"transform": var_to_str(n.transform) if n is Node2D or n is Node3D else ""}
			for p: Dictionary in n.get_property_list():
				if p.usage & PROPERTY_USAGE_SCRIPT_VARIABLE and p.type != TYPE_OBJECT and p.type != TYPE_CALLABLE and p.type != TYPE_SIGNAL:
					s[p.name] = var_to_str(n.get(p.name))
		states[str(n.get_path())] = s
	var text := JSON.stringify(states)
	return {"at": _at(), "frame": _frame, "state": {"game": states}, "hash": str(text.hash())}


func _restore(state: Dictionary, frame: Variant) -> String:
	var states: Dictionary = state.get("game", {})
	var gone := 0
	for path: String in states:
		var n := get_node_or_null(NodePath(path))
		if not n:
			gone += 1
			continue
		if n.has_method("zlo_load"):
			n.zlo_load(states[path])
			continue
		for name: String in states[path]:
			if not states[path][name].is_empty():
				n.set(name, str_to_var(states[path][name]))
	if frame != null:
		_frame = int(frame)
	return "" if gone == 0 else "%d nodes of that state are not in the scene now" % gone


# ── the link ─────────────────────────────────────────────────────────────────

func _flush() -> void:
	if _sending or _queue.is_empty():
		return
	_sending = true
	var up := _queue
	_queue = []
	var body := JSON.stringify({"key": _key, "up": up})
	if _send.request(_url, ["Content-Type: text/plain"], HTTPClient.METHOD_POST, body) == OK:
		var r: Array = await _send.request_completed
		if r[1] == 410:
			linked = false
	_sending = false


func _hear() -> void:
	while linked:
		var body := JSON.stringify({"key": _key, "wait_ms": 18000})
		if _listen.request(_url, ["Content-Type: text/plain"], HTTPClient.METHOD_POST, body) != OK:
			await get_tree().create_timer(1.0, true, false, true).timeout
			continue
		var r: Array = await _listen.request_completed
		if r[1] == 410:
			linked = false
			return
		var said: Variant = JSON.parse_string((r[3] as PackedByteArray).get_string_from_utf8())
		if said is Dictionary:
			for d: Dictionary in said.get("down", []):
				_obey(d)
		else:
			await get_tree().create_timer(1.0, true, false, true).timeout


func _answer(id: Variant, value: Variant, why := "") -> void:
	if id != null:
		_say({"t": "reply", "id": int(id), "ok": why.is_empty(), "value": value, "error": why})


func _now() -> Dictionary:
	return {"paused": get_tree().paused, "at": _at(), "frame": _frame, "speed": Engine.time_scale, "scene": _scene_name()}


func _obey(d: Dictionary) -> void:
	var id: Variant = d.get("id")
	var a: Dictionary = d.get("args", {}) if d.get("args") is Dictionary else {}
	match d.op:
		"pause":
			_hold(true)
			_answer(id, _now())
		"resume":
			_hold(false)
			_answer(id, _now())
		"step":
			_steps = int(a.get("frames", 1))
			_after(_steps, func() -> void: _answer(id, _now()))
			get_tree().paused = false
		"speed":
			Engine.time_scale = float(a.x)
			_answer(id, _now())
		"restart":
			get_tree().paused = false
			get_tree().reload_current_scene()
			_answer(id, _now())
		"reload":
			# Godot takes new scripts in by itself; the scene is made anew from them.
			var snap := _snapshot()
			get_tree().reload_current_scene()
			await get_tree().process_frame
			await get_tree().process_frame
			if a.get("keep", true):
				_restore(snap.state, snap.frame)
			_answer(id, _now())
		"scene":
			var path := str(a.name)
			if not path.begins_with("res://"):
				path = "res://" + path
			_answer(id, _now(), "" if get_tree().change_scene_to_file(path) == OK else "no scene is at " + path)
		"entities":
			var all: Array = []
			var q := str(a.get("query", "")).to_lower()
			for n: Node in _nodes():
				var e := _entity(n)
				if (not a.get("type") or e.type == a.type) and (q.is_empty() or (e.name + e.type).to_lower().contains(q)):
					all.append(e)
			_answer(id, {"count": all.size(), "entities": all.slice(0, int(a.get("limit", 100)))})
		"inspect":
			for n: Node in _nodes():
				if str(n.get_instance_id()) == str(a.entity) or str(n.name) == str(a.entity):
					_answer(id, _entity(n, true))
					return
			_answer(id, null, "nothing is called %s" % a.entity)
		"pick":
			if a.get("region"):
				var g: Array = a.region
				var got: Array = []
				for n: Node in _nodes():
					var b := _box(n)
					if not b.is_empty() and b[0] < g[0] + g[2] and b[0] + b[2] > g[0] and b[1] < g[1] + g[3] and b[1] + b[3] > g[1]:
						got.append(_entity(n))
				_answer(id, {"kind": "region", "region": g, "scene": _scene_name(), "at": _at(), "entities": got})
			else:
				var n := _under(a.x, a.y)
				_answer(id, {"kind": "entity", "point": [a.x, a.y], "scene": _scene_name(), "at": _at(), "entities": [_entity(n, true)]} if n else null)
		"highlight":
			for n: Node in _nodes():
				if n is CanvasItem and str(n.get_instance_id()) in a.get("entities", []):
					var t := create_tween()
					t.tween_property(n, "modulate", Color(2, 1.6, 1), 0.15)
					t.tween_property(n, "modulate", n.modulate, 0.6)
			_answer(id, true)
		"snapshot":
			_answer(id, _snapshot())
		"restore", "replay":
			var why := _restore(a.state, a.get("frame")) if a.get("state") is Dictionary and a.state.has("game") else ""
			var last := roundi(float(a.get("until", _at())) * HZ / 1000.0)
			_plan = {}
			for e: Dictionary in a.get("inputs", []):
				_plan_event(int(e.f), e)
			if last > _frame:
				Engine.time_scale = float(a.get("speed", 1.0))
				_steps = last - _frame
				_after(_steps, func() -> void:
					Engine.time_scale = 1.0
					if not a.get("watch", false):
						_answer(id, _snapshot() if d.op == "replay" else _now()))
				get_tree().paused = false
				if a.get("watch", false):
					_answer(id, _now())
			else:
				_answer(id, _now(), why)
		"input":
			var last := _press(a.events)
			if get_tree().paused:
				_steps = last - _frame
				get_tree().paused = false
			_after(last - _frame, func() -> void: _answer(id, _now()))
		"tune":
			for name: String in a.get("values", {}):
				if _params.has(name):
					var given: Variant = a["values"][name]
					_params[name].value = Color(str(given)) if _params[name].kind == "color" else given
			if a.has("reset"):
				for name: String in _params:
					if a.reset == null or name in a.reset:
						_params[name].value = _params[name]["default"]
			for name: String in a.get("settled", []):
				if _params.has(name):
					_params[name]["default"] = _params[name].value
			_tell_params()
			_answer(id, true)
		"shot":
			_shots.append(id)
		"stream":
			_stream_until = Time.get_ticks_msec() / 1000.0 + float(a.get("for_ms", 7000)) / 1000.0
			_fps = clampf(float(a.get("fps", 30)), 1.0, 60.0)
			_wide = int(a.get("width", 1280))
		"say":
			print("ZLO: ", a.get("note", ""))
		_:
			_answer(id, null, "this plugin does not know %s" % d.op)


func _key_event(code: String, down: bool) -> InputEventKey:
	var names := {"ArrowLeft": "Left", "ArrowRight": "Right", "ArrowUp": "Up", "ArrowDown": "Down", "ShiftLeft": "Shift", "ControlLeft": "Ctrl"}
	var e := InputEventKey.new()
	e.keycode = OS.find_keycode_from_string(names.get(code, code.trim_prefix("Key").trim_prefix("Digit")))
	e.physical_keycode = e.keycode
	e.pressed = down
	return e


func _mouse_event(type: String, x: float, y: float, button := 1) -> InputEvent:
	var at := Vector2(x, y) * get_viewport().get_visible_rect().size
	if type == "move":
		var m := InputEventMouseMotion.new()
		m.position = at
		m.global_position = at
		return m
	var b := InputEventMouseButton.new()
	b.button_index = maxi(button, 1) as MouseButton
	b.pressed = type == "down"
	b.position = at
	b.global_position = at
	return b


func _plan_event(frame: int, e: Dictionary) -> void:
	var made: InputEvent = null
	if e.k == "key":
		made = _key_event(e.code, e.type == "keydown")
	elif e.k == "pointer":
		made = _mouse_event(e.type, e.x, e.y, int(e.get("button", 1)))
	if made:
		_put(frame, made)


func _put(frame: int, e: InputEvent) -> void:
	if not _plan.has(frame):
		_plan[frame] = []
	_plan[frame].append(e)


## Lays out what an agent presses, frame by frame; answers the last one.
func _press(events: Array) -> int:
	var at := _frame + 1
	var last := at
	for e: Dictionary in events:
		var n := maxi(1, roundi(float(e.get("ms", 80 if e.kind == "tap" else 400)) * HZ / 1000.0))
		# A browser counts left, middle, right; Godot left, right, middle.
		var button: int = [1, 3, 2][clampi(int(e.get("button", 0)), 0, 2)]
		match e.kind:
			"tap", "hold":
				_put(at, _key_event(str(e.key), true))
				_put(at + n, _key_event(str(e.key), false))
				last = maxi(last, at + n)
				if not e.get("also", false):
					at += n
			"down", "up":
				_put(at, _key_event(str(e.key), e.kind == "down") if e.has("key") else _mouse_event(e.kind, e.x, e.y, button))
			"move":
				_put(at, _mouse_event("move", e.x, e.y))
			"click":
				_put(at, _mouse_event("move", e.x, e.y))
				_put(at + 1, _mouse_event("down", e.x, e.y, button))
				_put(at + 4, _mouse_event("up", e.x, e.y, button))
				at += 5
			"action":
				for down: bool in [true, false]:
					var act := InputEventAction.new()
					act.action = str(e.name)
					act.pressed = down
					_put(at if down else at + n, act)
				at += n
			"wait":
				at += n
		at += roundi(float(e.get("wait", 0)) * HZ / 1000.0)
		last = maxi(last, at)
	return last


func _picture() -> void:
	if _filming:
		return
	_filming = true
	await RenderingServer.frame_post_draw
	var picture := get_viewport().get_texture().get_image()
	if picture:
		var now := Time.get_ticks_msec() / 1000.0
		var wide := mini(_wide if now < _stream_until or not _shots.is_empty() else 480, picture.get_width())
		picture.resize(wide, roundi(picture.get_height() * float(wide) / picture.get_width()), Image.INTERPOLATE_BILINEAR)
		var head := JSON.stringify({"key": _key, "w": picture.get_width(), "h": picture.get_height()}) + "\n"
		var body := head.to_utf8_buffer()
		body.append_array(picture.save_jpg_to_buffer(0.78))
		if _film.request_raw(_url + "/frame", ["Content-Type: text/plain"], HTTPClient.METHOD_POST, body) == OK:
			await _film.request_completed
	for id: Variant in _shots:
		_answer(id, true)
	_shots = []
	_filming = false
