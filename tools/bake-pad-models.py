#!/usr/bin/env python3
"""Bakes padscope's DualSense and Xbox glTF models into .pad wireframes.

The shell draws the controller panel on the CPU with no depth buffer, so it
needs a few thousand line segments rather than a 100k-triangle mesh. Per part
this keeps the feature edges (creases and open boundaries, as padscope's
src/model/edges.rs does), chains them into polylines, simplifies each run of
edges whose face normals agree, and stores every segment with its one or two
adjacent face normals so the renderer can drop back-facing edges.

usage: python3 -I tools/bake-pad-models.py [padscope_assets_dir] [out_dir]
       python3 -I tools/bake-pad-models.py --check <file.pad>
"""

import json
import math
import shutil
import struct
import sys
from pathlib import Path

import numpy as np

MAGIC = b"FSPAD\x00\x00\x01"
WELD = 0.05

MODELS = {
    "dualsense": {
        "crease_cos": 0.87,
        # Run splitting: consecutive edges merge only while their face normals
        # stay within this angle of the run's first edge.
        "normal_cos": math.cos(math.radians(25)),
        "dp_tol": 0.8,
        "min_component": 6.0,
    },
    "xbox": {
        "crease_cos": 0.87,
        "normal_cos": math.cos(math.radians(25)),
        "dp_tol": 0.8,
        "min_component": 6.0,
    },
}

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


def load_parts(gltf_path):
    gltf = json.loads(gltf_path.read_text())
    bin_data = (gltf_path.parent / gltf["buffers"][0]["uri"]).read_bytes()
    parts = []
    for node in gltf["nodes"]:
        if "mesh" not in node:
            continue
        positions, triangles = [], []
        offset = 0
        for prim in gltf["meshes"][node["mesh"]]["primitives"]:
            if prim.get("mode", 4) != 4:
                raise SystemExit(f"{node['name']}: only triangle lists are supported")
            pos = read_accessor(gltf, bin_data, prim["attributes"]["POSITION"]).astype(np.float64)
            if "indices" in prim:
                idx = read_accessor(gltf, bin_data, prim["indices"]).astype(np.int64)
            else:
                idx = np.arange(len(pos), dtype=np.int64)
            positions.append(pos)
            triangles.append(idx.reshape(-1, 3) + offset)
            offset += len(pos)
        parts.append({
            "name": node["name"],
            "pivot": np.array(node.get("translation", [0.0, 0.0, 0.0]), dtype=np.float64),
            "positions": np.concatenate(positions),
            "triangles": np.concatenate(triangles),
        })
    return parts


def feature_edges(positions, triangles, crease_cos):
    """Port of padscope feature_edges: returns welded points and kept edges as (u, v, n1, n2 or None)."""
    keys = np.round(positions / WELD).astype(np.int64)
    _, first, inverse = np.unique(keys, axis=0, return_index=True, return_inverse=True)
    weld = first[inverse.reshape(-1)]

    pa, pb, pc = (positions[triangles[:, i]] for i in range(3))
    cross = np.cross(pb - pa, pc - pa)
    len2 = np.einsum("ij,ij->i", cross, cross)
    good = len2 >= 1e-12
    tris = triangles[good]
    normals = cross[good] / np.sqrt(len2[good])[:, None]

    wt = weld[tris]
    u = np.concatenate([wt[:, 0], wt[:, 1], wt[:, 2]])
    v = np.concatenate([wt[:, 1], wt[:, 2], wt[:, 0]])
    face = np.tile(np.arange(len(tris)), 3)
    # Padscope visits a triangle's three edges before the next triangle, so
    # "first face" means lowest triangle index.
    order_in_tri = np.repeat(np.arange(3), len(tris))
    seq = face * 3 + order_in_tri
    keep = u != v
    u, v, face, seq = u[keep], v[keep], face[keep], seq[keep]
    lo, hi = np.minimum(u, v), np.maximum(u, v)
    order = np.lexsort((seq, hi, lo))
    lo, hi, face = lo[order], hi[order], face[order]
    starts = np.flatnonzero(np.r_[True, (lo[1:] != lo[:-1]) | (hi[1:] != hi[:-1])])
    counts = np.diff(np.r_[starts, len(lo)])

    n1 = normals[face[starts]]
    has_second = counts >= 2
    n2 = np.zeros_like(n1)
    n2[has_second] = normals[face[starts[has_second] + 1]]
    dots = np.einsum("ij,ij->i", n1, n2)
    kept = ~has_second | (dots < crease_cos)

    edges = []
    for i in np.flatnonzero(kept):
        edges.append((int(lo[starts[i]]), int(hi[starts[i]]), n1[i], n2[i] if has_second[i] else None))
    return edges


def normals_agree(a, b, cos):
    if (a[3] is None) != (b[3] is None):
        return False
    if a[3] is None:
        return float(a[2] @ b[2]) > cos
    straight = min(float(a[2] @ b[2]), float(a[3] @ b[3]))
    swapped = min(float(a[2] @ b[3]), float(a[3] @ b[2]))
    return max(straight, swapped) > cos


def drop_small_components(positions, edges, min_length):
    parent = {}

    def find(x):
        while parent.setdefault(x, x) != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x

    for u, v, _, _ in edges:
        parent[find(u)] = find(v)
    length = {}
    for u, v, _, _ in edges:
        root = find(u)
        length[root] = length.get(root, 0.0) + float(np.linalg.norm(positions[u] - positions[v]))
    return [e for e in edges if length[find(e[0])] >= min_length]


def chains(edges):
    """Splits the edge graph into polylines broken at every vertex whose degree is not 2.

    Each chain is (vertices, edge indices) with len(vertices) == len(edges) + 1.
    """
    adjacency = {}
    for i, (u, v, _, _) in enumerate(edges):
        adjacency.setdefault(u, []).append(i)
        adjacency.setdefault(v, []).append(i)
    used = [False] * len(edges)

    def walk(start, first_edge):
        verts, path = [start], []
        at, edge = start, first_edge
        while True:
            used[edge] = True
            path.append(edge)
            u, v = edges[edge][0], edges[edge][1]
            at = v if u == at else u
            verts.append(at)
            if len(adjacency[at]) != 2:
                break
            nxt = [e for e in adjacency[at] if not used[e]]
            if not nxt:
                break
            edge = nxt[0]
        return verts, path

    out = []
    for vertex, incident in adjacency.items():
        if len(incident) == 2:
            continue
        for e in incident:
            if not used[e]:
                out.append(walk(vertex, e))
    for e in range(len(edges)):
        if not used[e]:
            out.append(walk(edges[e][0], e))
    return out


def douglas_peucker(points, tol):
    keep = np.zeros(len(points), dtype=bool)
    keep[0] = keep[-1] = True
    stack = [(0, len(points) - 1)]
    while stack:
        i, j = stack.pop()
        if j <= i + 1:
            continue
        a, b = points[i], points[j]
        mid = points[i + 1:j]
        ab = b - a
        ab2 = float(ab @ ab)
        if ab2 < 1e-12:
            dist = np.linalg.norm(mid - a, axis=1)
        else:
            t = np.clip((mid - a) @ ab / ab2, 0.0, 1.0)
            dist = np.linalg.norm(mid - (a + t[:, None] * ab), axis=1)
        k = int(np.argmax(dist))
        if dist[k] > tol:
            k += i + 1
            keep[k] = True
            stack.append((i, k))
            stack.append((k, j))
    return np.flatnonzero(keep)


def simplify(positions, edges, normal_cos, dp_tol):
    """Returns segments as (u, v, n1, n2 or None) on welded vertex ids."""
    segments = []
    for verts, path in chains(edges):
        runs, start = [], 0
        for k in range(1, len(path)):
            if not normals_agree(edges[path[start]], edges[path[k]], normal_cos):
                runs.append((start, k))
                start = k
        runs.append((start, len(path)))
        for r0, r1 in runs:
            run_verts = verts[r0:r1 + 1]
            run_edges = path[r0:r1]
            pts = positions[run_verts]
            lengths = np.linalg.norm(pts[1:] - pts[:-1], axis=1)
            kept = douglas_peucker(pts, dp_tol)
            for a, b in zip(kept[:-1], kept[1:]):
                longest = run_edges[a + int(np.argmax(lengths[a:b]))]
                u, v = run_verts[a], run_verts[b]
                if u != v:
                    segments.append((u, v, edges[longest][2], edges[longest][3]))
    return segments


def quantize_normal(n):
    if n is None:
        return (0, 0, 0)
    return tuple(int(max(-127, min(127, round(c * 127)))) for c in n)


def bake(gltf_path, out_path, params):
    parts = load_parts(gltf_path)
    radius = 0.0
    blob = bytearray(MAGIC)
    blob += struct.pack("<H", len(parts))
    radius_at = len(blob)
    blob += struct.pack("<f", 0.0)
    total = 0
    for part in parts:
        positions, pivot = part["positions"], part["pivot"]
        radius = max(radius, float(np.linalg.norm(positions + pivot, axis=1).max()))
        lo, hi = positions.min(axis=0), positions.max(axis=0)
        edges = feature_edges(positions, part["triangles"], params["crease_cos"])
        edges = drop_small_components(positions, edges, params["min_component"])
        segments = simplify(positions, edges, params["normal_cos"], params["dp_tol"])

        remap, points = {}, []
        for u, v, _, _ in segments:
            for w in (u, v):
                if w not in remap:
                    remap[w] = len(points)
                    points.append(positions[w])
        if len(points) >= 65536:
            raise SystemExit(f"{part['name']}: {len(points)} points do not fit u16 indices")
        extent = hi - lo
        name = part["name"].encode("ascii")
        blob += struct.pack("<B", len(name)) + name
        blob += struct.pack("<3f", *pivot) + struct.pack("<3f", *lo) + struct.pack("<3f", *hi)
        blob += struct.pack("<I", len(points))
        for p in points:
            q = [0 if extent[i] == 0 else int(round((p[i] - lo[i]) / extent[i] * 65534)) - 32767 for i in range(3)]
            blob += struct.pack("<3h", *q)
        blob += struct.pack("<I", len(segments))
        for u, v, n1, n2 in segments:
            blob += struct.pack("<HH3b3b", remap[u], remap[v], *quantize_normal(n1), *quantize_normal(n2))
        total += len(segments)
        print(f"  {part['name']:<12} edges {len(edges):6}  segments {len(segments):5}  points {len(points):5}")
    struct.pack_into("<f", blob, radius_at, radius)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(bytes(blob))
    print(f"  total segments {total}, radius {radius:.1f}, {len(blob)} bytes -> {out_path}")


def decode(data):
    if data[:8] != MAGIC:
        raise ValueError("bad magic")
    at = 8
    (part_count,) = struct.unpack_from("<H", data, at)
    (radius,) = struct.unpack_from("<f", data, at + 2)
    at += 6
    parts = []
    for _ in range(part_count):
        name_len = data[at]
        name = data[at + 1:at + 1 + name_len].decode("ascii")
        at += 1 + name_len
        pivot = struct.unpack_from("<3f", data, at)
        lo = struct.unpack_from("<3f", data, at + 12)
        hi = struct.unpack_from("<3f", data, at + 24)
        (point_count,) = struct.unpack_from("<I", data, at + 36)
        at += 40
        q = np.frombuffer(data, dtype="<i2", count=point_count * 3, offset=at).reshape(-1, 3).astype(np.float64)
        at += point_count * 6
        lo_a, hi_a = np.array(lo), np.array(hi)
        points = lo_a + (q + 32767) / 65534 * (hi_a - lo_a)
        (segment_count,) = struct.unpack_from("<I", data, at)
        at += 4
        seg = np.frombuffer(data, dtype=np.dtype([("a", "<u2"), ("b", "<u2"), ("n1", "i1", 3), ("n2", "i1", 3)]),
                            count=segment_count, offset=at)
        at += segment_count * 10
        parts.append({"name": name, "pivot": np.array(pivot), "min": lo_a, "max": hi_a, "points": points, "segments": seg})
    if at != len(data):
        raise ValueError(f"{len(data) - at} trailing bytes")
    return radius, parts


def check(path):
    radius, parts = decode(Path(path).read_bytes())
    print(f"{path}: radius {radius:.1f}, {len(parts)} parts")
    total = 0
    for part in parts:
        n = len(part["points"])
        seg = part["segments"]
        assert (seg["a"] < n).all() and (seg["b"] < n).all(), f"{part['name']}: index out of range"
        assert (seg["a"] != seg["b"]).all(), f"{part['name']}: zero-length segment"
        total += len(seg)
        print(f"  {part['name']:<12} points {n:5}  segments {len(seg):5}")
    print(f"  total segments {total}")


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
        shutil.copyfile(assets / model / "ATTRIBUTION.md", out / model / "ATTRIBUTION.md")


if __name__ == "__main__":
    main(sys.argv[1:])
