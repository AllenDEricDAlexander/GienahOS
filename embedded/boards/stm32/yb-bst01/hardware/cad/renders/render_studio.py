"""1080p Blender Cycles studio hero renderer for the YB-BST01 balance car assembly.

Usage:
  cad run renders/render_studio.py          # renders both hero_iso.png and hero_front.png
  cad run renders/render_studio.py iso      # renders only hero_iso.png
  cad run renders/render_studio.py front    # renders only hero_front.png
"""

import math
from pathlib import Path
import sys

import bpy
from cad.blender import load
from mathutils import Vector

HERE = Path(__file__).resolve().parent
GLB_PATH = HERE.parent / "GLB" / "yb_bst01_car.glb"

SHOTS = {
    "iso": ("hero_iso.png", Vector((1.05, -1.15, 0.62))),
    "front": ("hero_front.png", Vector((0.35, -1.28, 0.30))),
}


def _configure_cycles_or_eevee(scene):
    try:
        scene.render.engine = "CYCLES"
        prefs = bpy.context.preferences.addons["cycles"].preferences
        selected_kind = None
        for kind in ("METAL", "OPTIX", "CUDA", "HIP", "ONEAPI"):
            try:
                prefs.compute_device_type = kind
            except TypeError:
                continue
            prefs.get_devices()
            if any(device.type == kind for device in prefs.devices):
                selected_kind = kind
                break
        for device in prefs.devices:
            device.use = (device.type == selected_kind) if selected_kind else (device.type == "CPU")
        scene.cycles.device = "GPU" if selected_kind and any(d.use for d in prefs.devices) else "CPU"
        scene.cycles.samples = 48
        scene.cycles.use_denoising = True
        scene.cycles.denoiser = "OPENIMAGEDENOISE"
        scene.cycles.max_bounces = 12
        scene.cycles.transmission_bounces = 12
        scene.cycles.glossy_bounces = 6
        scene.cycles.transparent_max_bounces = 12
        active_devs = [f"{d.name} ({d.type})" for d in prefs.devices if d.use]
        print(f"[render_studio] Engine=CYCLES device={scene.cycles.device} active={active_devs}")
    except Exception as exc:
        print(f"[render_studio] CYCLES setup warning ({exc}); falling back to BLENDER_EEVEE")
        scene.render.engine = "BLENDER_EEVEE"


def _make_floor_material():
    mat = bpy.data.materials.new(name="StudioFloorMat")
    if mat.node_tree is None:
        mat.use_nodes = True
    bsdf = mat.node_tree.nodes.get("Principled BSDF")
    if bsdf is not None:
        bsdf.inputs["Base Color"].default_value = (0.93, 0.94, 0.96, 1.0)
        bsdf.inputs["Roughness"].default_value = 0.86
        if "Specular IOR Level" in bsdf.inputs:
            bsdf.inputs["Specular IOR Level"].default_value = 0.18
    return mat


def main(argv):
    requested = [arg.lower() for arg in argv if arg.lower() in SHOTS]
    shot_keys = requested if requested else ["iso", "front"]

    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    model = load(GLB_PATH)

    print(f"[render_studio] Loaded {GLB_PATH.name}: box={model.box}, center={model.center}, size={model.size}")

    scene.render.resolution_x = 1920
    scene.render.resolution_y = 1080
    scene.render.resolution_percentage = 100
    scene.render.film_transparent = False
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGBA"
    scene.view_settings.view_transform = "Standard"

    # Studio camera aimed at model.center with 85 mm product portrait lens
    aim = bpy.data.objects.new("aim", None)
    aim.location = model.center

    camera = bpy.data.objects.new("camera", bpy.data.cameras.new("camera"))
    camera.data.lens = 85.0
    camera.data.clip_start = 0.01
    camera.data.clip_end = 50.0
    track = camera.constraints.new("TRACK_TO")
    track.target = aim
    track.track_axis = "TRACK_NEGATIVE_Z"
    track.up_axis = "UP_Y"

    for obj in (aim, camera):
        scene.collection.objects.link(obj)
    scene.camera = camera

    view_half_tan = math.tan(camera.data.angle / 2.0) * min(
        1.0,
        scene.render.resolution_y / scene.render.resolution_x,
    )
    distance = (model.size.length / 2.0) / view_half_tan * 1.14

    # 3-point AREA studio lighting scaled by distance ** 2 (front is -Y)
    def add_area_light(name, direction, power, rel_size, color=(1.0, 1.0, 1.0)):
        light_data = bpy.data.lights.new(name, "AREA")
        light_data.energy = power * (distance ** 2)
        light_data.size = rel_size * distance
        light_data.color = color
        light_obj = bpy.data.objects.new(name, light_data)
        light_obj.location = model.center + (distance * 1.15) * Vector(direction).normalized()
        l_track = light_obj.constraints.new("TRACK_TO")
        l_track.target = aim
        l_track.track_axis = "TRACK_NEGATIVE_Z"
        l_track.up_axis = "UP_Y"
        scene.collection.objects.link(light_obj)

    add_area_light("key", (1.05, -1.05, 1.05), 5.2, 0.58, color=(1.0, 0.99, 0.97))
    add_area_light("fill", (-1.15, -0.95, 0.40), 2.1, 1.05, color=(0.95, 0.97, 1.0))
    add_area_light("rim", (-0.15, 1.15, 0.88), 4.0, 0.42, color=(0.98, 0.99, 1.0))

    # Clean neutral studio floor plane at model.box[0].z catching soft contact shadows
    bpy.ops.mesh.primitive_plane_add(
        size=14.0 * model.size.length,
        location=(model.center.x, model.center.y, model.box[0].z),
    )
    floor_obj = bpy.context.active_object
    floor_obj.name = "studio_floor"
    floor_obj.data.materials.append(_make_floor_material())

    # Soft studio world background (0.93, 0.94, 0.96, 1.0)
    world = bpy.data.worlds.new("studio_world")
    if world.node_tree is None:
        world.use_nodes = True
    scene.world = world
    bg_node = world.node_tree.nodes["Background"]
    bg_node.inputs["Color"].default_value = (0.93, 0.94, 0.96, 1.0)
    bg_node.inputs["Strength"].default_value = 0.65

    _configure_cycles_or_eevee(scene)

    for key in shot_keys:
        filename, direction = SHOTS[key]
        out_path = HERE / filename
        camera.location = model.center + distance * direction.normalized()
        bpy.context.view_layer.update()
        print(f"[render_studio] Rendering {key} -> {out_path} (cam={tuple(round(v, 4) for v in camera.location)})")
        scene.render.filepath = str(out_path)
        try:
            bpy.ops.render.render(write_still=True)
        except Exception as exc:
            if scene.render.engine == "CYCLES":
                print(f"[render_studio] CYCLES render failed ({exc}); retrying with BLENDER_EEVEE")
                scene.render.engine = "BLENDER_EEVEE"
                bpy.ops.render.render(write_still=True)
            else:
                raise
        print(f"[render_studio] Wrote {out_path}")


if __name__ == "__main__":
    main(sys.argv[1:])
