//! The "Units" tab: per-unit heatmaps of one metric, as a chip snapshot and over time.

use std::hash::{Hash, Hasher};

use eframe::egui::{self, RichText, Ui};

use crate::app::si;
use crate::heatmap::{self, Timeline, format_value};
use crate::model::Run;
use crate::selection::Selection;
use crate::units::{self, Kind, Metric};

pub struct UnitsView {
    pub metric: Metric,
    timeline: Timeline,
}

impl Default for UnitsView {
    fn default() -> Self {
        Self { metric: Metric::TpIpc, timeline: Timeline::default() }
    }
}

impl UnitsView {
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
            let grid = heatmap::grid(ui, rows, cols, &values, range, max_cell);
            ui.add_space(4.0);
            heatmap::legend(ui, range, metric.unit());
            grid
        });
        let (response, hovered) = block.inner;
        crate::snapshot::menu(ui, &response, block.response.rect, &format!("{} heatmap", metric.label()));
        if let Some(i) = hovered {
            response.on_hover_ui_at_pointer(|ui| {
                ui.strong(units::unit_name(kind, hello, i));
                ui.label(value_text(values[i], metric));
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

pub fn value_text(value: Option<f32>, metric: Metric) -> String {
    match value {
        Some(v) => format!("{} {}", format_value(v), metric.unit()),
        None => "no data (no accesses)".to_owned(),
    }
}
