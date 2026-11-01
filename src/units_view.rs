//! The "Units" tab: per-unit heatmaps of one metric, as a chip snapshot and over time.

use std::hash::{Hash, Hasher};

use eframe::egui::{self, RichText, Ui};

use crate::analysis;
use crate::app::si;
use crate::heatmap::{self, Timeline, format_value};
use crate::model::Run;
use crate::selection::Selection;
use crate::units::{self, Kind, Metric};

pub struct UnitsView {
    pub metric: Metric,
    /// Outline the units far from the chip median.
    pub mark_outliers: bool,
    timeline: Timeline,
}

impl Default for UnitsView {
    fn default() -> Self {
        Self { metric: Metric::TpIpc, mark_outliers: true, timeline: Timeline::default() }
    }
}

impl UnitsView {
    /// For a new run: forgets the cached timeline, keeps the choices.
    pub fn reset(&mut self) {
        self.timeline = Timeline::default();
    }

    pub fn show(&mut self, ui: &mut Ui, run: &Run, selection: &mut Selection) {
        let hello = &run.hello;
        let history = &run.units;
        let n = history.intervals.len();
        if n == 0 {
            ui.label("No per-unit data yet. Per-unit counters need an Arches build from the live-stream branch that streams them.");
            return;
        }
        if !self.metric.available(hello) {
            self.metric = Metric::TpIpc;
        }
        selection.update(history);

        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("unit-metric").selected_text(self.metric.label()).width(260.0).show_ui(ui, |ui| {
                for metric in Metric::ALL.into_iter().filter(|m| m.available(hello)) {
                    ui.selectable_value(&mut self.metric, metric, metric.label());
                }
            });
            ui.separator();
            selection.controls(ui, history);
            ui.separator();
            ui.checkbox(&mut self.mark_outliers, "Mark outliers").on_hover_text(format!(
                "Outline the units more than {} median absolute deviations (scaled like standard deviations) from the chip median of the metric, and at least 5% of the color scale away",
                analysis::OUTLIER_Z
            ));
        });
        ui.add_space(6.0);

        let metric = self.metric;
        let kind = metric.kind();
        let range = units::range(metric, history, hello);

        // snapshot
        let Some(sample) = selection.sample(history) else { return };
        let values = metric.values(&sample, hello);
        let (rows, cols) = units::grid(kind, hello, values.len());
        let max_cell = match kind {
            // small enough that the timeline below stays on screen with 64 × 64 TPs
            Kind::Tp => 7.0,
            Kind::Tm => 40.0,
            Kind::L2 | Kind::Partition => 56.0,
        };
        // one block so a PNG of the heatmap takes in its title and color scale
        let block = ui.vertical(|ui| {
            ui.label(RichText::new(format!("{} — {}", metric.label(), selection.describe(history))).strong());
            ui.small(match kind {
                Kind::Tp => "one row per TM, one cell per TP",
                Kind::Tm => "one cell per TM, one row per shared L2",
                Kind::L2 => "one cell per L2",
                Kind::Partition => "one cell per memory partition",
            });
            // at least 5% of the color scale from the median, or the difference would not show
            let outliers = if self.mark_outliers { analysis::outliers(&values, 0.05 * (range.1 - range.0)) } else { Vec::new() };
            let marked: Vec<usize> = outliers.iter().map(|&(i, _)| i).collect();
            let grid = heatmap::grid(ui, rows, cols, &values, range, max_cell, &marked);
            ui.add_space(4.0);
            heatmap::legend(ui, range, metric.unit());
            if self.mark_outliers {
                outlier_list(ui, &outliers, &values, metric, |i| units::unit_name(kind, hello, i));
            }
            (grid, outliers)
        });
        let ((response, hovered), outliers) = block.inner;
        crate::snapshot::menu(ui, &response, block.response.rect, &format!("{} heatmap", metric.label()));
        if let Some(i) = hovered {
            response.on_hover_ui_at_pointer(|ui| {
                ui.strong(units::unit_name(kind, hello, i));
                ui.label(value_text(values[i], metric));
                if let Some(&(_, z)) = outliers.iter().find(|&&(o, _)| o == i) {
                    ui.colored_label(heatmap::MARKED, deviation(z));
                }
            });
        }

        // timeline
        ui.add_space(12.0);
        // one block so a PNG of the timeline takes in its title and cycle labels
        let block = ui.vertical(|ui| {
            ui.label(RichText::new(format!("{} over time", metric.label())).strong());
            ui.small(match kind {
                Kind::Tp => "one row per TM (average of its TPs), one column per logging interval · click to select an interval, shift-click or shift-drag for a range",
                _ => "one row per unit, one column per logging interval · click to select an interval, shift-click or shift-drag for a range",
            });
            let timeline_rows = metric.row_values(&history.sample(0).expect("n > 0"), hello).len();
            let mut hasher = std::hash::DefaultHasher::new();
            metric.hash(&mut hasher);
            let marker = selection.intervals();
            let timeline = self.timeline.show(ui, hasher.finish(), timeline_rows, n, range, marker, |i| {
                history.sample(i).map(|s| metric.row_values(&s, hello)).unwrap_or_default()
            });
            ui.horizontal(|ui| {
                ui.small("cycle 0");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.small(format!("cycle {}", si(history.intervals[n - 1].cycle as f64)));
                });
            });
            timeline
        });
        let timeline = block.inner;

        let rect = timeline.response.rect;
        crate::snapshot::menu(ui, &timeline.response, block.response.rect, &format!("{} timeline", metric.label()));
        selection.pointer(ui, &timeline.response, n, |x| ((x - rect.left()) / rect.width() * n as f32).clamp(0.0, (n - 1) as f32) as usize);
        if let Some((row, col)) = timeline.hovered {
            let value = history.sample(col).and_then(|s| metric.row_values(&s, hello).get(row).copied().flatten());
            let cycle = history.intervals[col].cycle;
            timeline.response.on_hover_ui_at_pointer(|ui| {
                ui.strong(units::row_name(kind, hello, row));
                ui.label(format!("interval ending at cycle {}", si(cycle as f64)));
                ui.label(value_text(value, metric));
            });
        }
    }
}

/// Shows the units farthest from the median under the heatmap.
fn outlier_list(ui: &mut Ui, outliers: &[(usize, f32)], values: &[Option<f32>], metric: Metric, name: impl Fn(usize) -> String) {
    const SHOWN: usize = 8;
    if outliers.is_empty() {
        ui.weak("No outliers: every unit is close to the chip median.");
        return;
    }
    let more = outliers.len().saturating_sub(SHOWN);
    let heading = match outliers.len() {
        1 => "1 outlier, outlined:".to_owned(),
        n if more > 0 => format!("{n} outliers, outlined. The farthest from the chip median:"),
        n => format!("{n} outliers, outlined:"),
    };
    ui.colored_label(heatmap::MARKED, heading);
    for &(i, z) in outliers.iter().take(SHOWN) {
        ui.small(format!("{}: {} ({})", name(i), value_text(values[i], metric), deviation(z)));
    }
}

/// e.g. "4.2× the typical spread below the chip median" (a robust z-score).
fn deviation(z: f32) -> String {
    let side = if z < 0.0 { "below" } else { "above" };
    format!("{:.1}× the typical spread {side} the chip median", z.abs())
}

pub fn value_text(value: Option<f32>, metric: Metric) -> String {
    match value {
        Some(v) => format!("{} {}", format_value(v), metric.unit()),
        None => "no data (no accesses)".to_owned(),
    }
}
