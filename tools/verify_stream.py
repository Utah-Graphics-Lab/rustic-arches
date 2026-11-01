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
"""

import json
import re
import struct
import sys
import zlib

HELLO, STATS, FRAME, DONE = 1, 2, 3, 4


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
        for level, key in (("L3", "l3"), ("L2", "l2"), ("L1d", "l1d")):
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
        for key in ("l1d", "l2", "l3"):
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
    for name, key in (("L3$", "l3"), ("L2$", "l2"), ("L1d$", "l1d")):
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
        for key in ("l2", "l3"):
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

    print(f"{len(stats)} intervals, {len(frames)} frames, {c.checks} checks")
    for f in c.failures[:40]:
        print("  FAIL", f)
    if len(c.failures) > 40:
        print(f"  ... and {len(c.failures) - 40} more")
    print("OK" if not c.failures else f"{len(c.failures)} FAILED")
    return 1 if c.failures else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
