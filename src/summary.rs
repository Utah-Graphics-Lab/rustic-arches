//! Side panel sections: run figures next to those of the intervals on view, and bottleneck hints.

use eframe::egui::{self, Color32, RichText, Ui};

use crate::analysis::{self, Figures, Severity};
use crate::app::si;
use crate::model::{Baseline, CACHE_LEVELS, Run};
use crate::selection::Selection;

const LIMIT: Color32 = Color32::from_rgb(240, 130, 60);
const NOTE: Color32 = Color32::from_rgb(120, 170, 230);

/// One value column of the summary.
struct Column<'a> {
    title: &'static str,
    hover: String,
    /// `None` without per-unit counters (recordings from older Arches builds).
    figures: Option<Figures>,
    /// For the rows that describe a whole run; `None` for the intervals on view.
    run: Option<&'a Run>,
}

/// The run's figures, next to the same figures for the interval or range on view, and for a baseline run.
pub fn show(ui: &mut Ui, run: &Run, selection: &mut Selection, baseline: Option<&Baseline>) {
    let history = &run.units;
    selection.update(history);
    let whole_run = |run: &Run| run.units.whole_run().map(|s| analysis::figures(&s, &run.hello));

    let mut columns = Vec::new();
    if let Some(sample) = selection.sample(history).filter(|_| !selection.whole_run) {
        let figures = Some(analysis::figures(&sample, &run.hello));
        columns.push(Column { title: "Viewing", hover: selection.describe(history), figures, run: None });
    }
    columns.push(Column { title: "Run", hover: "The whole run so far".to_owned(), figures: whole_run(run), run: Some(run) });
    if let Some(b) = baseline {
        columns.push(Column { title: "Baseline", hover: format!("{}, the whole run", b.name), figures: whole_run(&b.run), run: Some(&b.run) });
    }
    let rt_core = columns.iter().filter_map(|c| c.run).any(|r| r.hello.has_rt_core != 0);

    egui::CollapsingHeader::new("Summary").default_open(true).show(ui, |ui| {
        egui::Grid::new("summary").num_columns(1 + columns.len()).striped(true).show(ui, |ui| {
            if columns.len() > 1 {
                ui.label("");
                for c in &columns {
                    ui.strong(c.title).on_hover_text(&c.hover);
                }
                ui.end_row();
            }
            if columns.iter().any(|c| c.figures.is_some()) {
                figure_rows(ui, rt_core, &columns);
            }
            run_rows(ui, rt_core, &columns);
        });
    });
}

/// Rows with one value per column.
fn figure_rows(ui: &mut Ui, rt_core: bool, columns: &[Column]) {
    let row = |ui: &mut Ui, label: &str, hover: &str, value: &dyn Fn(&Figures) -> String| {
        ui.label(label).on_hover_text(hover);
        for c in columns {
            ui.label(c.figures.as_ref().map_or_else(|| "–".to_owned(), value));
        }
        ui.end_row();
    };
    row(ui, "Cycles", "Cycles covered", &|f| si(f.cycles as f64));
    row(ui, "IPC (chip)", "Instructions issued per cycle, chip-wide", &|f| format!("{:.1}", f.ipc));
    row(ui, "TP issue slots used", "Share of TP-cycles in which an instruction issued", &|f| format!("{:.1}%", f.issue));
    row(ui, "Stalled on data / units", "Share of TP-cycles stalled waiting on an operand, or on a busy functional unit", &|f| {
        format!("{:.1}% / {:.1}%", f.data_stall, f.resource_stall)
    });
    for (level, name) in CACHE_LEVELS.iter().enumerate() {
        row(ui, &format!("{name} hit / half / miss"), "Share of accesses that hit, merged with a miss already in flight, or missed", &|f| {
            let c = &f.caches[level];
            match (c.hit, c.half_miss, c.miss) {
                (Some(h), Some(hm), Some(m)) => format!("{h:.1} / {hm:.1} / {m:.1}%"),
                _ => "–".to_owned(),
            }
        });
    }
    for (level, name) in CACHE_LEVELS.iter().enumerate() {
        row(ui, &format!("{name} MSHR stalls"), "Share of bank-cycles stalled on a full MSHR file", &|f| percent(f.caches[level].mshr_stall));
    }
    row(ui, "DRAM read", "Read bandwidth, and its share of peak", &|f| match f.dram {
        Some(used) => format!("{:.1} GB/s ({used:.0}%)", f.dram_gbps),
        None => format!("{:.1} GB/s", f.dram_gbps),
    });
    row(ui, "DRAM write", "Write bandwidth", &|f| format!("{:.1} GB/s", f.dram_write_gbps));
    if rt_core {
        row(ui, "Ray throughput", "Rays traced per second of simulated time", &|f| f.mrays_per_s.map_or_else(|| "–".to_owned(), |r| format!("{r:.0} MRays/s")));
    }
}

/// Rows that describe whole runs, left empty in the Viewing column. A row no run has a value for is left out.
fn run_rows(ui: &mut Ui, rt_core: bool, columns: &[Column]) {
    let row = |ui: &mut Ui, label: &str, value: &dyn Fn(&Run) -> Option<String>| {
        let values: Vec<Option<String>> = columns.iter().map(|c| c.run.and_then(value)).collect();
        if values.iter().all(Option::is_none) {
            return;
        }
        ui.label(label);
        for (c, v) in columns.iter().zip(values) {
            ui.label(v.unwrap_or_else(|| if c.run.is_some() { "–".to_owned() } else { String::new() }));
        }
        ui.end_row();
    };
    let seconds = |run: &Run| run.cycle().max(1) as f64 / run.hello.core_clock_hz;
    row(ui, "Intervals", &|r| Some(r.intervals.to_string()));
    row(ui, "Simulated time", &|r| Some(format!("{:.3} ms", seconds(r) * 1e3)));
    row(ui, "DRAM bytes read", &|r| Some(format!("{}B", si(r.totals.dram_bytes_read as f64))));
    if rt_core {
        row(ui, "Rays", &|r| (r.hello.has_rt_core != 0).then(|| si(r.totals.rays as f64)));
    }
    row(ui, "Frame time", &|r| r.done.as_ref().map(|d| format!("{:.3} ms", d.frame_time_s * 1e3)));
    row(ui, "MRays/s", &|r| r.done.as_ref().filter(|_| r.hello.has_rt_core != 0).map(|d| format!("{:.0}", d.rays as f64 / d.frame_time_s / 1e6)));
    // Arches reports 0 W when no power model is configured
    row(ui, "Power", &|r| r.done.as_ref().and_then(|d| d.power_w).filter(|&p| p > 0.0).map(|p| format!("{p:.2} W")));
    row(ui, "Energy", &|r| r.done.as_ref().and_then(|d| d.energy_j).filter(|&e| e > 0.0).map(|e| format!("{:.2} mJ", e * 1e3)));
    row(ui, "Wall time", &|r| r.done.as_ref().map(|d| format!("{:.0} s", d.wall_time_s)));
}

fn percent(value: Option<f64>) -> String {
    value.map_or_else(|| "–".to_owned(), |v| format!("{v:.1}%"))
}

/// What likely limits the intervals on view.
pub fn bottlenecks(ui: &mut Ui, run: &Run, selection: &Selection) {
    let history = &run.units;
    let Some(sample) = selection.sample(history) else { return };
    let figures = analysis::figures(&sample, &run.hello);
    let hints = analysis::hints(&figures, &run.hello);
    let limits = hints.iter().filter(|h| h.severity == Severity::Limit).count();
    let title = match limits {
        0 => "Bottlenecks".to_owned(),
        n => format!("Bottlenecks ({n})"),
    };
    egui::CollapsingHeader::new(title).id_salt("bottlenecks").default_open(true).show(ui, |ui| {
        ui.weak(format!("For the {}", selection.describe(history)));
        if hints.is_empty() {
            ui.label(format!("Nothing stands out. TPs issue in {:.0}% of their slots.", figures.issue));
        }
        for hint in &hints {
            let color = match hint.severity {
                Severity::Limit => LIMIT,
                Severity::Note => NOTE,
            };
            ui.add_space(2.0);
            ui.label(RichText::new(&hint.title).strong().color(color));
            ui.label(&hint.detail);
        }
    });
}
