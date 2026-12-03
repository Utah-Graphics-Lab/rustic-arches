//! The "Summary" tab: a memory chart of the selected interval or the whole run, laid out and
//! colored like the Nsight Compute memory chart (docs/memory-chart-example.png). Instruction
//! types are green boxes, hardware units navy blocks, and every link is colored by the bandwidth
//! it uses as a share of peak; idle links are black. A roofline follows it (see [`crate::roofline`]).

use std::f32::consts::FRAC_PI_2;

use eframe::egui::epaint::TextShape;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, vec2};

use crate::model::{Baseline, Run};
use crate::protocol::Hello;
use crate::units::{self, Sample};
use crate::selection::Selection;

const BACKGROUND: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x1e);
const PANEL: Color32 = Color32::from_rgb(0x2a, 0x2a, 0x2a);
const LOGICAL: Color32 = Color32::from_rgb(0x6a, 0x99, 0x55);
const HARDWARE: Color32 = Color32::from_rgb(0x0b, 0x24, 0x63);
const OUTLINE: Color32 = Color32::from_rgb(0x12, 0x12, 0x12);
const TEXT: Color32 = Color32::from_rgb(0xe8, 0xe8, 0xe8);
const IDLE: Color32 = Color32::BLACK;

/// % of peak, 0 → 100, sampled from the reference legend.
const RAMP: [Color32; 6] = [
    Color32::from_rgb(0x4b, 0x0c, 0x8c),
    Color32::from_rgb(0x9c, 0x0a, 0x5c),
    Color32::from_rgb(0xd0, 0x1c, 0x2c),
    Color32::from_rgb(0xee, 0x6a, 0x0c),
    Color32::from_rgb(0xf2, 0xb4, 0x4a),
    Color32::from_rgb(0xf4, 0xf0, 0xe4),
];

// Layout in chart units; the whole chart is scaled to the available width.
const WIDTH: f32 = 1250.0;
const TOP: f32 = 22.0;
const PITCH: f32 = 74.0;
const KERNEL_X: f32 = 16.0;
const KERNEL_W: f32 = 38.0;
const BOX_X: f32 = 170.0;
const BOX_W: f32 = 104.0;
const BOX_H: f32 = 52.0;
const HW_X: f32 = 400.0;
const HW_END: f32 = 1140.0;
const LEGEND_X: f32 = 1180.0;

/// Where an instruction type's requests go.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Target {
    L1d,
    Atomic,
}

/// Instruction types that touch memory: box label, `Hello::instr_types` name, destination.
const ROWS: [(&str, &str, Target); 6] = [
    ("Load", "LOAD", Target::L1d),
    ("Store", "STORE", Target::L1d),
    ("Texture", "SAMPLE2D", Target::L1d),
    ("Ray trace", "TRACERAY", Target::L1d),
    ("Atomic", "ATOMIC", Target::Atomic),
    ("Fetch thread", "FCHTHRD", Target::Atomic),
];

/// One green instruction box.
#[derive(Debug, PartialEq)]
struct Row {
    label: &'static str,
    instr: &'static str,
    issued: u64,
    /// Share of the chip's issue slots.
    utilization: f32,
    target: Target,
    /// Requests this type sent on, where Arches counts them.
    requests: Option<u64>,
}

/// A cache column and the link from the column on its left.
#[derive(Debug, PartialEq)]
struct Level {
    id: &'static str,
    title: &'static str,
    requests: u64,
    hit_rate: Option<f32>,
    /// Bytes returned to the column on the left.
    bytes: u64,
    utilization: Option<f32>,
    /// Store bytes passed on to the next column, where Arches counts them.
    written: Option<u64>,
    /// Bandwidth the writes into this level use, as a share of its peak.
    write_utilization: Option<f32>,
}

#[derive(Debug, PartialEq)]
struct Dram {
    bytes_read: u64,
    bytes_written: u64,
    read_utilization: Option<f32>,
    write_utilization: Option<f32>,
}

struct Chart {
    rows: Vec<Row>,
    levels: Vec<Level>,
    dram: Option<Dram>,
    crossbar: bool,
}

fn chart(s: &Sample, hello: &Hello) -> Chart {
    let cycles = s.cycles.max(1) as f64;
    let slots = (hello.num_tms as f64 * hello.num_tps as f64).max(1.0) * cycles;
    let has = |id: &str| hello.topology.groups.iter().any(|g| g.id == id);
    let rows = ROWS
        .into_iter()
        .filter(|&(_, instr, _)| instr != "TRACERAY" || hello.has_rt_core != 0)
        .filter_map(|(label, instr, target)| {
            let i = hello.instr_types.iter().position(|t| t == instr)?;
            let issued = s.chip.issued.get(i).copied().unwrap_or(0);
            Some(Row {
                label,
                instr,
                issued,
                utilization: (issued as f64 / slots) as f32,
                target: if target == Target::Atomic && !has("atomic") { Target::L1d } else { target },
                requests: requests(instr, s),
            })
        })
        .collect();

    let caches = [("l1d", "L1d$", &s.logs.l1d), ("l2", "L2$", &s.logs.l2), ("l3", "L3$", &s.logs.l3)];
    let mut levels: Vec<Level> = caches
        .into_iter()
        .filter(|(_, _, log)| !log.hits.is_empty())
        .map(|(id, title, log)| {
            let [hits, half_misses, misses, bytes] = [&log.hits, &log.half_misses, &log.misses, &log.bytes_read].map(|v| v.iter().sum::<u64>());
            let requests = hits + half_misses + misses;
            let hit_rate = (requests > 0).then(|| (100.0 * hits as f64 / requests as f64) as f32);
            let written = (!log.bytes_written.is_empty()).then(|| log.bytes_written.iter().sum());
            Level { id, title, requests, hit_rate, bytes, utilization: units::link_utilization(id, s, hello), written, write_utilization: None }
        })
        .collect();
    // a level is written what the level on its left passes on
    for i in 1..levels.len() {
        let peak = if levels[i].id == "l2" { hello.l2.peak_bytes_per_cycle } else { hello.l3.peak_bytes_per_cycle };
        levels[i].write_utilization = levels[i - 1].written.filter(|_| peak > 0.0).map(|w| (w as f64 / cycles / peak) as f32);
    }

    let d = &s.logs.dram;
    let dram = (!d.bytes_read.is_empty()).then(|| {
        let peak = hello.dram.peak_bytes_per_cycle;
        let bytes_written = s.chip.dram_bytes_written;
        Dram {
            bytes_read: d.bytes_read.iter().sum(),
            bytes_written,
            read_utilization: units::link_utilization("dram", s, hello),
            write_utilization: (peak > 0.0).then(|| (bytes_written as f64 / cycles / peak) as f32),
        }
    });
    Chart { rows, levels, dram, crossbar: has("xbar") }
}

/// L1d$ requests an instruction type's units sent: per source on newer Arches builds; older ones
/// only count texture requests.
fn requests(instr: &str, s: &Sample) -> Option<u64> {
    let l1d = &s.logs.l1d;
    let source = match instr {
        "LOAD" => &l1d.load_requests,
        "STORE" => &l1d.store_requests,
        "SAMPLE2D" => &l1d.texture_requests,
        "TRACERAY" => &l1d.rt_requests,
        _ => return None,
    };
    if source.is_empty() {
        (instr == "SAMPLE2D").then_some(s.chip.texture_loads)
    } else {
        Some(source.iter().sum())
    }
}

/// Store bytes the level on `level`'s left passed on to it.
fn written_into(levels: &[Level], level: &Level) -> Option<u64> {
    let i = levels.iter().position(|l| l.id == level.id)?;
    levels.get(i.checked_sub(1)?)?.written
}

/// Link color: black when idle, otherwise the % of peak ramp.
fn ramp(utilization: Option<f32>) -> Color32 {
    match utilization {
        Some(u) if u > 0.0 => {
            let x = u.min(1.0) * (RAMP.len() - 1) as f32;
            let i = (x.floor() as usize).min(RAMP.len() - 2);
            RAMP[i].lerp_to_gamma(RAMP[i + 1], x - i as f32)
        }
        _ => IDLE,
    }
}

/// "9.77 MB", "160.00 M Inst", like the reference.
fn amount(value: u64, unit: &str) -> String {
    let v = value as f64;
    let (scaled, prefix) = match v {
        v if v >= 1e12 => (v / 1e12, "T"),
        v if v >= 1e9 => (v / 1e9, "G"),
        v if v >= 1e6 => (v / 1e6, "M"),
        v if v >= 1e3 => (v / 1e3, "K"),
        v => (v, ""),
    };
    let space = if prefix.is_empty() || unit.len() > 1 { " " } else { "" };
    format!("{scaled:.2} {prefix}{space}{unit}").replace("  ", " ")
}

/// Maps chart units to the screen.
struct Canvas {
    painter: egui::Painter,
    origin: Pos2,
    scale: f32,
}

impl Canvas {
    fn pos(&self, x: f32, y: f32) -> Pos2 {
        self.origin + vec2(x, y) * self.scale
    }

    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(self.pos(x, y), vec2(w, h) * self.scale)
    }

    fn font(&self, size: f32) -> FontId {
        FontId::proportional(size * self.scale)
    }

    fn block(&self, r: Rect, fill: Color32, text: &str) {
        self.painter.rect(r, 0.0, fill, Stroke::new(1.5, OUTLINE), StrokeKind::Inside);
        // one galley per line so every line is centered, not just the block of text
        let line_h = 17.0 * self.scale;
        let top = r.center().y - (text.lines().count() as f32 - 1.0) * line_h / 2.0;
        for (i, line) in text.lines().enumerate() {
            self.painter.text(egui::pos2(r.center().x, top + i as f32 * line_h), Align2::CENTER_CENTER, line, self.font(13.0), TEXT);
        }
    }

    /// A tall block with its name written bottom to top.
    fn vertical_block(&self, r: Rect, fill: Color32, text: &str) {
        self.painter.rect(r, 0.0, fill, Stroke::new(1.5, OUTLINE), StrokeKind::Inside);
        self.vertical_text(r.center(), text, self.font(13.0));
    }

    fn vertical_text(&self, center: Pos2, text: &str, font: FontId) {
        let galley = self.painter.layout_no_wrap(text.to_owned(), font, TEXT);
        let size = galley.size();
        // rotated about its top-left corner, the text runs upward from there
        let pos = center + vec2(-size.y / 2.0, size.x / 2.0);
        self.painter.add(TextShape::new(pos, galley, TEXT).with_angle(-FRAC_PI_2));
    }

    /// Horizontal arrow at height `y` from `x0` to `x1`, label above its middle.
    fn arrow(&self, x0: f32, x1: f32, y: f32, color: Color32, label: &str, both_ends: bool) {
        let (start, end) = (self.pos(x0, y), self.pos(x1, y));
        let dir = (end - start).normalized();
        let head = 7.0 * self.scale;
        let normal = vec2(0.0, head * 0.55);
        let stroke = Stroke::new(2.0 * self.scale, color);
        let tail = if both_ends { start + dir * head } else { start };
        self.painter.line_segment([tail, end - dir * head], stroke);
        self.painter.add(egui::Shape::convex_polygon(vec![end, end - dir * head + normal, end - dir * head - normal], color, Stroke::NONE));
        if both_ends {
            self.painter.add(egui::Shape::convex_polygon(vec![start, start + dir * head + normal, start + dir * head - normal], color, Stroke::NONE));
        }
        if !label.is_empty() {
            let mid = start + (end - start) / 2.0 - vec2(0.0, 4.0 * self.scale);
            self.painter.text(mid, Align2::CENTER_BOTTOM, label, self.font(12.0), TEXT);
        }
    }

    /// Colored port where links enter a hardware block, as in the reference.
    fn port(&self, x: f32, y0: f32, y1: f32, color: Color32) {
        if color == IDLE {
            return;
        }
        self.painter.rect_filled(Rect::from_min_max(self.pos(x - 6.0, y0), self.pos(x, y1)), 0.0, color);
    }
}

/// What hovering a block shows.
struct Hover {
    rect: Rect,
    title: String,
    props: Vec<(String, String)>,
}

pub fn show(ui: &mut Ui, run: &Run, selection: &mut Selection, baseline: Option<&Baseline>) {
    let hello = &run.hello;
    let history = &run.units;
    if history.intervals.is_empty() {
        ui.label("No per-unit data yet. The memory chart needs an Arches build from the live-stream branch that streams per-unit counters.");
        return;
    }
    selection.update(history);
    ui.horizontal(|ui| selection.controls(ui, history));
    let Some(sample) = selection.sample(history) else { return };
    ui.small(format!(
        "Memory chart — {}. Links are colored by bandwidth used as % of peak (instruction links by % of issue slots); black links are idle. Between caches, the top arrow is data returned, the middle one requests, and the bottom one store bytes, which bypass the caches on their way to DRAM. Hover a block for its traffic and configuration.",
        selection.describe(history)
    ));
    ui.add_space(6.0);

    let c = chart(&sample, hello);
    let rows = c.rows.len().max(4);
    let height = 2.0 * TOP + rows as f32 * PITCH;
    let scale = (ui.available_width() / WIDTH).clamp(0.6, 1.4);

    egui::ScrollArea::both().show(ui, |ui| {
        let (rect, response) = ui.allocate_exact_size(vec2(WIDTH, height) * scale, Sense::hover());
        crate::snapshot::menu(ui, &response, rect, "Memory chart");
        let canvas = Canvas { painter: ui.painter_at(rect), origin: rect.min, scale };
        canvas.painter.rect_filled(rect, 4.0, BACKGROUND);
        canvas.painter.rect_filled(canvas.rect(6.0, 6.0, LEGEND_X - 22.0, height - 12.0), 2.0, PANEL);
        let hovers = draw(&canvas, &c, hello, height);

        let hovered = response.hover_pos().and_then(|p| hovers.iter().find(|h| h.rect.contains(p)));
        if let Some(h) = hovered {
            canvas.painter.rect_stroke(h.rect, 0.0, Stroke::new(1.5, TEXT), StrokeKind::Outside);
            response.on_hover_ui_at_pointer(|ui| {
                ui.strong(&h.title);
                egui::Grid::new("memory-chart-props").num_columns(2).show(ui, |ui| {
                    for (k, v) in &h.props {
                        ui.label(k);
                        ui.label(v);
                        ui.end_row();
                    }
                });
            });
        }

        ui.add_space(12.0);
        crate::roofline::show(ui, &sample, hello, baseline, WIDTH * scale);
        crate::app::instruction_table(ui, run);
    });
}

fn draw(canvas: &Canvas, c: &Chart, hello: &Hello, height: f32) -> Vec<Hover> {
    let props = |id: &str| -> Vec<(String, String)> {
        hello.topology.groups.iter().find(|g| g.id == id).map(|g| {
            let mut props = vec![("Units".to_owned(), g.count.to_string())];
            props.extend(g.props.iter().cloned());
            props
        })
        .unwrap_or_default()
    };
    let mut hovers = Vec::new();
    let row_y = |i: usize| TOP + i as f32 * PITCH + PITCH / 2.0;
    let bottom = height - TOP;

    // the thread processors, and one box per instruction type that touches memory
    let kernel = canvas.rect(KERNEL_X, TOP, KERNEL_W, bottom - TOP);
    canvas.vertical_block(kernel, LOGICAL, &format!("Thread processors · {} × {}", hello.num_tms, hello.num_tps));
    hovers.push(Hover { rect: kernel, title: "Thread processors".to_owned(), props: [props("tm"), props("tp")].concat() });

    let l1d = c.levels.first();
    for (i, row) in c.rows.iter().enumerate() {
        let y = row_y(i);
        let color = ramp((row.issued > 0).then_some(row.utilization));
        canvas.arrow(KERNEL_X + KERNEL_W + 4.0, BOX_X - 4.0, y, color, &amount(row.issued, "Inst"), row.target == Target::L1d && row.instr == "LOAD");
        let r = canvas.rect(BOX_X, y - BOX_H / 2.0, BOX_W, BOX_H);
        canvas.block(r, LOGICAL, row.label);
        let share = format!("{:.2}%", row.utilization * 100.0);
        hovers.push(Hover {
            rect: r,
            title: row.label.to_owned(),
            props: vec![("Instruction type".to_owned(), row.instr.to_owned()), ("Issued".to_owned(), amount(row.issued, "Inst")), ("Issue slots".to_owned(), share)],
        });

        // requests on to the hardware; loads also get the L1d's data back
        let link = match row.target {
            Target::L1d => l1d.and_then(|l| l.utilization),
            Target::Atomic => None,
        };
        let color = if row.issued > 0 { ramp(link) } else { IDLE };
        let label = row.requests.map(|r| amount(r, "Req")).unwrap_or_default();
        if row.instr == "LOAD" {
            let back = l1d.map(|l| amount(l.bytes, "B")).unwrap_or_default();
            canvas.arrow(HW_X - 4.0, BOX_X + BOX_W + 4.0, y - 10.0, color, &back, false);
            canvas.arrow(BOX_X + BOX_W + 4.0, HW_X - 4.0, y + 12.0, color, &label, false);
        } else {
            canvas.arrow(BOX_X + BOX_W + 4.0, HW_X - 4.0, y, color, &label, false);
        }
        if row.target == Target::L1d {
            canvas.port(HW_X, y - 16.0, y + 16.0, color);
        }
    }

    // hardware columns: caches, the crossbar between L2 and L3, then DRAM
    enum Col<'a> {
        Cache(&'a Level),
        Crossbar,
        Dram(&'a Dram),
    }
    let mut cols: Vec<(Col, f32)> = Vec::new();
    for level in &c.levels {
        if level.id == "l3" && c.crossbar {
            cols.push((Col::Crossbar, 28.0));
        }
        cols.push((Col::Cache(level), 112.0));
    }
    if let Some(d) = &c.dram {
        cols.push((Col::Dram(d), 36.0));
    }
    let used: f32 = cols.iter().map(|c| c.1).sum();
    let gap = (HW_END - HW_X - used) / (cols.len().max(2) - 1) as f32;

    // caches span the rows that send to the L1d; the atomic registers sit under it
    let l1d_rows: Vec<usize> = (0..c.rows.len()).filter(|&i| c.rows[i].target == Target::L1d).collect();
    let span_top = l1d_rows.first().map_or(TOP, |&i| row_y(i) - PITCH / 2.0 + 6.0);
    let span_bottom = l1d_rows.last().map_or(bottom, |&i| row_y(i) + PITCH / 2.0 - 6.0);
    let mid = (span_top + span_bottom) / 2.0;

    let mut x = HW_X;
    let mut prev_right: Option<f32> = None;
    let mut markers: Vec<Option<f32>> = l1d.map(|l| vec![l.utilization]).unwrap_or_default();
    for (i, (col, w)) in cols.iter().enumerate() {
        let r = canvas.rect(x, span_top, *w, span_bottom - span_top);
        match col {
            Col::Cache(level) => {
                let hit = level.hit_rate.map_or("–".to_owned(), |h| format!("{h:.2} %"));
                canvas.block(r, HARDWARE, &format!("{}\n\nHit Rate:\n{hit}", level.title));
                let mut traffic = vec![("Cached accesses".to_owned(), amount(level.requests, "Req")), ("Bytes returned".to_owned(), amount(level.bytes, "B"))];
                if let Some(w) = level.written {
                    traffic.push(("Store bytes passed on".to_owned(), amount(w, "B")));
                }
                hovers.push(Hover { rect: r, title: level.title.to_owned(), props: [traffic, props(level.id)].concat() });
            }
            Col::Crossbar => {
                canvas.vertical_block(r, HARDWARE, "Crossbar");
                hovers.push(Hover { rect: r, title: "Crossbar".to_owned(), props: props("xbar") });
            }
            Col::Dram(_) => {
                canvas.vertical_block(r, HARDWARE, "DRAM");
                hovers.push(Hover { rect: r, title: "DRAM".to_owned(), props: props("dram") });
            }
        }

        if let Some(left) = prev_right {
            let (x0, x1) = (left + 4.0, x - 4.0);
            match col {
                Col::Cache(level) => {
                    let color = ramp(level.utilization);
                    canvas.arrow(x1, x0, mid - 14.0, color, &amount(level.bytes, "B"), false);
                    canvas.arrow(x0, x1, mid + 22.0, color, &amount(level.requests, "Req"), false);
                    canvas.port(x, mid - 26.0, mid + 30.0, color);
                    markers.push(level.utilization);
                    // stores, written through from the level on the left
                    if let Some(w) = written_into(&c.levels, level) {
                        let color = ramp(level.write_utilization);
                        canvas.arrow(x0, x1, mid + 58.0, color, &amount(w, "B"), false);
                        canvas.port(x, mid + 46.0, mid + 66.0, color);
                        markers.push(level.write_utilization);
                    }
                }
                Col::Crossbar => {
                    // carries the L3's traffic, labeled on the far side
                    let next = cols.get(i + 1).and_then(|(c, _)| if let Col::Cache(l) = c { Some(*l) } else { None });
                    let color = ramp(next.and_then(|l| l.utilization));
                    canvas.arrow(x1, x0, mid - 14.0, color, "", false);
                    canvas.arrow(x0, x1, mid + 22.0, color, "", false);
                    if let Some(l) = next.filter(|l| written_into(&c.levels, l).is_some()) {
                        canvas.arrow(x0, x1, mid + 58.0, ramp(l.write_utilization), "", false);
                    }
                }
                Col::Dram(d) => {
                    let (read, write) = (ramp(d.read_utilization), ramp(d.write_utilization));
                    canvas.arrow(x1, x0, mid - 14.0, read, &amount(d.bytes_read, "B"), false);
                    canvas.arrow(x0, x1, mid + 22.0, write, &amount(d.bytes_written, "B"), false);
                    canvas.port(x, mid - 26.0, mid - 2.0, read);
                    canvas.port(x, mid + 10.0, mid + 34.0, write);
                    markers.extend([d.read_utilization, d.write_utilization]);
                }
            }
        }
        prev_right = Some(x + w);
        x += w + gap;
    }

    // atomic registers, fed by the atomic and fetch-thread instructions
    let atomic_rows: Vec<usize> = (0..c.rows.len()).filter(|&i| c.rows[i].target == Target::Atomic).collect();
    if let (Some(&first), Some(&last)) = (atomic_rows.first(), atomic_rows.last()) {
        let (y0, y1) = (row_y(first) - BOX_H / 2.0 - 4.0, row_y(last) + BOX_H / 2.0 + 4.0);
        let r = canvas.rect(HW_X, y0, 112.0, y1 - y0);
        canvas.block(r, HARDWARE, "Atomic\nregisters");
        hovers.push(Hover { rect: r, title: "Atomic registers".to_owned(), props: props("atomic") });
    }

    legend(canvas, &markers, height);
    hovers
}

/// Vertical % of peak scale on the right, with a marker for each link's utilization.
fn legend(canvas: &Canvas, markers: &[Option<f32>], height: f32) {
    let (top, bottom) = (TOP + 14.0, height - TOP);
    let y = |u: f32| bottom - (bottom - top) * u.clamp(0.0, 1.0);
    const STEPS: usize = 100;
    for i in 0..STEPS {
        let (u0, u1) = (i as f32 / STEPS as f32, (i + 1) as f32 / STEPS as f32);
        let r = Rect::from_min_max(canvas.pos(LEGEND_X, y(u1)), canvas.pos(LEGEND_X + 14.0, y(u0) + 0.5));
        canvas.painter.rect_filled(r, 0.0, ramp(Some((u0 + u1) / 2.0)));
    }
    for step in 0..=5 {
        let u = step as f32 / 5.0;
        canvas.painter.text(canvas.pos(LEGEND_X + 20.0, y(u)), Align2::LEFT_CENTER, format!("{:.0}%", u * 100.0), canvas.font(12.0), TEXT);
    }
    canvas.vertical_text(canvas.pos(LEGEND_X - 10.0, top + 18.0), "% Peak", canvas.font(11.0));
    for u in markers.iter().flatten() {
        let tip = canvas.pos(LEGEND_X, y(*u));
        let s = 5.0 * canvas.scale;
        let color = if *u > 0.0 { ramp(Some(*u)) } else { RAMP[0] };
        canvas.painter.add(egui::Shape::convex_polygon(vec![tip, tip + vec2(-s * 1.4, -s), tip + vec2(-s * 1.4, s)], color, Stroke::NONE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CacheConfig, UnitCacheLogs, UnitDramLogs, UnitGroup, UnitLogs};
    use crate::units::{ChipLog, UnitHistory};

    #[test]
    fn builds_rows_and_levels_from_counters() {
        let mut hello = Hello { core_clock_hz: 1e9, num_tms: 2, num_tps: 1, ..Default::default() };
        hello.instr_types = ["LOAD", "STORE", "ATOMIC", "TRACERAY"].map(String::from).to_vec();
        hello.topology.groups = vec![UnitGroup { id: "atomic".into(), ..Default::default() }];
        hello.l1d = CacheConfig { units: 2, peak_bytes_per_cycle: 10.0, ..Default::default() };
        hello.dram.peak_bytes_per_cycle = 4.0;
        let logs = UnitLogs {
            l1d: UnitCacheLogs { hits: vec![3, 1], misses: vec![1, 3], bytes_read: vec![300, 200], ..Default::default() },
            dram: UnitDramLogs { bytes_read: vec![100], loads: vec![2], stores: vec![1] },
            ..Default::default()
        };
        let mut history = UnitHistory::default();
        let chip = ChipLog { issued: vec![50, 10, 4, 0], texture_loads: 0, dram_bytes_written: 40, ..Default::default() };
        history.push(100, 100, logs, &[50, 14], chip);

        let c = chart(&history.whole_run().unwrap(), &hello);
        assert_eq!(c.rows.iter().map(|r| r.label).collect::<Vec<_>>(), ["Load", "Store", "Atomic"], "no RT core, so no ray row");
        assert_eq!(c.rows[0].utilization, 0.25, "50 of 2 TPs × 100 cycles");
        assert_eq!(c.rows[2].target, Target::Atomic);
        assert_eq!(c.levels.iter().map(|l| l.id).collect::<Vec<_>>(), ["l1d"], "no L2/L3 counters, so they are left out");
        assert_eq!(
            c.levels[0],
            Level { id: "l1d", title: "L1d$", requests: 8, hit_rate: Some(50.0), bytes: 500, utilization: Some(0.5), written: None, write_utilization: None }
        );
        assert_eq!(c.rows[0].requests, None, "older streams only count texture requests");
        assert_eq!(c.dram, Some(Dram { bytes_read: 100, bytes_written: 40, read_utilization: Some(0.25), write_utilization: Some(0.1) }));
    }

    #[test]
    fn counts_requests_per_source_and_writes_through() {
        let mut hello = Hello { core_clock_hz: 1e9, num_tms: 1, num_tps: 1, has_rt_core: 1, ..Default::default() };
        hello.instr_types = ["LOAD", "STORE", "SAMPLE2D", "TRACERAY"].map(String::from).to_vec();
        hello.l2.peak_bytes_per_cycle = 8.0;
        let cache = |written: u64| UnitCacheLogs { hits: vec![1], bytes_written: vec![written], ..Default::default() };
        let mut l1d = cache(400);
        (l1d.load_requests, l1d.store_requests, l1d.texture_requests, l1d.rt_requests) = (vec![7], vec![5], vec![3], vec![2]);
        let logs = UnitLogs { l1d, l2: cache(400), ..Default::default() };
        let mut history = UnitHistory::default();
        history.push(100, 100, logs, &[1], ChipLog { issued: vec![1, 1, 1, 1], texture_loads: 99, ..Default::default() });

        let c = chart(&history.whole_run().unwrap(), &hello);
        assert_eq!(c.rows.iter().map(|r| r.requests).collect::<Vec<_>>(), [Some(7), Some(5), Some(3), Some(2)], "the per-source counts win over texture_loads");
        assert_eq!((c.levels[0].written, c.levels[0].write_utilization), (Some(400), None), "nothing is on the L1d's left to write to it");
        assert_eq!(written_into(&c.levels, &c.levels[1]), Some(400));
        assert_eq!(c.levels[1].write_utilization, Some(0.5), "400 B over 100 cycles at 8 B/cycle");
    }

    #[test]
    fn formats_like_the_reference() {
        assert_eq!(amount(9_770_000, "B"), "9.77 MB");
        assert_eq!(amount(160_000_000, "Inst"), "160.00 M Inst");
        assert_eq!(amount(0, "Req"), "0.00 Req");
        assert_eq!(ramp(Some(0.0)), IDLE);
        assert_eq!(ramp(Some(1.0)), RAMP[5]);
    }
}
