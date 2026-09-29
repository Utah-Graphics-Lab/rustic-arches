//! The "Units" tab: per-unit heatmaps of one metric, as a chip snapshot and over time.

use std::hash::{Hash, Hasher};

use eframe::egui::{self, RichText, Ui};

use crate::app::si;
use crate::heatmap::{self, Timeline, format_value};
use crate::model::Run;
use crate::units::{self, Kind, Metric};

pub struct UnitsView {
    metric: Metric,
    whole_run: bool,
    selected: usize,
    follow: bool,
    timeline: Timeline,
}

impl Default for UnitsView {
    fn default() -> Self {
        Self { metric: Metric::TpIpc, whole_run: false, selected: 0, follow: true, timeline: Timeline::default() }
    }
}

impl UnitsView {
    pub fn show(&mut self, ui: &mut Ui, run: &Run) {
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
        if self.follow || self.selected >= n {
            self.selected = n - 1;
        }

        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("unit-metric").selected_text(self.metric.label()).width(260.0).show_ui(ui, |ui| {
                for metric in Metric::ALL.into_iter().filter(|m| m.available(hello)) {
                    ui.selectable_value(&mut self.metric, metric, metric.label());
                }
            });
            ui.separator();
            ui.selectable_value(&mut self.whole_run, false, "Interval");
            ui.selectable_value(&mut self.whole_run, true, "Whole run");
            if !self.whole_run {
                ui.separator();
                let slider = ui.add(egui::Slider::new(&mut self.selected, 0..=n - 1).show_value(false));
                if slider.changed() {
                    self.follow = self.selected == n - 1;
                }
                ui.checkbox(&mut self.follow, "Follow live");
                let interval = &history.intervals[self.selected];
                ui.label(format!("cycles {}–{}", si((interval.cycle - interval.cycles) as f64), si(interval.cycle as f64)));
            }
        });
        ui.add_space(6.0);

        let metric = self.metric;
        let kind = metric.kind();
        let range = metric.fixed_range().unwrap_or_else(|| {
            let max = (0..n)
                .filter_map(|i| history.sample(i))
                .flat_map(|s| metric.row_values(&s, hello))
                .flatten()
                .fold(0.0f32, f32::max);
            (0.0, if max > 0.0 { max } else { 1.0 })
        });

        // snapshot
        let sample = if self.whole_run { history.whole_run() } else { history.sample(self.selected) };
        let Some(sample) = sample else { return };
        let values = metric.values(&sample, hello);
        let (rows, cols) = units::grid(kind, hello, values.len());
        let span = if self.whole_run { "whole run".to_owned() } else { format!("interval ending at cycle {}", si(history.intervals[self.selected].cycle as f64)) };
        ui.label(RichText::new(format!("{} — {span}", metric.label())).strong());
        ui.small(match kind {
            Kind::Tp => "one row per TM, one cell per TP",
            Kind::Tm => "one cell per TM, one row per shared L2",
            Kind::L2 => "one cell per L2",
            Kind::Partition => "one cell per memory partition",
        });
        let max_cell = match kind {
            // small enough that the timeline below stays on screen with 64 × 64 TPs
            Kind::Tp => 7.0,
            Kind::Tm => 40.0,
            Kind::L2 | Kind::Partition => 56.0,
        };
        let (response, hovered) = heatmap::grid(ui, rows, cols, &values, range, max_cell);
        if let Some(i) = hovered {
            response.on_hover_ui_at_pointer(|ui| {
                ui.strong(units::unit_name(kind, hello, i));
                ui.label(value_text(values[i], metric));
            });
        }
        ui.add_space(4.0);
        heatmap::legend(ui, range, metric.unit());

        // timeline
        ui.add_space(12.0);
        ui.label(RichText::new(format!("{} over time", metric.label())).strong());
        ui.small(match kind {
            Kind::Tp => "one row per TM (average of its TPs), one column per logging interval · click to select an interval",
            _ => "one row per unit, one column per logging interval · click to select an interval",
        });
        let timeline_rows = metric.row_values(&history.sample(0).expect("n > 0"), hello).len();
        let mut hasher = std::hash::DefaultHasher::new();
        metric.hash(&mut hasher);
        let marker = (!self.whole_run).then_some(self.selected);
        let timeline = self.timeline.show(ui, hasher.finish(), timeline_rows, n, range, marker, |i| {
            history.sample(i).map(|s| metric.row_values(&s, hello)).unwrap_or_default()
        });
        ui.horizontal(|ui| {
            ui.small("cycle 0");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.small(format!("cycle {}", si(history.intervals[n - 1].cycle as f64)));
            });
        });

        if let Some(col) = timeline.picked {
            self.selected = col;
            self.follow = col == n - 1;
            self.whole_run = false;
        }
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

fn value_text(value: Option<f32>, metric: Metric) -> String {
    match value {
        Some(v) => format!("{} {}", format_value(v), metric.unit()),
        None => "no data (no accesses)".to_owned(),
    }
}
