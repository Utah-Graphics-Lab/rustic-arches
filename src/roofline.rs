//! Hierarchical roofline for the Summary tab: chip-wide throughput against work per byte read from
//! the L1d$, the L2$ and DRAM, one chart per level side by side, each under that level's bandwidth
//! roof and the chip's compute roof. Work is floating-point operations (GFLOP/s) or,
//! switched in the header, every instruction issued (GIPS). Drawn on log–log axes (egui_plot has
//! none, so the plot works in log10 coordinates and labels the decades).

use eframe::egui::epaint::TextShape;
use eframe::egui::{Align2, Color32, FontId, Id, RichText, Ui, vec2};
use egui_plot::{GridInput, GridMark, HoverPosition, Line, MarkerShape, Plot, PlotBounds, PlotPoint, PlotPoints, PlotTransform, Points};
use serde::{Deserialize, Serialize};

use crate::app::series_color;
use crate::model::Baseline;
use crate::protocol::Hello;
use crate::units::Sample;

const ROOF: Color32 = Color32::from_rgb(200, 200, 200);

/// What the roofline counts as work.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
enum Work {
    Flops,
    Instructions,
}

impl Work {
    /// Throughput unit.
    fn rate(self) -> &'static str {
        match self {
            Work::Flops => "GFLOP/s",
            Work::Instructions => "GIPS",
        }
    }

    /// Intensity unit.
    fn per_byte(self) -> &'static str {
        match self {
            Work::Flops => "FLOP/B",
            Work::Instructions => "inst/B",
        }
    }

    fn roof(self) -> &'static str {
        match self {
            Work::Flops => "Peak FP",
            Work::Instructions => "Issue rate",
        }
    }

    /// Work one instruction of a type does: FLOPs per instruction, or 1 for every instruction.
    /// FMAs count twice; compares, sign injection, min/max and conversions are not arithmetic, and
    /// custom instructions (e.g. BARYINT3) do an unknown amount, so they count as none.
    fn per_instruction(self, instr: &str) -> u64 {
        match self {
            Work::Instructions => 1,
            Work::Flops => match instr {
                "FFMAD" => 2,
                "FADD" | "FMUL" | "FDIV" | "FSQRT" | "FRCP" => 1,
                _ => 0,
            },
        }
    }

    /// Most work a TP can do in a cycle: one instruction, which for FLOPs is an FMA. (FADD, FMUL and
    /// FFMAD run in every TP; only FDIV and FSQRT go to the TM's shared SFU.)
    fn peak_per_tp_cycle(self) -> f64 {
        match self {
            Work::Flops => 2.0,
            Work::Instructions => 1.0,
        }
    }
}

/// A memory level's bandwidth roof, and where the run sits against it.
#[derive(Debug, PartialEq)]
struct Level {
    name: &'static str,
    /// Peak read bandwidth in GB/s, chip-wide; `None` when the stream does not give it.
    bandwidth: Option<f64>,
    /// Work per byte read from this level; `None` when nothing was read or done.
    intensity: Option<f64>,
}

#[derive(Debug, PartialEq)]
struct Roofline {
    work: Work,
    /// Billions of work units per second of simulated time, chip-wide.
    rate: f64,
    /// The compute roof, in the same unit.
    peak: f64,
    levels: Vec<Level>,
}

impl Roofline {
    /// Throughput a level's bandwidth allows at an intensity, capped by the compute roof.
    fn attainable(&self, bandwidth: f64, intensity: f64) -> f64 {
        (bandwidth * intensity).min(self.peak)
    }

    /// Intensity at which a bandwidth roof meets the compute roof.
    fn ridge(&self, bandwidth: f64) -> f64 {
        self.peak / bandwidth
    }
}

fn roofline(s: &Sample, hello: &Hello, work: Work) -> Option<Roofline> {
    if hello.core_clock_hz <= 0.0 {
        return None;
    }
    let giga_cycles_per_s = hello.core_clock_hz / 1e9;
    let done: u64 = hello.instr_types.iter().zip(&s.chip.issued).map(|(t, &n)| n * work.per_instruction(t)).sum();
    let tps = (hello.num_tms as f64 * hello.num_tps as f64).max(1.0);
    let l = s.logs;
    // Arches gives peaks per core cycle, summed over each level's units
    let sources = [
        ("L1d$", &l.l1d.bytes_read, hello.l1d.peak_bytes_per_cycle),
        ("L2$", &l.l2.bytes_read, hello.l2.peak_bytes_per_cycle),
        ("DRAM", &l.dram.bytes_read, hello.dram.peak_bytes_per_cycle),
    ];
    let levels = sources
        .into_iter()
        .filter(|(_, bytes, peak)| !bytes.is_empty() || *peak > 0.0)
        .map(|(name, bytes, peak)| {
            let bytes: u64 = bytes.iter().sum();
            Level {
                name,
                bandwidth: (peak > 0.0).then(|| peak * giga_cycles_per_s),
                intensity: (bytes > 0 && done > 0).then(|| done as f64 / bytes as f64),
            }
        })
        .collect();
    Some(Roofline {
        work,
        rate: done as f64 / s.cycles.max(1) as f64 * giga_cycles_per_s,
        peak: tps * work.peak_per_tp_cycle() * giga_cycles_per_s,
        levels,
    })
}

/// A dot on the plot and what hovering it says.
struct Dot {
    level: &'static str,
    at: [f64; 2],
    text: String,
}

fn dots(r: &Roofline, title: &str) -> Vec<Dot> {
    r.levels
        .iter()
        .filter_map(|level| {
            let intensity = level.intensity?;
            let name = level.name;
            let mut text = format!("{title} · {name}\n{} {} · {} {}", number(intensity), r.work.per_byte(), number(r.rate), r.work.rate());
            let read = r.rate / intensity;
            text += &match level.bandwidth {
                Some(b) => format!("\n{name} read: {} GB/s ({:.1}% of peak)", number(read), 100.0 * read / b),
                None => format!("\n{name} read: {} GB/s", number(read)),
            };
            text += &format!("\nCompute: {:.1}% of peak", 100.0 * r.rate / r.peak);
            if let Some(b) = level.bandwidth {
                let bound = if intensity < r.ridge(b) { format!("{name}-bandwidth-bound") } else { "compute-bound".to_owned() };
                text += &format!("\n{:.1}% of the roof here ({bound})", 100.0 * r.rate / r.attainable(b, intensity));
            }
            Some(Dot { level: name, at: [intensity.log10(), r.rate.log10()], text })
        })
        .collect()
}

/// `s`: the intervals on view; `baseline`: a whole run compared against, drawn as hollow dots.
pub fn show(ui: &mut Ui, s: &Sample, hello: &Hello, baseline: Option<&Baseline>, width: f32) {
    let id = Id::new("roofline-work");
    let mut work = ui.data_mut(|d| *d.get_persisted_mut_or(id, Work::Flops));
    ui.horizontal(|ui| {
        ui.label(RichText::new("Roofline").strong());
        ui.add_space(8.0);
        ui.selectable_value(&mut work, Work::Flops, "FLOPs").on_hover_text("Floating-point operations: FMA counts 2; add, multiply, divide, square root and reciprocal 1 each");
        ui.selectable_value(&mut work, Work::Instructions, "Instructions").on_hover_text("Every instruction issued");
    });
    ui.data_mut(|d| d.insert_persisted(id, work));

    let Some(r) = roofline(s, hello, work) else { return };
    let base = baseline.and_then(|b| b.run.units.whole_run().and_then(|s| roofline(&s, &b.run.hello, work)));
    let mine = dots(&r, "This run");
    let theirs = base.as_ref().map(|b| dots(b, "Baseline (whole run)")).unwrap_or_default();

    ui.small(match work {
        Work::Flops => "Floating-point operations per second against FLOPs per byte read from each level, one chart per level. The slanted roof is the level's peak read bandwidth, the flat one peak FP throughput (an FMA per TP per cycle). Left of the ridge, the level's bandwidth caps throughput; right of it, the FP units do. Custom instructions such as BARYINT3 do floating-point work Arches does not break out, so they count as none. A hollow dot is the baseline's whole run.",
        Work::Instructions => "Instructions issued per second against instructions per byte read from each level, one chart per level. The slanted roof is the level's peak read bandwidth, the flat one the issue rate (one instruction per TP per cycle). Left of the ridge, the level's bandwidth caps throughput; right of it, the issue rate does. A hollow dot is the baseline's whole run.",
    });
    if mine.is_empty() {
        ui.small(format!("Nothing to place: no {} or no memory reads in the intervals on view.", if work == Work::Flops { "FLOPs" } else { "instructions" }));
    }

    // one height for every chart, so the dots line up across the row
    let top = r.peak.log10();
    let y_lo = mine.iter().chain(&theirs).map(|d| d.at[1]).fold(top - 3.0, |lo, y| lo.min(y - 0.3)).floor().max(top - 8.0);
    let y = (y_lo, top + 0.4);
    let levels: Vec<&Level> = r.levels.iter().filter(|l| l.bandwidth.is_some() || mine.iter().any(|d| d.level == l.name)).collect();
    let gap = ui.spacing().item_spacing.x;
    let panel = (width - gap * (levels.len().max(1) - 1) as f32) / levels.len().max(1) as f32;
    // a decade or so around each chart's dots and ridge point, every chart as many decades wide so
    // the roofs slope alike
    let charts: Vec<(&Level, Vec<&Dot>, Vec<&Dot>, (f64, f64))> = levels
        .into_iter()
        .filter_map(|level| {
            let on = |d: &&Dot| d.level == level.name;
            let mine: Vec<&Dot> = mine.iter().filter(on).collect();
            let theirs: Vec<&Dot> = theirs.iter().filter(on).collect();
            let ridge = level.bandwidth.map(|b| r.ridge(b).log10());
            let xs = mine.iter().chain(&theirs).map(|d| d.at[0]).chain(ridge);
            let (lo, hi) = xs.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| (lo.min(x), hi.max(x)));
            lo.is_finite().then(|| (level, mine, theirs, ((lo - 0.5).floor(), (hi + 0.5).ceil())))
        })
        .collect();
    let decades = charts.iter().map(|c| c.3.1 - c.3.0).fold(0.0, f64::max);
    ui.horizontal_top(|ui| {
        for (level, mine, theirs, (lo, hi)) in &charts {
            // widened on the right, then a little past the last decade so its label is not cut off
            let extra = decades - (hi - lo);
            let x = (lo - (extra / 2.0).floor(), hi + (extra / 2.0).ceil() + 0.08);
            ui.vertical(|ui| level_chart(ui, &r, level, mine, theirs, panel, x, y));
        }
    });
    ui.add_space(8.0);
}

/// One level's roofline: its bandwidth roof, the compute roof, and its dots. `x` and `y`: the
/// ranges shown, in log10 coordinates.
#[allow(clippy::too_many_arguments)]
fn level_chart(ui: &mut Ui, r: &Roofline, level: &Level, mine: &[&Dot], theirs: &[&Dot], width: f32, (x_lo, x_hi): (f64, f64), (y_lo, y_hi): (f64, f64)) {
    let work = r.work;
    let name = level.name;
    let color = series_color(name);
    ui.label(RichText::new(name).strong().color(color));

    let ridge = level.bandwidth.map(|b| r.ridge(b).log10());
    let top = r.peak.log10();

    let plot = Plot::new(("roofline", name))
        .width(width)
        .height(300.0)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .x_axis_label(match work {
            Work::Flops => format!("FLOPs per {name} byte"),
            Work::Instructions => format!("Instructions per {name} byte"),
        })
        .y_axis_label(work.rate())
        .x_grid_spacer(decades)
        .y_grid_spacer(decades)
        .x_axis_formatter(|mark, _| decade_label(mark))
        .y_axis_formatter(|mark, _| decade_label(mark))
        .label_formatter(|pos| match pos {
            HoverPosition::NearDataPoint { plot_name, position, .. } => {
                let at = [position.x, position.y];
                if let Some(d) = mine.iter().chain(theirs).find(|d| d.at == at) {
                    return Some(d.text.clone());
                }
                match level.bandwidth.filter(|_| *plot_name == name) {
                    Some(b) => Some(format!("{name} roof: {} GB/s", number(b))),
                    None => Some(format!("{} roof: {} {}", work.roof(), number(r.peak), work.rate())),
                }
            }
            HoverPosition::Elsewhere { position } => Some(format!(
                "{} {}\n{} {}",
                number(10f64.powf(position.x)),
                work.per_byte(),
                number(10f64.powf(position.y)),
                work.rate()
            )),
        })
        .show(ui, |plot| {
            plot.set_plot_bounds(PlotBounds::from_min_max([x_lo, y_lo], [x_hi, y_hi]));
            if let (Some(b), Some(ridge)) = (level.bandwidth, ridge) {
                plot.line(Line::new(name, PlotPoints::new(vec![[x_lo, b.log10() + x_lo], [ridge, top]])).color(color).width(2.0));
            }
            let left = ridge.map_or(x_lo, |r| r.max(x_lo));
            plot.line(Line::new(work.roof(), PlotPoints::new(vec![[left, top], [x_hi, top]])).color(ROOF).width(2.0));
            for d in theirs {
                plot.points(Points::new("Baseline", vec![d.at]).color(color).shape(MarkerShape::Circle).filled(false).radius(6.0));
            }
            for d in mine {
                plot.points(Points::new("This run", vec![d.at]).color(color).shape(MarkerShape::Circle).filled(true).radius(6.0));
            }
        });
    label_roofs(ui, &plot.transform, r, level, (x_lo, y_lo, x_hi));
    crate::snapshot::menu(ui, &plot.response, plot.response.rect, &format!("Roofline {name}"));
}

/// Writes the level's bandwidth along its roof, just above where it comes into view, and the
/// compute roof's value over it. Painted over the plot, since its text cannot turn.
fn label_roofs(ui: &Ui, transform: &PlotTransform, r: &Roofline, level: &Level, (x_lo, y_lo, x_hi): (f64, f64, f64)) {
    let painter = ui.painter_at(*transform.frame());
    let font = FontId::proportional(12.0);
    let top = r.peak.log10();
    let at = transform.position_from_point(&PlotPoint::new(x_hi, top)) + vec2(-8.0, -4.0);
    painter.text(at, Align2::RIGHT_BOTTOM, format!("{} · {} {}", r.work.roof(), number(r.peak), r.work.rate()), font.clone(), ROOF);

    let Some(b) = level.bandwidth else { return };
    let screen = |x: f64| transform.position_from_point(&PlotPoint::new(x, b.log10() + x));
    let (start, along) = (screen((y_lo - b.log10()).max(x_lo) + 0.1), screen(r.ridge(b).log10()));
    let color = series_color(level.name);
    let galley = painter.layout_no_wrap(format!("{} GB/s", number(b)), font, color);
    if galley.size().x + 8.0 > (along - start).length() {
        return;
    }
    // rotated about its top-left corner, so that corner goes a line's height above the roof
    let dir = (along - start).normalized();
    let pos = start + vec2(dir.y, -dir.x) * (galley.size().y + 1.0);
    painter.add(TextShape::new(pos, galley, color).with_angle(dir.y.atan2(dir.x)));
}

/// Grid lines at whole decades (thick) and at 2…9 in between (thin), in log10 coordinates.
fn decades(input: GridInput) -> Vec<GridMark> {
    let (lo, hi) = input.bounds;
    let mut marks = Vec::new();
    for decade in lo.floor() as i32..=hi.ceil() as i32 {
        let d = decade as f64;
        marks.push(GridMark { value: d, step_size: 1.0 });
        for k in 2..10 {
            marks.push(GridMark { value: d + (k as f64).log10(), step_size: 0.1 });
        }
    }
    marks.retain(|m| (lo..=hi).contains(&m.value));
    marks
}

/// Labels only the decades: "0.01", "1", "100".
fn decade_label(mark: GridMark) -> String {
    if mark.step_size < 1.0 || (mark.value - mark.value.round()).abs() > 1e-9 {
        return String::new();
    }
    number(10f64.powf(mark.value.round()))
}

/// Three significant figures, without an exponent across the range a roofline spans.
fn number(v: f64) -> String {
    if v >= 100.0 {
        format!("{v:.0}")
    } else if v >= 1.0 {
        format!("{v:.3}").trim_end_matches('0').trim_end_matches('.').to_owned()
    } else if v > 0.0 {
        let decimals = (2.0 - v.log10().floor()) as usize;
        format!("{v:.decimals$}").trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        "0".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{UnitCacheLogs, UnitDramLogs, UnitLogs};
    use crate::units::{ChipLog, UnitHistory};

    #[test]
    fn places_each_level_under_its_roof() {
        let mut hello = Hello { core_clock_hz: 2e9, num_tms: 2, num_tps: 2, ..Default::default() };
        hello.instr_types = ["LOAD", "FFMAD", "FADD", "FCMP"].map(String::from).to_vec();
        hello.l1d.peak_bytes_per_cycle = 64.0;
        hello.dram.peak_bytes_per_cycle = 4.0;
        let logs = UnitLogs {
            l1d: UnitCacheLogs { hits: vec![1, 1], bytes_read: vec![600, 200], ..Default::default() },
            dram: UnitDramLogs { bytes_read: vec![400], ..Default::default() },
            ..Default::default()
        };
        let mut history = UnitHistory::default();
        history.push(100, 100, logs, &[50, 50, 50, 50], ChipLog { issued: vec![100, 40, 20, 40], ..Default::default() });
        let s = history.whole_run().unwrap();

        let r = roofline(&s, &hello, Work::Instructions).unwrap();
        assert_eq!((r.rate, r.peak), (4.0, 8.0), "2 IPC at 2 GHz; one instruction per TP per cycle");
        assert_eq!(
            r.levels,
            [
                Level { name: "L1d$", bandwidth: Some(128.0), intensity: Some(0.25) },
                Level { name: "DRAM", bandwidth: Some(8.0), intensity: Some(0.5) },
            ],
            "no L2 counters or peak; 200 inst over 800 L1d$ bytes and 400 DRAM bytes"
        );
        assert_eq!(r.ridge(8.0), 1.0);
        assert_eq!(r.attainable(8.0, 0.5), 4.0, "DRAM allows exactly the throughput achieved");
        assert_eq!(r.attainable(128.0, 0.25), 8.0, "the L1d$ allows more than the issue rate");

        let f = roofline(&s, &hello, Work::Flops).unwrap();
        assert_eq!(f.levels[1].intensity, Some(0.25), "40 FMAs × 2 + 20 adds = 100 FLOPs; loads and compares do none");
        assert_eq!((f.rate, f.peak), (2.0, 16.0), "1 FLOP/cycle at 2 GHz; an FMA per TP per cycle");
    }

    #[test]
    fn labels_decades() {
        assert_eq!(decade_label(GridMark { value: -2.0, step_size: 1.0 }), "0.01");
        assert_eq!(decade_label(GridMark { value: 2.0, step_size: 1.0 }), "100");
        assert_eq!(decade_label(GridMark { value: 0.30103, step_size: 0.1 }), "");
        assert_eq!(number(0.0123456), "0.0123");
        assert_eq!(number(12.5), "12.5");
    }
}
