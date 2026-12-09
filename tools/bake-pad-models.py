#!/usr/bin/env python3
"""Bakes padscope's DualSense and Xbox glTF models into .pad meshes.

The shell draws the controller panel with a depth-buffered rasterizer of its
own on the CPU, lit per vertex, on every frame the pad moves, so it needs
about ten thousand triangles with normals rather than the 100k-triangle
source. Per part this splits the mesh into its pieces (the skins that share
no point: a DualSense's two white wings, its black middle, its back), gives
each its material role, drops the triangles no direction can see, thins each
piece by quadric edge collapse (large triangles where it is near flat, small
where it curves), rebuilds the normals from the faces, and stores every
vertex with its normal, its role and an ambient occlusion term measured
against the whole source model.

usage: uv run --with numpy --with fast-simplification tools/bake-pad-models.py [padscope_assets_dir] [out_dir]
       python3 -I tools/bake-pad-models.py --check <file.pad>
"""

import json
import struct
import sys
from pathlib import Path

import numpy as np

try:
    import fast_simplification
except ImportError:
    fast_simplification = None

MAGIC = b"FSPAD\x00\x00\x02"

CHANGES = (
    "Changes for FormalShell (`tools/bake-pad-models.py`, the `.pad` file beside this one): "
    "textures and materials dropped for a role per vertex; triangles no direction can see "
    "removed; each piece of the mesh thinned by quadric edge collapse; normals rebuilt from "
    "the faces; an ambient occlusion term baked per vertex."
)

# What a vertex is made of, which the view gives a colour.
SHELL, TRIM, CONTROL, GLOW = 0, 1, 2, 3

MODELS = {
    "dualsense": {
        # The share of its triangles a part keeps.
        "keep": {"body": 0.085, "dpad": 0.045, "touchpad": 0.14, "stick_l": 0.14, "stick_r": 0.14},
        "default_keep": 0.1,
        # glTF material index to role on the body; every other part is a control.
        # Material 0 is the whole face, 2 the back.
        "body_roles": {0: TRIM, 1: TRIM, 2: SHELL},
        # The body's piece nearest each point takes the role beside it: the
        # two wings of the face are the white plastic, its middle the black.
        # They carry the pad's outline and the long curve of its grips, so
        # they keep the larger share beside the role.
        "pieces": [((-300.0, 40.0, 0.0), SHELL, 0.3), ((300.0, 40.0, 0.0), SHELL, 0.3)],
        "part_roles": {"touchpad": SHELL},
        # Sightline's own replacement part is wound inside out.
        "inside_out": ["btn_ps"],
        # The lightbar runs down both sides of the touchpad: past this
        # share of its half width.
        "glow": {"touchpad": 0.93},
    },
    "xbox": {
        "keep": {"body": 0.22, "dpad": 0.12, "stick_l": 0.16, "stick_r": 0.16},
        "default_keep": 0.12,
        "body_roles": {0: SHELL},
        # The bridge between the bumpers.
        "pieces": [((0.0, -80.0, -255.0), TRIM, None)],
        "part_roles": {},
        "inside_out": ["btn_guide"],
        "glow": {},
    },
}

# Points nearer than this are one point, and faces further apart than the
# crease angle keep their own normals.
WELD = 0.05
CREASE_COS = np.cos(np.radians(38.0))

# A piece this small is kept whole, and none is thinned below it.
SMALLEST = 48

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


def sky(parts):
    """A function giving, per point and normal, the cosine-weighted share of the sky seen past the whole model.

    A depth map per direction, splatted from points sampled over every
    source triangle, stands in for the rays.
    """
    rng = np.random.default_rng(7)
    cloud = np.concatenate([surface_samples(p["positions"] + p["pivot"], p["triangles"], AO_CELL, rng) for p in parts])
    maps = []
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
        maps.append((d, u, v, lo_a, lo_b, width, depth))

    def seen(points, normals):
        total = np.zeros(len(points))
        weight = np.zeros(len(points))
        for d, u, v, lo_a, lo_b, width, depth in maps:
            cos = normals @ d
            facing = cos > 0.05
            pa, pb, pd = points[facing] @ u, points[facing] @ v, points[facing] @ d
            c = cos[facing]
            # A face leaning away from the direction spans more depth inside one cell.
            bias = AO_CELL * (1.0 + 1.5 * np.sqrt(1.0 - c * c) / np.maximum(c, 0.12))
            at = np.clip(((pb - lo_b) / AO_CELL).astype(np.int64), 0, len(depth) // width - 1) * width + np.clip(((pa - lo_a) / AO_CELL).astype(np.int64), 0, width - 1)
            total[facing] += c * (pd >= depth[at] - bias)
            weight[facing] += c
        return total / np.maximum(weight, 1e-9)

    return seen


def pieces(part):
    """Per vertex, which piece it is on: the triangles of one material joined through shared points."""
    triangles, materials = part["triangles"], part["materials"]
    _, point = np.unique(np.column_stack([np.round(part["positions"] / WELD).astype(np.int64), materials]), axis=0, return_inverse=True)
    point = point.reshape(-1)
    tri = point[triangles]
    edges = np.concatenate([tri[:, [0, 1]], tri[:, [1, 2]]])
    label = np.arange(point.max() + 1)
    while True:
        low = np.minimum(label[edges[:, 0]], label[edges[:, 1]])
        new = label.copy()
        np.minimum.at(new, edges[:, 0], low)
        np.minimum.at(new, edges[:, 1], low)
        new = new[new]
        if (new == label).all():
            return label[point]
        label = new


def roles(part, piece, params):
    """Per vertex its role, and per piece named in the model's table the share of its triangles it keeps."""
    name = part["name"]
    if name == "body":
        table = params["body_roles"]
        role = np.array([table[int(m)] for m in part["materials"]], dtype=np.int64)
        keeps = {}
        for at, to, keep in params["pieces"]:
            nearest = np.argmin(np.linalg.norm(part["positions"] - np.array(at), axis=1))
            role[piece == piece[nearest]] = to
            if keep is not None:
                keeps[int(piece[nearest])] = keep
        return role, keeps
    return np.full(len(part["positions"]), params["part_roles"].get(name, CONTROL), dtype=np.int64), {}


def lightbar(part, piece, role, share):
    """Makes the part's two side edges pieces of their own that glow: the triangles wholly past `share` of its half width where they lie.

    The half width is taken per slice along z, the part being wider at one
    end than the other.
    """
    positions, triangles = part["positions"], part["triangles"]
    z = positions[:, 2]
    slices = 24
    at = np.clip(((z - z.min()) / (z.max() - z.min()) * slices).astype(np.int64), 0, slices - 1)
    half = np.zeros(slices)
    np.maximum.at(half, at, np.abs(positions[:, 0]))
    x = (positions[:, 0] / (half[at] * share))[triangles]
    for side, strip in enumerate(((x > 1.0).all(axis=1), (x < -1.0).all(axis=1))):
        corners = triangles[strip].reshape(-1)
        piece[corners] = piece.max() + 1 + side
        role[corners] = GLOW


def thin(part, piece, role, seen, keep, keeps):
    """The part with each piece thinned to `keep` of its triangles (or its own share in `keeps`), a vertex per point, normal and role.

    Pieces are thinned one at a time and never joined: two a hair apart (a
    DualSense's wing lying over its middle) welded wherever their edges
    happened to share a grid cell and stayed apart wherever they did not,
    and the gap between them drew as dashes.

    A corner's normal is the mean of the source normals that collapsed into
    its point and face the way its triangle does, so a rounded face still
    shades smooth under triangles too large to say so themselves.
    """
    positions, normals, triangles = part["positions"], part["normals"], part["triangles"]
    if part["name"] == "body":
        # What no direction sees past the body itself never shows: the shell's inside.
        triangles = triangles[(seen[triangles] > 0.004).any(axis=1)]
    axis = np.argmax(np.abs(normals), axis=1)
    way = axis * 2 + (np.take_along_axis(normals, axis[:, None], axis=1)[:, 0] > 0)
    out = {"positions": [], "normals": [], "roles": []}
    flipped = 0
    for which in np.unique(piece[triangles[:, 0]]):
        mine = triangles[piece[triangles[:, 0]] == which].reshape(-1)
        _, first, index = np.unique(np.round(positions[mine] / WELD).astype(np.int64), axis=0, return_index=True, return_inverse=True)
        points, faces, to = positions[mine][first], index.reshape(-1, 3), np.arange(len(first))
        if len(faces) > SMALLEST:
            target = max(SMALLEST, int(len(faces) * keeps.get(int(which), keep)))
            p32, f32 = points.astype(np.float32), faces.astype(np.int32)
            _, _, collapses = fast_simplification.simplify(p32, f32, target_count=target, return_collapses=True)
            points, faces, to = fast_simplification.replay_simplification(p32, f32, collapses)
            points, faces = points.astype(np.float64), faces.astype(np.int64)
        # Per thinned point, its source normals summed by the way they face.
        gathered = np.zeros((len(points), 6, 3))
        np.add.at(gathered, (to[index.reshape(-1)], way[mine]), normals[mine])
        unit = gathered / np.maximum(np.linalg.norm(gathered, axis=2), 1e-12)[:, :, None]
        corners = points[faces]
        face = np.cross(corners[:, 1] - corners[:, 0], corners[:, 2] - corners[:, 0])
        face /= np.maximum(np.linalg.norm(face, axis=1), 1e-12)[:, None]
        # A collapse can fold a triangle over onto its back: no source normal
        # at any corner faces its way and one at every corner faces the
        # other. It is turned to face the way the surface it stands for did.
        agree = np.einsum("cwi,ci->cw", unit[faces.reshape(-1)], np.repeat(face, 3, axis=0))
        folded = ~(agree > 0.5).any(axis=1).reshape(-1, 3).any(axis=1) & (agree < -0.5).any(axis=1).reshape(-1, 3).all(axis=1)
        faces[folded] = faces[folded][:, [0, 2, 1]]
        face[folded] *= -1
        flipped += int(folded.sum())
        face = np.repeat(face, 3, axis=0)
        at = faces.reshape(-1)
        along = np.einsum("cwi,ci->cw", unit[at], face) > 0.5
        normal = (gathered[at] * along[:, :, None]).sum(axis=1)
        length = np.linalg.norm(normal, axis=1)
        normal = np.where(length[:, None] > 1e-9, normal / np.maximum(length, 1e-12)[:, None], face)
        out["positions"].append(points[at])
        out["normals"].append(normal)
        out["roles"].append(np.full(len(at), role[mine[0]], dtype=np.int64))
    corner, normal, corner_role = (np.concatenate(out[k]) for k in ("positions", "normals", "roles"))
    key = np.column_stack([np.round(corner / WELD).astype(np.int64), np.round(normal * 64).astype(np.int64), corner_role])
    _, first, vertex = np.unique(key, axis=0, return_index=True, return_inverse=True)
    return {"positions": corner[first], "normals": normal[first], "roles": corner_role[first], "triangles": vertex.reshape(-1, 3), "turned": flipped}


def bake(gltf_path, out_path, params):
    parts = load_parts(gltf_path, params["inside_out"])
    seen = sky(parts)
    radius = 0.0
    blob = bytearray(MAGIC)
    blob += struct.pack("<H", len(parts))
    radius_at = len(blob)
    blob += struct.pack("<f", 0.0)
    total = [0, 0]
    for part in parts:
        pivot = part["pivot"]
        radius = max(radius, float(np.linalg.norm(part["positions"] + pivot, axis=1).max()))
        piece = pieces(part)
        source = seen(part["positions"] + pivot, part["normals"])
        keep = params["keep"].get(part["name"], params["default_keep"])
        role, keeps = roles(part, piece, params)
        if part["name"] in params["glow"]:
            lightbar(part, piece, role, params["glow"][part["name"]])
        mesh = thin(part, piece, role, source, keep, keeps)
        mesh["ao"] = seen(mesh["positions"] + pivot, mesh["normals"])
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
        print(f"  {part['name']:<12} source {len(part['triangles']):6}  triangles {len(mesh['triangles']):6}  vertices {len(positions):6}  turned {mesh['turned']:3}")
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
    if fast_simplification is None:
        raise SystemExit("baking needs fast-simplification: uv run --with numpy --with fast-simplification tools/bake-pad-models.py")
    for model, params in MODELS.items():
        print(model)
        bake(assets / model / f"{model}.gltf", out / model / f"{model}.pad", params)
        credit = (assets / model / "ATTRIBUTION.md").read_text().rstrip("\n")
        (out / model / "ATTRIBUTION.md").write_text(f"{credit}\n\n{CHANGES}\n")


if __name__ == "__main__":
    main(sys.argv[1:])
