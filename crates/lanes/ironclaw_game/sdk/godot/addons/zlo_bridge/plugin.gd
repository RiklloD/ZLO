@tool
extends EditorPlugin


func _enter_tree() -> void:
	add_autoload_singleton("ZLO", "res://addons/zlo_bridge/zlo_bridge.gd")


func _exit_tree() -> void:
	remove_autoload_singleton("ZLO")
