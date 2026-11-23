"""Cross-check a RusticArches recording against Arches' own console output for the same run.

Usage:
    RusticArches --record run.arches
    arches-v2 --print-intervals=1 [params...] > run.log
    python tools/verify_stream.py run.arches run.log out.png

Checks:
  1. Every per-interval console report matches the rates derived from the streamed counters
     (same formulas as src/model.rs).
  2. The streamed intervals sum to Arches' end-of-run totals.
  3. The last streamed framebuffer is pixel-identical to out.png.
  4. BVH data (when HELLO has has_bvh): the topology is a consistent tree, one BVH_STATS follows each
     STATS, per-node counters sum to the RT core totals, every pixel gets one query cost record, and
     the sampled traces agree with their pixels' records.
"""

import json
import re
import struct
import sys
import zlib

HELLO, STATS, FRAME, DONE = 1, 2, 3, 4
BVH, BVH_STATS, MESH = 6, 7, 8  # 5 is RusticArches' bookmarks


def read_stream(path):
    data = open(path, "rb").read()
    messages, i = [], 0
    while i < len(data):
        (length,) = struct.unpack_from("<I", data, i)
        messages.append((data[i + 4], data[i + 5 : i + 4 + length]))
        i += 4 + length
    return messages


def parse_intervals(log):
    """Per-interval console reports, keyed by cycle."""
    reports = {}
    for block in re.split(r"\n(?=Cycle: )", log)[1:]:
        cycle = int(re.match(r"Cycle: (\d+)", block).group(1))
        r = {}
        if m := re.search(r"DRAM Read:\s+([\d.]+) GB/s\s+\(([\d.]+)%\)", block):
            r["dram_gbps"], r["dram_util"] = float(m[1]), float(m[2])
        for level in ("L3", "L2", "L1d"):
            if m := re.search(rf"{level}\$ Read:\s+([\d.]+) B/clk \(([\d.]+)%\)", block):
                r[f"{level}_bpc"], r[f"{level}_util"] = float(m[1]), float(m[2])
            if m := re.search(rf"{level}\$ Hit/Half/Miss: ([\d.]+)%/([\d.]+)%/([\d.]+)%", block):
                r[f"{level}_hit"], r[f"{level}_half"], r[f"{level}_miss"] = map(float, m.groups())
            if m := re.search(rf"{level}\$ Stalls: ([\d.]+)%", block):
                r[f"{level}_stall"] = float(m[1])
        if m := re.search(r"MRays/s: ([\d.]+)", block):
            r["mrays"] = float(m[1])
        if m := re.search(r"Threads Launched: (\d+)", block):
            r["threads"] = int(m[1])
        reports[cycle] = r
    return reports


def section(log, name):
    m = re.search(rf"\n-+{re.escape(name)}-+\n(.*?)(?=\n-{{10}})", log, re.S)
    return m.group(1) if m else ""


def counter(text, label):
    m = re.search(rf"^{re.escape(label)}: (\d+)", text, re.M)
    return int(m.group(1)) if m else None


def decode_png(path):
    """Minimal decoder for the 8-bit RGBA, non-interlaced PNGs stb_image_write produces."""
    data = open(path, "rb").read()
    i, idat, width, height = 8, b"", 0, 0
    while i < len(data):
        (length,) = struct.unpack_from(">I", data, i)
        kind, body = data[i + 4 : i + 8], data[i + 8 : i + 8 + length]
        if kind == b"IHDR":
            width, height, depth, color = struct.unpack_from(">IIBB", body)
            assert (depth, color) == (8, 6), "expected 8-bit RGBA"
        elif kind == b"IDAT":
            idat += body
        i += 12 + length
    raw, bpp, stride = zlib.decompress(idat), 4, width * 4
    rows, prev = [], bytearray(stride)
    for y in range(height):
        f, line = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1 : (y + 1) * (stride + 1)])
        for x in range(stride):
            a = line[x - bpp] if x >= bpp else 0
            b, c = prev[x], (prev[x - bpp] if x >= bpp else 0)
            if f == 1:
                line[x] = (line[x] + a) & 255
            elif f == 2:
                line[x] = (line[x] + b) & 255
            elif f == 3:
                line[x] = (line[x] + (a + b) // 2) & 255
            elif f == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(bytes(line))
        prev = line
    return width, height, rows


def parse_bvh(p):
    """BVH payload, layout in Arches' units/trax/bvh-probe.hpp."""
    version, width, internal, leaves, stride = struct.unpack_from("<5I", p)
    i, nodes = 20, []
    for _ in range(internal + leaves):
        parent, *box = struct.unpack_from("<I6f", p, i)
        area, first_tri, tri_count, child_count = struct.unpack_from("<fIBB", p, i + 28)
        i += 38
        children = list(struct.unpack_from(f"<{child_count}I", p, i))
        i += 4 * child_count
        nodes.append({"parent": parent, "box": box, "area": area, "tris": tri_count, "children": children})
    assert i == len(p), "trailing bytes in BVH"
    return {"version": version, "width": width, "internal": internal, "leaves": leaves, "stride": stride, "nodes": nodes}


def parse_bvh_stats(p):
    (cycle, n), i = struct.unpack_from("<QI", p), 12
    nodes = {}
    for _ in range(n):
        id_, *counts = struct.unpack_from("<8I", p, i)
        nodes[id_] = counts  # visits, wasted, tri_tests, served memory/L1/L2/L3
        i += 32
    (n,), i = struct.unpack_from("<I", p, i), i + 4
    rays = [struct.unpack_from("<IIHH", p, i + 12 * k) for k in range(n)]
    i += 12 * n
    (n,), i = struct.unpack_from("<I", p, i), i + 4
    traces = []
    for _ in range(n):
        pixel, hit_leaf, length = struct.unpack_from("<3I", p, i)
        traces.append((pixel, hit_leaf, list(struct.unpack_from(f"<{length}I", p, i + 12))))
        i += 12 + 4 * length
    assert i == len(p), "trailing bytes in BVH_STATS"
    return {"cycle": cycle, "nodes": nodes, "rays": rays, "traces": traces}


def parse_mesh(p):
    """MESH payload: camera basis, vertex bounds, triangles in leaf order with u16-quantized vertices."""
    version, *f = struct.unpack_from("<I18f", p)
    (count,) = struct.unpack_from("<I", p, 76)
    lo, hi = f[12:15], f[15:18]
    q = struct.unpack_from(f"<{count * 9}H", p, 80)
    assert 80 + 18 * count == len(p), "trailing bytes in MESH"
    scale = [(hi[k] - lo[k]) / 65535.0 for k in range(3)]
    tris = [[[lo[k] + q[t * 9 + v * 3 + k] * scale[k] for k in range(3)] for v in range(3)] for t in range(count)]
    return {"version": version, "position": f[0:3], "x": f[3:6], "y": f[6:9], "z": f[9:12], "lo": lo, "hi": hi,
            "scale": scale, "tris": tris}


def ray_hits(o, d, tri, eps=1e-3):
    """Moller-Trumbore with a little slack in barycentrics, for quantized vertices."""
    sub = lambda a, b: [a[k] - b[k] for k in range(3)]
    cross = lambda a, b: [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
    dot = lambda a, b: sum(a[k] * b[k] for k in range(3))
    e1, e2 = sub(tri[1], tri[0]), sub(tri[2], tri[0])
    pv = cross(d, e2)
    det = dot(e1, pv)
    if abs(det) < 1e-12:
        return False
    tv = sub(o, tri[0])
    u = dot(tv, pv) / det
    qv = cross(tv, e1)
    v = dot(d, qv) / det
    return u >= -eps and v >= -eps and u + v <= 1 + eps and dot(e2, qv) / det > 0


def check_mesh(c, messages, bvh, intervals, w, h):
    mesh = next((parse_mesh(p) for t, p in messages if t == MESH), None)
    c.equal("MESH message present", mesh is not None, True)
    if mesh is None:
        return
    types = [t for t, _ in messages]
    c.equal("MESH right after BVH", types.index(MESH), types.index(BVH) + 1)
    nodes, internal = bvh["nodes"], bvh["internal"]
    c.equal("MESH triangles = leaves' triangles", len(mesh["tris"]), sum(n["tris"] for n in nodes[internal:]))
    # leaf l's triangles follow leaf l-1's; leaf boxes are conservative, so vertices lie inside up to one
    # vertex quantization step
    first, outside = [], 0
    at = 0
    for n in nodes[internal:]:
        first.append(at)
        for tri in mesh["tris"][at:at + n["tris"]]:
            outside += any(not (n["box"][k] - 2 * mesh["scale"][k] <= v[k] <= n["box"][k + 3] + 2 * mesh["scale"][k]) for v in tri for k in range(3))
        at += n["tris"]
    c.equal("MESH triangles outside their leaf's box", outside, 0)
    # the camera: each traced hit's ray, rebuilt from the pixel, goes through a triangle of its hit leaf
    missed = hits = 0
    for b in intervals:
        for pixel, hit_leaf, _ in b["traces"]:
            if hit_leaf == 0xFFFFFFFF:
                continue
            hits += 1
            u, v = (pixel % w + 0.5) / w - 0.5, (pixel // w + 0.5) / h - 0.5
            d = [mesh["x"][k] * u + mesh["y"][k] * v - mesh["z"][k] for k in range(3)]
            l = hit_leaf - internal
            tris = mesh["tris"][first[l]:first[l] + nodes[hit_leaf]["tris"]]
            missed += not any(ray_hits(mesh["position"], d, t) for t in tris)
    c.equal("traced hits whose ray misses its hit leaf's triangles", missed, 0)
    print(f"MESH: {len(mesh['tris'])} triangles, camera at {[round(x, 3) for x in mesh['position']]}, {hits} traced hits checked")


def check_bvh(c, messages, hello, stats):
    bvh = next((parse_bvh(p) for t, p in messages if t == BVH), None)
    c.equal("BVH message present", bvh is not None, True)
    if bvh is None:
        return
    nodes, internal = bvh["nodes"], bvh["internal"]
    c.equal("BVH root has no parent", nodes[0]["parent"], 0xFFFFFFFF)
    c.equal("BVH nodes without a parent", sum(1 for n in nodes[1:] if n["parent"] == 0xFFFFFFFF), 0)
    bad_links = bad_boxes = 0
    for id_, n in enumerate(nodes):
        for ch in n["children"]:
            bad_links += nodes[ch]["parent"] != id_
            # a child box is quantized against its parent's exact box, so it may poke out of the parent's own
            # (grandparent-quantized) box by one quantization step: a power of two of at most extent / 127.5
            cb, pb = nodes[ch]["box"], n["box"]
            slack = [max(pb[k + 3] - pb[k], 1e-6) / 127.5 for k in range(3)]
            bad_boxes += any(cb[k] < pb[k] - slack[k] or cb[k + 3] > pb[k + 3] + slack[k] for k in range(3))
        if id_ < internal:
            bad_links += len(n["children"]) == 0 or len(n["children"]) > bvh["width"]
    c.equal("BVH parent/child links inconsistent", bad_links, 0)
    c.equal("BVH child boxes outside their parent", bad_boxes, 0)
    c.equal("BVH leaves with no triangles", sum(1 for n in nodes[internal:] if n["tris"] == 0), 0)

    # one BVH_STATS right after each STATS
    order = [t for t, _ in messages if t in (STATS, BVH_STATS)]
    c.equal("BVH_STATS follows every STATS", order, [STATS, BVH_STATS] * len(stats))
    intervals = [parse_bvh_stats(p) for t, p in messages if t == BVH_STATS]
    for s, b in zip(stats, intervals):
        c.equal(f"cycle {s['cycle']} BVH_STATS cycle", b["cycle"], s["cycle"])

    def node_total(field, ids):
        return sum(b["nodes"][i][field] for b in intervals for i in b["nodes"] if i in ids)

    inner, leaf = range(0, internal), range(internal, len(nodes))
    # visits are counted when the fetch is issued, the RT core logs when intersection retires, so only totals match
    c.equal("total internal node visits = RT nodes", node_total(0, inner), sum(s["rtc"]["nodes"] for s in stats))
    c.equal("total leaf visits = RT strips", node_total(0, leaf), sum(s["rtc"]["strips"] for s in stats))
    c.equal("total triangle tests = RT tris", node_total(2, leaf), sum(s["rtc"]["tris"] for s in stats))
    c.equal("triangle tests on internal nodes", node_total(2, inner), 0)
    wasted_over = sum(1 for i in range(len(nodes)) if sum(b["nodes"].get(i, [0, 0])[1] for b in intervals) > sum(b["nodes"].get(i, [0])[0] for b in intervals))
    c.equal("nodes with more wasted visits than visits", wasted_over, 0)
    # each fetch is split into 32 B sectors and each sector is served by exactly one level: internal nodes are
    # 64 B (2 sectors), leaf blocks a fixed whole number of sectors
    served_inner = sum(sum(b["nodes"][i][3:7]) for b in intervals for i in b["nodes"] if i < internal)
    served_leaf = sum(sum(b["nodes"][i][3:7]) for b in intervals for i in b["nodes"] if i >= internal)
    c.equal("internal node sectors served = 2 x visits", served_inner, 2 * node_total(0, inner))
    leaf_visits = node_total(0, leaf)
    c.equal("leaf sectors served = whole sectors per visit", leaf_visits and served_leaf % leaf_visits, 0)

    # per-pixel query cost: every pixel exactly once, and the counts add up to the node visits
    rays = [r for b in intervals for r in b["rays"]]
    w, h = hello["framebuffer_width"], hello["framebuffer_height"]
    c.equal("ray records", len(rays), w * h)
    c.equal("distinct pixels in ray records", len({r[0] for r in rays}), w * h)
    c.equal("ray records' internal visits = node visits", sum(r[2] for r in rays), node_total(0, inner))
    c.equal("ray records' leaf visits = leaf visits", sum(r[3] for r in rays), node_total(0, leaf))
    c.equal("hit records whose leaf is not a leaf", sum(1 for r in rays if r[1] != 0xFFFFFFFF and r[1] < internal), 0)

    # sampled traces agree with their pixel's record
    by_pixel = {r[0]: r for r in rays}
    traces = [t for b in intervals for t in b["traces"]]
    stride = bvh["stride"]
    c.equal("trace count", len(traces), ((w + stride - 1) // stride) * ((h + stride - 1) // stride))
    mismatched = 0
    for pixel, hit_leaf, ids in traces:
        r = by_pixel.get(pixel)
        leaves = sum(1 for i in ids if i >= internal)
        mismatched += r is None or r[1] != hit_leaf or r[3] != leaves or r[2] != len(ids) - leaves
        mismatched += hit_leaf != 0xFFFFFFFF and hit_leaf not in ids
        mismatched += pixel % w % stride != 0 or pixel // w % stride != 0
    c.equal("traces disagreeing with their ray record", mismatched, 0)
    check_mesh(c, messages, bvh, intervals, w, h)
    print(f"BVH: {internal} internal nodes, {bvh['leaves']} leaves, {len(rays)} rays, {len(traces)} traces, "
          f"{sum(1 for r in rays if r[1] != 0xFFFFFFFF)} hits")


class Checker:
    def __init__(self):
        self.failures, self.checks = [], 0

    def close(self, what, got, want, tol):
        self.checks += 1
        if abs(got - want) > tol:
            self.failures.append(f"{what}: stream {got:.4g} vs Arches {want:.4g}")

    def equal(self, what, got, want):
        self.checks += 1
        if got != want:
            self.failures.append(f"{what}: stream {got} vs Arches {want}")


def pct(a, b):
    return 100.0 * a / b if b else None


def main(stream_path, log_path, png_path=None):
    messages = read_stream(stream_path)
    log = open(log_path, encoding="utf-8", errors="replace").read().replace("\r", "")
    hello = next(json.loads(p) for t, p in messages if t == HELLO)
    stats = [json.loads(p) for t, p in messages if t == STATS]
    frames = [p for t, p in messages if t == FRAME]
    done = next((json.loads(p) for t, p in messages if t == DONE), None)
    clock = hello["core_clock_hz"]
    c = Checker()
    # cache levels the stream carries (builds without an L3 leave it out)
    levels = [(level, key) for level, key in (("L3", "l3"), ("L2", "l2"), ("L1d", "l1d")) if stats and key in stats[0]]
    keys = [key for _, key in levels]

    # 1. per-interval rates vs the console report for the same cycle
    reports = parse_intervals(log)
    # the final partial interval is streamed but has no console report
    full = [s for s in stats if s["cycles"] == hello["logging_interval"]]
    c.equal("interval count", len(full), len(reports))
    for s in full:
        r = reports.get(s["cycle"])
        if r is None:
            c.equal(f"console report for cycle {s['cycle']}", "missing", "present")
            continue
        cycles, at = s["cycles"], f"cycle {s['cycle']}"
        c.equal(f"{at} threads launched", s["threads_launched"], r["threads"])
        # console prints %.1f / %.2f, so allow half a unit in the last place plus float slop
        c.close(f"{at} DRAM GB/s", s["dram"]["bytes_read"] / (cycles / clock) / 1e9, r["dram_gbps"], 0.051)
        c.close(f"{at} DRAM util", pct(s["dram"]["bytes_read"] / cycles, hello["dram"]["peak_bytes_per_cycle"]), r["dram_util"], 0.0051)
        for level, key in levels:
            log_ = s[key]
            c.close(f"{at} {level} B/clk", log_["bytes_read"] / cycles, r[f"{level}_bpc"], 0.051)
            c.close(f"{at} {level} util", pct(log_["bytes_read"] / cycles, hello[key]["peak_bytes_per_cycle"]), r[f"{level}_util"], 0.0051)
            cfg = hello[key]
            banks = max(cfg["units"], 1) * max(cfg["slices"], 1) * max(cfg["banks"], 1)
            c.close(f"{at} {level} MSHR stall%", pct(log_["mshr_stalls"], banks * cycles), r[f"{level}_stall"], 0.0051)
            total = log_["hits"] + log_["half_misses"] + log_["misses"]
            if total and f"{level}_hit" in r:
                c.close(f"{at} {level} hit%", pct(log_["hits"], total), r[f"{level}_hit"], 0.051)
                c.close(f"{at} {level} half%", pct(log_["half_misses"], total), r[f"{level}_half"], 0.051)
        if hello["has_rt_core"] and "mrays" in r:
            c.close(f"{at} MRays/s", s["rtc"]["rays"] / (cycles / clock) / 1e6, r["mrays"], 0.51)

    # 1b. per-unit counters sum to the chip-wide counters of the same interval
    for s in stats:
        units, at = s.get("units"), f"cycle {s['cycle']}"
        if not units:
            continue
        for key in keys:
            for field in ("hits", "half_misses", "misses", "mshr_stalls", "bytes_read"):
                c.equal(f"{at} per-unit {key} {field}", sum(units[key][field]), s[key][field])
        for field in ("bytes_read", "loads", "stores"):
            c.equal(f"{at} per-unit dram {field}", sum(units["dram"][field]), s["dram"][field])
        if hello["has_rt_core"]:
            c.equal(f"{at} per-unit rays", sum(units["rtc"]["rays"]), s["rtc"]["rays"])
        c.equal(f"{at} per-TP issued", sum(s["tp"]["issued_per_tp"]), sum(s["tp"]["issued"]))
        c.equal(f"{at} TP count", len(s["tp"]["issued_per_tp"]), hello["num_tms"] * hello["num_tps"])

    # 2. streamed intervals sum to the end-of-run totals
    def total(path):
        v = 0
        for s in stats:
            node = s
            for k in path:
                node = node[k]
            v += node
        return v

    dram = section(log, "DRAM")
    for field, label in (("loads", "Loads"), ("stores", "Stores"), ("unique_rows", "Unique Rows")):
        c.equal(f"total DRAM {label}", total(["dram", field]), counter(dram, label))
    for level, key in levels:
        name = f"{level}$"
        text = section(log, name)
        for field, label in (("hits", "Hits"), ("half_misses", "Half Misses"), ("misses", "Misses"), ("mshr_stalls", "MSHR Stalls")):
            c.equal(f"total {name} {label}", total([key, field]), counter(text, label))
    if hello["has_rt_core"]:
        # RT core totals are printed as per-core averages; there is one RT core per TM
        rt = section(log, "RT Core")
        for field, label in (("rays", "Rays"), ("nodes", "Nodes"), ("tris", "Tris")):
            c.equal(f"total RT {label} (per core)", total(["rtc", field]) // hello["num_tms"], counter(rt, label))

    # TP totals are printed as per-TP averages (integer division by the TP count)
    num_tps = hello["num_tms"] * hello["num_tps"]
    tp_text = section(log, "TP")
    names = hello["instr_types"]
    for block, field in (("Issue Cycles", "issued"), ("Data Stall Cycles", "data_stalls"), ("Pipeline Stall Cycles", "resource_stalls")):
        m = re.search(rf"^{block}: \d+.*?\n((?:\t.*\n?)*)", tp_text, re.M)
        for line in (m.group(1).splitlines() if m else []):
            name, value = re.match(r"\t(\S+): (\d+)", line).groups()
            summed = sum(s["tp"][field][names.index(name)] for s in stats)
            c.equal(f"total TP {block} {name} (per TP)", summed // num_tps, int(value))

    # 2b. L1d$ requests by source and write traffic (streams that carry them). Over the whole run every request
    # an L1d$ accepted is a cached access (hit, half miss or miss) or an uncached one; misses are counted a few
    # cycles after the request is accepted, so this only holds for the totals, not per interval.
    units = [s["units"] for s in stats if s.get("units")]
    if units and "load_requests" in units[0]["l1d"]:
        def unit_total(key, field):
            return sum(sum(u[key][field]) for u in units)

        accepted = sum(unit_total("l1d", f) for f in ("load_requests", "store_requests", "texture_requests", "rt_requests"))
        cached = sum(unit_total("l1d", f) for f in ("hits", "half_misses", "misses"))
        c.equal("total L1d$ requests by source = accesses + uncached", accepted, cached + total(["l1d", "uncached_requests"]))
        # stores bypass the caches, so each level passes on the same bytes, and DRAM writes them
        written = unit_total("l1d", "bytes_written")
        for key in (k for k in keys if k != "l1d"):
            c.equal(f"total {key} bytes written = L1d$ bytes written", unit_total(key, "bytes_written"), written)
        c.equal("total DRAM bytes written = L1d$ bytes written", total(["dram", "bytes_written"]), written)

    if done:
        c.equal("DONE cycles", done["cycles"], int(re.search(r"^Cycles: (\d+)", log, re.M).group(1)))

    # 3. final framebuffer vs out.png
    if png_path and frames:
        cycle, w, h = struct.unpack_from("<QII", frames[-1])
        pixels = frames[-1][16:]
        pw, ph, rows = decode_png(png_path)
        c.equal("frame size", (w, h), (pw, ph))
        # out.png is written flipped (stbi_flip_vertically_on_write), the stream is not
        streamed = [pixels[y * w * 4 : (y + 1) * w * 4] for y in range(h)][::-1]
        diff = sum(1 for a, b in zip(streamed, rows) if a != b)
        c.equal("final frame rows differing from out.png", diff, 0)

    # 4. BVH treemap data
    if hello.get("has_bvh"):
        check_bvh(c, messages, hello, stats)

    print(f"{len(stats)} intervals, {len(frames)} frames, {c.checks} checks")
    for f in c.failures[:40]:
        print("  FAIL", f)
    if len(c.failures) > 40:
        print(f"  ... and {len(c.failures) - 40} more")
    print("OK" if not c.failures else f"{len(c.failures)} FAILED")
    return 1 if c.failures else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
