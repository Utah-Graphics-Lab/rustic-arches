//! File ▸ Export: the time series of a run, the per-unit data of the intervals on view, or the BVH data
//! the treemap shows, as CSV or JSON.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::bvh::{self, BvhRun, NONE};
use crate::model::{Run, Series};
use crate::selection::Selection;
use crate::units::{self, Kind, Metric, Sample};

/// JSON when the file name ends in `.json`, CSV otherwise.
pub fn is_json(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))
}

/// Every chart's series, one row per logging interval.
pub fn time_series(run: &Run, json: bool) -> String {
    let columns = series(run);
    // series skip intervals where they are undefined (e.g. a hit rate with no accesses), so join on cycle
    let mut rows: BTreeMap<u64, Vec<Option<f64>>> = BTreeMap::new();
    for (c, (_, series)) in columns.iter().enumerate() {
        for point in &series.0 {
            rows.entry(point.x as u64).or_insert_with(|| vec![None; columns.len()])[c] = Some(point.y);
        }
    }

    if json {
        let intervals: Vec<Value> = rows
            .iter()
            .map(|(cycle, values)| {
                let mut row = Map::new();
                row.insert("cycle".into(), json!(cycle));
                for ((name, _), value) in columns.iter().zip(values) {
                    row.insert((*name).into(), json!(value));
                }
                Value::Object(row)
            })
            .collect();
        let doc = json!({ "run": run_info(run), "bookmarks": run.bookmarks, "intervals": intervals });
        return serde_json::to_string_pretty(&doc).expect("JSON");
    }

    let mut out = String::from("cycle");
    for (name, _) in &columns {
        out += ",";
        out += name;
    }
    out += "\n";
    for (cycle, values) in rows {
        write!(out, "{cycle}").unwrap();
        for value in values {
            out += ",";
            if let Some(v) = value {
                write!(out, "{v}").unwrap();
            }
        }
        out += "\n";
    }
    out
}

/// Column names and the series behind them, in chart order.
fn series(run: &Run) -> Vec<(&'static str, &Series)> {
    // the per-level series are indexed like CACHE_LEVELS: L1d, L2, L3
    let mut columns = vec![
        ("bandwidth_util_dram_pct", &run.bandwidth_util[0]),
        ("bandwidth_util_l3_pct", &run.bandwidth_util[1]),
        ("bandwidth_util_l2_pct", &run.bandwidth_util[2]),
        ("bandwidth_util_l1d_pct", &run.bandwidth_util[3]),
        ("dram_read_gbps", &run.dram_gbps),
        ("hit_rate_l1d_pct", &run.hit_rate[0]),
        ("hit_rate_l2_pct", &run.hit_rate[1]),
        ("hit_rate_l3_pct", &run.hit_rate[2]),
        ("half_miss_rate_l1d_pct", &run.half_miss_rate[0]),
        ("half_miss_rate_l2_pct", &run.half_miss_rate[1]),
        ("half_miss_rate_l3_pct", &run.half_miss_rate[2]),
        ("mshr_stall_l1d_pct", &run.mshr_stall_rate[0]),
        ("mshr_stall_l2_pct", &run.mshr_stall_rate[1]),
        ("mshr_stall_l3_pct", &run.mshr_stall_rate[2]),
        ("ipc", &run.ipc),
    ];
    if run.hello.has_rt_core != 0 {
        columns.push(("mrays_per_s", &run.mrays_per_s));
    }
    columns.push(("sim_rate_khz", &run.sim_rate_khz));
    columns.push(("threads_launched_pct", &run.progress));
    columns
}

fn run_info(run: &Run) -> Value {
    let h = &run.hello;
    json!({
        "arch": h.arch,
        "scene": h.scene,
        "framebuffer": [h.framebuffer_width, h.framebuffer_height],
        "tms": h.num_tms,
        "tps_per_tm": h.num_tps,
        "partitions": h.num_partitions,
        "core_clock_hz": h.core_clock_hz,
        "logging_interval": h.logging_interval,
    })
}

/// One value of one unit.
struct Cell {
    /// The heatmap metric or raw counter.
    name: String,
    measure: &'static str,
    index: usize,
    unit: String,
    value: Option<f64>,
}

/// The heatmap metrics and raw counters of every unit, over the interval or range on view
/// (or the whole run). `None` before the first interval.
pub fn units(run: &Run, selection: &mut Selection, json: bool) -> Option<String> {
    let history = &run.units;
    selection.update(history);
    let sample = selection.sample(history)?;
    let (start, end) = selection.cycles(history).unwrap_or((0, run.cycle()));
    let hello = &run.hello;

    let mut metrics = Vec::new();
    for metric in Metric::ALL.into_iter().filter(|m| m.available(hello)) {
        let kind = metric.kind();
        for (index, value) in metric.values(&sample, hello).into_iter().enumerate() {
            let unit = units::unit_name(kind, hello, index);
            metrics.push(Cell { name: metric.label().to_owned(), measure: metric.unit(), index, unit, value: value.map(f64::from) });
        }
    }
    let counters = counters(run, &sample);

    if json {
        let issued: Map<String, Value> = hello.instr_types.iter().zip(&sample.chip.issued).map(|(t, &n)| (t.clone(), json!(n))).collect();
        let doc = json!({
            "run": run_info(run),
            "cycle_start": start,
            "cycle_end": end,
            "cycles": sample.cycles,
            "metrics": nest(&metrics),
            "counters": nest(&counters),
            "chip": {
                "issued": issued,
                "texture_loads": sample.chip.texture_loads,
                "dram_bytes_written": sample.chip.dram_bytes_written,
            },
        });
        return Some(serde_json::to_string_pretty(&doc).expect("JSON"));
    }

    let mut out = String::from("cycle_start,cycle_end,section,name,measure,unit_index,unit,value\n");
    for (section, cells) in [("metric", &metrics), ("counter", &counters)] {
        for c in cells {
            let value = c.value.map_or_else(String::new, |v| v.to_string());
            writeln!(out, "{start},{end},{section},{},{},{},{},{value}", csv(&c.name), csv(c.measure), c.index, csv(&c.unit)).unwrap();
        }
    }
    Some(out)
}

/// Columns of the BVH node table.
const NODE_COLUMNS: &str = "id,parent,depth,leaf,children,triangles,triangle_area,surface_area,min_x,min_y,min_z,max_x,max_y,max_z,visits,wasted,tri_tests,subtree_tri_tests,sectors_dram,sectors_l1d,sectors_l2,sectors_l3";

/// Every BVH node with its counters summed the way the treemap sums them: from the start of the frame to
/// the end of the interval on view (the whole run when following), or over just the range picked. JSON also
/// holds the cost of each pixel whose ray finished by then and the node-visit sequence of each traced one.
/// `None` for a run without BVH data.
pub fn bvh(run: &Run, selection: &mut Selection, json: bool) -> Option<String> {
    let bvh = run.bvh.as_ref()?;
    selection.update(&run.units);
    let span = selection.cycles(&run.units);
    let (agg, start, end) = match (selection.range(), span) {
        (Some(_), Some((start, end))) => (bvh.sum(Some((start, end))), start, end),
        (_, Some((_, end))) => (bvh.sum_first(bvh.intervals_until(end)), 0, end),
        // the whole run: the last BVH interval may end after the last STATS one
        (_, None) => (bvh.sum_first(bvh.intervals.len()), 0, bvh.intervals.last().map_or(run.cycle(), |i| i.0.max(run.cycle()))),
    };
    let topology = &bvh.topology;

    let nodes = (0..topology.len() as u32).map(|id| {
        let n = &topology.nodes[id as usize];
        let c = &agg.nodes[id as usize];
        let [dram, l1d, l2, l3] = c.served;
        (id, n, c, agg.subtree_tri_tests[id as usize], [dram, l1d, l2, l3])
    });

    if !json {
        let mut out = String::from(NODE_COLUMNS);
        out += "
";
        for (id, n, c, subtree_tests, served) in nodes {
            let parent = if n.parent == NONE { String::new() } else { n.parent.to_string() };
            let [x0, y0, z0, x1, y1, z1] = n.bounds;
            writeln!(
                out,
                "{id},{parent},{},{},{},{},{},{},{x0},{y0},{z0},{x1},{y1},{z1},{},{},{},{subtree_tests},{},{},{},{}",
                n.depth,
                u8::from(topology.is_leaf(id)),
                topology.children(id).len(),
                n.subtree_tris,
                n.subtree_area,
                topology.surface_area(id),
                c.visits,
                c.wasted,
                c.tri_tests,
                served[0],
                served[1],
                served[2],
                served[3],
            )
            .unwrap();
        }
        return Some(out);
    }

    let nodes: Vec<Value> = nodes
        .map(|(id, n, c, subtree_tests, served)| {
            json!({
                "id": id,
                "parent": (n.parent != NONE).then_some(n.parent),
                "depth": n.depth,
                "leaf": topology.is_leaf(id),
                "children": topology.children(id),
                "triangles": n.subtree_tris,
                "triangle_area": n.subtree_area,
                "surface_area": topology.surface_area(id),
                "bounds": { "min": &n.bounds[..3], "max": &n.bounds[3..] },
                "visits": c.visits,
                "wasted": c.wasted,
                "tri_tests": c.tri_tests,
                "subtree_tri_tests": subtree_tests,
                "sectors": bvh::SERVED_LABELS.iter().zip(served).map(|(l, s)| ((*l).to_owned(), json!(s))).collect::<Map<_, _>>(),
            })
        })
        .collect();
    let leaf = |id: u32| (id != NONE).then_some(id);
    let pixels: Vec<Value> = finished(bvh, end)
        .map(|(pixel, cost)| {
            let (x, y) = bvh.pixel_xy(pixel);
            json!({ "pixel": pixel, "x": x, "y": y, "hit": cost.hit, "nodes": cost.nodes, "leaves": cost.leaves, "cycle": cost.cycle })
        })
        .collect();
    let mut traced: Vec<_> = bvh.traces.values().filter(|t| finished_by(bvh, t.pixel, end)).collect();
    traced.sort_by_key(|t| t.pixel);
    let traces: Vec<Value> = traced
        .into_iter()
        .map(|t| {
            let (x, y) = bvh.pixel_xy(t.pixel);
            json!({ "pixel": t.pixel, "x": x, "y": y, "hit_leaf": leaf(t.hit_leaf), "visits": t.visits })
        })
        .collect();
    let doc = json!({
        "run": run_info(run),
        "cycle_start": start,
        "cycle_end": end,
        "tree": {
            "width": topology.width,
            "internal_nodes": topology.internal,
            "leaves": topology.leaves(),
            "max_depth": topology.max_depth,
            "trace_stride": topology.trace_stride,
        },
        "nodes": nodes,
        "pixels_note": "y counts up from the bottom row, as Arches generates rays",
        "pixels": pixels,
        "traces": traces,
    });
    // compact: a quarter of a million nodes would take several times the space pretty-printed
    Some(serde_json::to_string(&doc).expect("JSON"))
}

/// Pixels whose ray finished by `end`, in pixel order.
fn finished(bvh: &BvhRun, end: u64) -> impl Iterator<Item = (u32, bvh::PixelCost)> + '_ {
    bvh.pixels.iter().enumerate().filter_map(move |(i, c)| c.filter(|c| c.cycle <= end).map(|c| (i as u32, c)))
}

fn finished_by(bvh: &BvhRun, pixel: u32, end: u64) -> bool {
    bvh.pixels.get(pixel as usize).copied().flatten().is_some_and(|c| c.cycle <= end)
}

/// A counter: field name, what it counts, and one value per unit.
type Field<'a> = (&'static str, &'static str, &'a Vec<u64>);

/// The raw per-unit counters behind the metrics.
fn counters(run: &Run, s: &Sample) -> Vec<Cell> {
    let hello = &run.hello;
    let l = s.logs;
    let mut groups: Vec<(&str, Kind, Vec<Field>)> = Vec::new();
    for (name, kind, c) in [("l1d", Kind::Tm, &l.l1d), ("l2", Kind::L2, &l.l2), ("l3", Kind::Partition, &l.l3)] {
        let mut fields = vec![
            ("hits", "accesses", &c.hits),
            ("half_misses", "accesses", &c.half_misses),
            ("misses", "accesses", &c.misses),
            ("mshr_stalls", "bank-cycles", &c.mshr_stalls),
            ("bytes_read", "bytes", &c.bytes_read),
            // newer Arches builds; older streams leave these empty, so they add no cells
            ("bytes_written", "bytes", &c.bytes_written),
        ];
        if name == "l1d" {
            fields.extend([
                ("load_requests", "requests", &c.load_requests),
                ("store_requests", "requests", &c.store_requests),
                ("texture_requests", "requests", &c.texture_requests),
                ("rt_requests", "requests", &c.rt_requests),
            ]);
        }
        groups.push((name, kind, fields));
    }
    groups.push(("dram", Kind::Partition, vec![("bytes_read", "bytes", &l.dram.bytes_read), ("loads", "requests", &l.dram.loads), ("stores", "requests", &l.dram.stores)]));
    if hello.has_rt_core != 0 {
        groups.push(("rtc", Kind::Tm, vec![("rays", "rays", &l.rtc.rays)]));
    }

    let mut cells = Vec::new();
    for (group, kind, fields) in groups {
        for (field, measure, values) in fields {
            for (index, &v) in values.iter().enumerate() {
                cells.push(Cell { name: format!("{group}.{field}"), measure, index, unit: units::unit_name(kind, hello, index), value: Some(v as f64) });
            }
        }
    }
    let tps = hello.num_tms as usize * hello.num_tps as usize;
    for index in 0..tps {
        cells.push(Cell { name: "tp.issued".into(), measure: "instructions", index, unit: units::unit_name(Kind::Tp, hello, index), value: s.tp.get(index) });
    }
    cells
}

/// `{name: {"measure": …, "units": [{"unit": …, "value": …}]}}`, in order of first appearance.
fn nest(cells: &[Cell]) -> Value {
    let mut out = Map::new();
    for c in cells {
        let entry = out.entry(c.name.clone()).or_insert_with(|| json!({ "measure": c.measure, "units": [] }));
        entry["units"].as_array_mut().unwrap().push(json!({ "unit": c.unit, "value": c.value }));
    }
    Value::Object(out)
}

fn csv(field: &str) -> String {
    if field.contains([',', '"', '\n']) { format!("\"{}\"", field.replace('"', "\"\"")) } else { field.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_csv_fields() {
        assert_eq!(csv("L2$ · hit rate"), "L2$ · hit rate");
        assert_eq!(csv("a, \"b\""), "\"a, \"\"b\"\"\"");
    }

    #[test]
    fn time_series_joins_on_cycle() {
        let mut run = Run::default();
        run.ipc.0.push(egui_plot::PlotPoint::new(100.0, 2.0));
        run.hit_rate[0].0.push(egui_plot::PlotPoint::new(200.0, 50.0));
        let csv = time_series(&run, false);
        let lines: Vec<&str> = csv.lines().collect();
        assert!(lines[0].starts_with("cycle,bandwidth_util_dram_pct,"));
        assert_eq!(lines.len(), 3, "{csv}");
        let ipc = lines[0].split(',').position(|c| c == "ipc").unwrap();
        assert_eq!(lines[1].split(',').nth(ipc), Some("2"));
        assert_eq!(lines[2].split(',').nth(ipc), Some(""));

        let doc: Value = serde_json::from_str(&time_series(&run, true)).unwrap();
        assert_eq!(doc["intervals"][0]["ipc"], json!(2.0));
        assert_eq!(doc["intervals"][1]["ipc"], Value::Null);
    }

    #[test]
    fn bvh_exports_nodes_pixels_and_traces() {
        use crate::bvh::{Interval, Topology, tests::{sample_interval, sample_topology}};
        let mut run = Run::default();
        assert!(bvh(&run, &mut Selection::default(), false).is_none());
        let mut data = BvhRun::new(Topology::decode(&sample_topology()).unwrap(), 8, 8);
        data.ingest(Interval::decode(&sample_interval(100)).unwrap());
        data.ingest(Interval::decode(&sample_interval(200)).unwrap());
        run.bvh = Some(data);

        let csv = bvh(&run, &mut Selection::default(), false).unwrap();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 6, "{csv}");
        let columns: Vec<&str> = lines[0].split(',').collect();
        let root: Vec<&str> = lines[1].split(',').collect();
        let col = |name: &str| columns.iter().position(|c| *c == name).unwrap();
        assert_eq!(root[col("parent")], "");
        assert_eq!(root[col("visits")], "10");
        assert_eq!(root[col("triangles")], "7");

        let doc: Value = serde_json::from_str(&bvh(&run, &mut Selection::default(), true).unwrap()).unwrap();
        assert_eq!(doc["nodes"].as_array().unwrap().len(), 5);
        assert_eq!(doc["nodes"][0]["visits"], json!(10));
        assert_eq!(doc["nodes"][1]["children"], json!([3, 4]));
        assert_eq!(doc["pixels"][0]["pixel"], json!(0));
        assert_eq!(doc["pixels"][0]["hit"], json!(true));
        assert_eq!(doc["traces"][0]["visits"], json!([0, 1, 3, 1, 4, 3]));
    }
}
