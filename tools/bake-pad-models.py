#!/usr/bin/env python3
"""Bakes padscope's DualSense and Xbox glTF models into .pad meshes.

The shell draws the controller panel with a depth-buffered rasterizer of its
own on the CPU, lit per vertex, so it needs a few tens of thousands of
triangles with normals rather than the 100k-triangle source. Per part this
welds the source's vertices on a grid (one output vertex per cell and normal
direction, so a hard edge stays hard and a smooth face stays smooth), drops
the triangles that collapse, and stores every vertex with its normal, its
material role and an ambient occlusion term measured on the whole source
model.

usage: python3 -I tools/bake-pad-models.py [padscope_assets_dir] [out_dir]
       python3 -I tools/bake-pad-models.py --check <file.pad>
"""

import json
import struct
import sys
from pathlib import Path

import numpy as np

MAGIC = b"FSPAD\x00\x00\x02"

CHANGES = (
    "Changes for FormalShell (`tools/bake-pad-models.py`, the `.pad` file beside this one): "
    "textures and materials dropped for a role per vertex; vertices welded on a grid and the "
    "triangles that collapse removed; normals rebuilt from the faces; an ambient occlusion "
    "term baked per vertex; triangles no direction can see removed."
)

# What a vertex is made of, which the view gives a colour.
SHELL, TRIM, CONTROL, GLOW = 0, 1, 2, 3

MODELS = {
    "dualsense": {
        # Weld grid in model units (788 across the pad), per part.
        "cell": {"body": 5.0, "dpad": 7.0, "touchpad": 9.0},
        "default_cell": 5.0,
        # glTF material index to role on the body; every other part is a control.
        "body_roles": {0: SHELL, 1: TRIM, 2: SHELL},
        "part_roles": {"touchpad": SHELL},
        # Sightline's own replacement part is wound inside out.
        "inside_out": ["btn_ps"],
        # The lightbar runs down both sides of the touchpad: its face past
        # this share of its half width.
        "glow": {"touchpad": 0.91},
    },
    "xbox": {
        "cell": {"body": 4.5, "dpad": 6.0},
        "default_cell": 5.0,
        "body_roles": {0: SHELL},
        "part_roles": {},
        "inside_out": ["btn_guide"],
        "glow": {},
    },
}

# Points nearer than this are one point, and faces further apart than the
# crease angle keep their own normals.
WELD = 0.05
CREASE_COS = np.cos(np.radians(38.0))

AO_DIRECTIONS = 160
AO_CELL = 4.0

COMPONENT_DTYPE = {5120: np.int8, 5121: np.uint8, 5122: np.int16, 5123: np.uint16, 5125: np.uint32, 5126: np.float32}
TYPE_WIDTH = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4}


def read_accessor(gltf, bin_data, index):
    acc = gltf["accessors"][index]
    view = gltf["bufferViews"][acc["bufferView"]]
    dtype = np.dtype(COMPONENT_DTYPE[acc["componentType"]])
    width = TYPE_WIDTH[acc["type"]]
    start = view.get("byteOffset", 0) + acc.get("byteOffset", 0)
    stride = view.get("byteStride", 0) or dtype.itemsize * width
    count = acc["count"]
    raw = np.frombuffer(bin_data, dtype=np.uint8, count=stride * (count - 1) + dtype.itemsize * width, offset=start)
    rows = np.lib.stride_tricks.as_strided(raw, shape=(count, dtype.itemsize * width), strides=(stride, 1))
    out = np.ascontiguousarray(rows).view(dtype).reshape(count, width)
    return out if width > 1 else out[:, 0]


def load_parts(gltf_path, inside_out=()):
    gltf = json.loads(gltf_path.read_text())
    bin_data = (gltf_path.parent / gltf["buffers"][0]["uri"]).read_bytes()
    parts = {}
    for node in gltf["nodes"]:
        if "mesh" not in node:
            continue
        part = parts.setdefault(node["name"], {
            "name": node["name"],
            "pivot": np.array(node.get("translation", [0.0, 0.0, 0.0]), dtype=np.float64),
            "positions": [], "normals": [], "materials": [], "triangles": [], "count": 0,
        })
        for prim in gltf["meshes"][node["mesh"]]["primitives"]:
            if prim.get("mode", 4) != 4:
                raise SystemExit(f"{node['name']}: only triangle lists are supported")
            pos = read_accessor(gltf, bin_data, prim["attributes"]["POSITION"]).astype(np.float64)
            nrm = read_accessor(gltf, bin_data, prim["attributes"]["NORMAL"]).astype(np.float64)
            if "indices" in prim:
                idx = read_accessor(gltf, bin_data, prim["indices"]).astype(np.int64)
            else:
                idx = np.arange(len(pos), dtype=np.int64)
            part["positions"].append(pos)
            part["normals"].append(nrm)
            part["materials"].append(np.full(len(pos), prim.get("material", 0), dtype=np.int64))
            part["triangles"].append(idx.reshape(-1, 3) + part["count"])
            part["count"] += len(pos)
    out = []
    for part in parts.values():
        for key in ("positions", "normals", "materials", "triangles"):
            part[key] = np.concatenate(part[key])
        if part["name"] in inside_out:
            part["triangles"] = part["triangles"][:, [0, 2, 1]]
        smooth(part)
        out.append(part)
    return out


def smooth(part):
    """Gives every triangle corner a vertex of its own with a normal made from the geometry.

    The glTFs' normals were not carried through the re-basing of the meshes
    and point wherever. The winding is sound, so a corner takes the
    area-weighted mean of the faces round its point that lie within
    CREASE_COS of its own face: a rounded face shades smooth and a crease
    stays a crease.
    """
    triangles = part["triangles"]
    corners = part["positions"][triangles]
    face = np.cross(corners[:, 1] - corners[:, 0], corners[:, 2] - corners[:, 0])
    unit = face / np.maximum(np.linalg.norm(face, axis=1), 1e-12)[:, None]
    points = corners.reshape(-1, 3)
    corner_face = np.repeat(np.arange(len(triangles)), 3)
    _, point_id = np.unique(np.round(points / WELD).astype(np.int64), axis=0, return_inverse=True)
    point_id = point_id.reshape(-1)
    order = np.argsort(point_id, kind="stable")
    sorted_id, sorted_face = point_id[order], corner_face[order]
    total = np.zeros((len(points), 3))
    for shift in range(int(np.bincount(point_id).max())):
        other_id, other_face = np.roll(sorted_id, -shift), np.roll(sorted_face, -shift)
        near = (other_id == sorted_id) & (np.einsum("ij,ij->i", unit[sorted_face], unit[other_face]) > CREASE_COS)
        # Each pair of corners at a point meets once per order.
        np.add.at(total, order[near], face[other_face[near]])
        if shift:
            np.add.at(total, np.roll(order, -shift)[near], face[sorted_face[near]])
    part["positions"] = points
    part["normals"] = total / np.maximum(np.linalg.norm(total, axis=1), 1e-12)[:, None]
    part["materials"] = part["materials"][triangles].reshape(-1)
    part["triangles"] = np.arange(len(points)).reshape(-1, 3)


def sphere_directions(count):
    i = np.arange(count) + 0.5
    y = 1.0 - 2.0 * i / count
    r = np.sqrt(1.0 - y * y)
    phi = i * np.pi * (3.0 - np.sqrt(5.0))
    return np.stack([np.cos(phi) * r, y, np.sin(phi) * r], axis=1)


def surface_samples(positions, triangles, spacing, rng):
    """Points over every triangle no further apart than about `spacing`."""
    a, b, c = (positions[triangles[:, i]] for i in range(3))
    area = 0.5 * np.linalg.norm(np.cross(b - a, c - a), axis=1)
    count = np.maximum(1, np.ceil(area / (0.35 * spacing * spacing)).astype(np.int64))
    which = np.repeat(np.arange(len(triangles)), count)
    u, v = rng.random(len(which)), rng.random(len(which))
    flip = u + v > 1.0
    u[flip], v[flip] = 1.0 - u[flip], 1.0 - v[flip]
    inside = a[which] + (b[which] - a[which]) * u[:, None] + (c[which] - a[which]) * v[:, None]
    return np.concatenate([inside, positions])


def ambient_occlusion(parts):
    """Per source vertex, the cosine-weighted share of the sky it sees past the whole model.

    A depth map per direction, splatted from points sampled over every
    triangle, stands in for the rays.
    """
    rng = np.random.default_rng(7)
    cloud = np.concatenate([surface_samples(p["positions"] + p["pivot"], p["triangles"], AO_CELL, rng) for p in parts])
    points = np.concatenate([p["positions"] + p["pivot"] for p in parts])
    normals = np.concatenate([p["normals"] for p in parts])
    seen = np.zeros(len(points))
    weight = np.zeros(len(points))
    for d in sphere_directions(AO_DIRECTIONS):
        helper = np.array([1.0, 0.0, 0.0]) if abs(d[0]) < 0.9 else np.array([0.0, 1.0, 0.0])
        u = np.cross(d, helper)
        u /= np.linalg.norm(u)
        v = np.cross(d, u)
        ca, cb, cd = cloud @ u, cloud @ v, cloud @ d
        lo_a, lo_b = ca.min() - AO_CELL, cb.min() - AO_CELL
        width = int((ca.max() - lo_a) / AO_CELL) + 3
        height = int((cb.max() - lo_b) / AO_CELL) + 3
        depth = np.full(width * height, -np.inf)
        np.maximum.at(depth, ((cb - lo_b) / AO_CELL).astype(np.int64) * width + ((ca - lo_a) / AO_CELL).astype(np.int64), cd)
        cos = normals @ d
        facing = cos > 0.05
        pa, pb, pd = points[facing] @ u, points[facing] @ v, points[facing] @ d
        c = cos[facing]
        # A face leaning away from the direction spans more depth inside one cell.
        bias = AO_CELL * (1.0 + 1.5 * np.sqrt(1.0 - c * c) / np.maximum(c, 0.12))
        front = depth[((pb - lo_b) / AO_CELL).astype(np.int64) * width + ((pa - lo_a) / AO_CELL).astype(np.int64)]
        seen[facing] += c * (pd >= front - bias)
        weight[facing] += c
    ao = seen / np.maximum(weight, 1e-9)
    out, at = [], 0
    for p in parts:
        out.append(ao[at:at + len(p["positions"])])
        at += len(p["positions"])
    return out


def roles(part, params):
    name = part["name"]
    if name == "body":
        table = params["body_roles"]
        role = np.array([table[int(m)] for m in part["materials"]], dtype=np.int64)
    else:
        role = np.full(len(part["positions"]), params["part_roles"].get(name, CONTROL), dtype=np.int64)
    if name in params["glow"]:
        x = part["positions"][:, 0]
        half = max(abs(x.min()), abs(x.max()))
        side = np.abs(x) > half * params["glow"][name]
        role[side] = GLOW
    return role


def weld(part, role, ao, cell):
    """Vertex clustering: one vertex per grid cell, source material, normal direction and role.

    A cell's vertices of one material share a position, their mean, so a
    crease stays closed, and two skins a hair apart (the front shell over the
    back one at the grips) each keep to their own side.
    """
    positions, normals = part["positions"], part["normals"]
    grid = np.floor(positions / cell).astype(np.int64)
    _, cell_id = np.unique(np.column_stack([grid, part["materials"]]), axis=0, return_inverse=True)
    cell_id = cell_id.reshape(-1)
    cells = cell_id.max() + 1
    centre = np.zeros((cells, 3))
    np.add.at(centre, cell_id, positions)
    centre /= np.bincount(cell_id, minlength=cells)[:, None]

    bucket = np.round(normals * 1.5).astype(np.int64)
    key = np.column_stack([cell_id, bucket, role])
    _, first, vertex_id = np.unique(key, axis=0, return_index=True, return_inverse=True)
    vertex_id = vertex_id.reshape(-1)
    count = len(first)
    normal = np.zeros((count, 3))
    np.add.at(normal, vertex_id, normals)
    normal /= np.maximum(np.linalg.norm(normal, axis=1), 1e-9)[:, None]
    shade = np.zeros(count)
    np.add.at(shade, vertex_id, ao)
    shade /= np.bincount(vertex_id, minlength=count)

    tri_cells = cell_id[part["triangles"]]
    alive = (tri_cells[:, 0] != tri_cells[:, 1]) & (tri_cells[:, 1] != tri_cells[:, 2]) & (tri_cells[:, 0] != tri_cells[:, 2])
    if part["name"] == "body":
        # What no direction sees past the body itself never shows: the shell's inside.
        alive &= (ao[part["triangles"]] > 0.004).any(axis=1)
    triangles = vertex_id[part["triangles"][alive]]
    # The same three vertices once, whatever corner a copy starts on.
    turn = np.argmin(triangles, axis=1)
    rolled = np.stack([np.take_along_axis(triangles, ((turn + k) % 3)[:, None], axis=1)[:, 0] for k in range(3)], axis=1)
    triangles = np.unique(rolled, axis=0)

    used = np.unique(triangles)
    remap = np.full(count, -1, dtype=np.int64)
    remap[used] = np.arange(len(used))
    return {
        "positions": centre[cell_id[first]][used],
        "normals": normal[used],
        "roles": role[first][used],
        "ao": shade[used],
        "triangles": remap[triangles],
    }


def bake(gltf_path, out_path, params):
    parts = load_parts(gltf_path, params["inside_out"])
    occlusion = ambient_occlusion(parts)
    radius = 0.0
    blob = bytearray(MAGIC)
    blob += struct.pack("<H", len(parts))
    radius_at = len(blob)
    blob += struct.pack("<f", 0.0)
    total = [0, 0]
    for part, ao in zip(parts, occlusion):
        pivot = part["pivot"]
        radius = max(radius, float(np.linalg.norm(part["positions"] + pivot, axis=1).max()))
        mesh = weld(part, roles(part, params), ao, params["cell"].get(part["name"], params["default_cell"]))
        positions = mesh["positions"]
        if len(positions) >= 65536:
            raise SystemExit(f"{part['name']}: {len(positions)} vertices do not fit u16 indices")
        lo, hi = positions.min(axis=0), positions.max(axis=0)
        extent = np.where(hi - lo == 0, 1.0, hi - lo)
        name = part["name"].encode("ascii")
        blob += struct.pack("<B", len(name)) + name
        blob += struct.pack("<3f", *pivot) + struct.pack("<3f", *lo) + struct.pack("<3f", *hi)
        blob += struct.pack("<I", len(positions))
        q = (np.round((positions - lo) / extent * 65534) - 32767).astype("<i2")
        n = np.clip(np.round(mesh["normals"] * 127), -127, 127).astype("i1")
        shade = np.clip(np.round(mesh["ao"] * 255), 0, 255).astype("u1")
        vertices = np.zeros(len(positions), dtype=np.dtype([("p", "<i2", 3), ("n", "i1", 3), ("role", "u1"), ("ao", "u1")]))
        vertices["p"], vertices["n"], vertices["role"], vertices["ao"] = q, n, mesh["roles"], shade
        blob += vertices.tobytes()
        blob += struct.pack("<I", len(mesh["triangles"]))
        blob += mesh["triangles"].astype("<u2").tobytes()
        total[0] += len(positions)
        total[1] += len(mesh["triangles"])
        print(f"  {part['name']:<12} source {len(part['triangles']):6}  triangles {len(mesh['triangles']):6}  vertices {len(positions):6}")
    struct.pack_into("<f", blob, radius_at, radius)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(bytes(blob))
    print(f"  total {total[1]} triangles, {total[0]} vertices, radius {radius:.1f}, {len(blob)} bytes -> {out_path}")


def check(path):
    data = Path(path).read_bytes()
    if data[:8] != MAGIC:
        raise SystemExit(f"{path}: bad magic")
    part_count, radius = struct.unpack_from("<Hf", data, 8)
    at = 14
    print(f"{path}: radius {radius:.1f}, {part_count} parts")
    total = 0
    for _ in range(part_count):
        name_len = data[at]
        name = data[at + 1:at + 1 + name_len].decode("ascii")
        at += 1 + name_len + 36
        (vertices,) = struct.unpack_from("<I", data, at)
        at += 4 + vertices * 11
        (triangles,) = struct.unpack_from("<I", data, at)
        at += 4
        index = np.frombuffer(data, dtype="<u2", count=triangles * 3, offset=at)
        at += triangles * 6
        assert (index < vertices).all(), f"{name}: index out of range"
        total += triangles
        print(f"  {name:<12} vertices {vertices:6}  triangles {triangles:6}")
    assert at == len(data), f"{len(data) - at} trailing bytes"
    print(f"  total triangles {total}")


def main(argv):
    if argv[:1] == ["--check"]:
        for path in argv[1:]:
            check(path)
        return
    repo = Path(__file__).resolve().parent.parent
    assets = Path(argv[0]) if len(argv) > 0 else Path.home() / "Developer/padscope/assets"
    out = Path(argv[1]) if len(argv) > 1 else repo / "crates/formalshell-rs/assets/controller"
    for model, params in MODELS.items():
        print(model)
        bake(assets / model / f"{model}.gltf", out / model / f"{model}.pad", params)
        credit = (assets / model / "ATTRIBUTION.md").read_text().rstrip("\n")
        (out / model / "ATTRIBUTION.md").write_text(f"{credit}\n\n{CHANGES}\n")


if __name__ == "__main__":
    main(sys.argv[1:])
