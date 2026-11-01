//! Which logging interval, or range of intervals, the views show, and moving through them:
//! pointer picking, keyboard stepping and timed playback. Shared by every tab and the scrubber.

use std::ops::RangeInclusive;

use eframe::egui::{self, Key, Response, Ui};

use crate::app::si;
use crate::units::{Sample, UnitHistory, UnitTotals};

pub struct Selection {
    pub whole_run: bool,
    /// The interval shown, or the end of a range that moves.
    pub selected: usize,
    /// The fixed end of a range picked with shift; the views show everything between it and `selected`.
    pub anchor: Option<usize>,
    pub follow: bool,
    pub playing: bool,
    /// Playback speed in intervals per second.
    pub speed: f32,
    /// Fraction of an interval carried between frames while playing.
    elapsed: f32,
    /// Counters summed over `range()`, so a range is only summed when it changes.
    summed: Option<(RangeInclusive<usize>, UnitTotals)>,
}

impl Default for Selection {
    fn default() -> Self {
        Self { whole_run: false, selected: 0, anchor: None, follow: true, playing: false, speed: 10.0, elapsed: 0.0, summed: None }
    }
}

impl Selection {
    /// Clamps to the available intervals, follows the latest one when asked to, and sums the range if it changed.
    pub fn update(&mut self, history: &UnitHistory) {
        let n = history.intervals.len();
        if n > 0 && (self.follow || self.selected >= n) {
            self.selected = n - 1;
        }
        self.anchor = self.anchor.filter(|&a| a < n);
        let range = self.range();
        if self.summed.as_ref().map(|s| &s.0) != range.as_ref() {
            self.summed = range.map(|r| (r.clone(), history.sum(r)));
        }
    }

    /// The intervals of a range selection, or `None` for one interval or the whole run.
    pub fn range(&self) -> Option<RangeInclusive<usize>> {
        let anchor = self.anchor.filter(|&a| a != self.selected && !self.whole_run)?;
        Some(anchor.min(self.selected)..=anchor.max(self.selected))
    }

    /// The selected intervals: one, a range, or `None` for the whole run.
    pub fn intervals(&self) -> Option<RangeInclusive<usize>> {
        match self.range() {
            Some(range) => Some(range),
            None => (!self.whole_run).then_some(self.selected..=self.selected),
        }
    }

    /// `(start, end)` cycles of the selected intervals, or `None` for the whole run.
    pub fn cycles(&self, history: &UnitHistory) -> Option<(u64, u64)> {
        let range = self.intervals()?;
        let first = history.intervals.get(*range.start())?;
        let last = history.intervals.get(*range.end())?;
        Some((first.cycle - first.cycles, last.cycle))
    }

    pub fn sample<'a>(&'a self, history: &'a UnitHistory) -> Option<Sample<'a>> {
        if self.whole_run {
            return history.whole_run();
        }
        match (&self.summed, self.range()) {
            (Some((summed, totals)), Some(range)) if *summed == range => totals.sample(),
            _ => history.sample(self.selected),
        }
    }

    /// Selects interval `index`. With `extend`, the range keeps its fixed end, or starts at the current interval.
    pub fn pick(&mut self, index: usize, n: usize, extend: bool) {
        if n == 0 {
            return;
        }
        let index = index.min(n - 1);
        self.anchor = if extend { Some(self.anchor.unwrap_or(self.selected)) } else { None };
        self.selected = index;
        self.follow = index == n - 1;
        self.whole_run = false;
    }

    /// Click or drag picks the interval under the pointer; shift-click extends the range to it,
    /// shift-drag selects the intervals dragged over. `index_at` maps a screen x to an interval.
    pub fn pointer(&mut self, ui: &Ui, response: &Response, n: usize, index_at: impl Fn(f32) -> usize) {
        // the release frame is skipped: shift is often let go just before the button, which would drop the range
        // primary only: a right click opens the Save as PNG menu
        let primary = ui.input(|i| i.pointer.primary_down());
        let Some(pos) = response.interact_pointer_pos().filter(|_| n > 0 && primary && response.is_pointer_button_down_on()) else { return };
        // shift counts when the press starts, and holds for the whole drag
        let shift = if ui.input(|i| i.pointer.any_pressed()) {
            let shift = ui.input(|i| i.modifiers.shift);
            ui.data_mut(|d| d.insert_temp(response.id, shift));
            shift
        } else {
            ui.data(|d| d.get_temp(response.id)).unwrap_or(false)
        };
        if shift
            && response.drag_started()
            && let Some(origin) = ui.input(|i| i.pointer.press_origin())
        {
            self.pick(index_at(origin.x), n, false);
        }
        self.pick(index_at(pos.x), n, shift);
    }

    /// ←/→ step one interval (with shift, extend the range), Home goes to the first interval,
    /// End back to live, Space plays or pauses. Ignored while a widget has keyboard focus.
    pub fn keys(&mut self, ctx: &egui::Context, n: usize) {
        if n == 0 || ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let (shift, left, right, home, end, space) = ctx.input(|i| {
            let pressed = |key| i.key_pressed(key);
            (i.modifiers.shift, pressed(Key::ArrowLeft), pressed(Key::ArrowRight), pressed(Key::Home), pressed(Key::End), pressed(Key::Space))
        });
        if left {
            self.pick(self.selected.saturating_sub(1), n, shift);
        }
        if right {
            self.pick(self.selected + 1, n, shift);
        }
        if home {
            self.pick(0, n, shift);
        }
        if end {
            self.pick(n - 1, n, shift);
        }
        if space {
            self.toggle_play(n);
        }
    }

    /// Starts or stops playback. Playing from the latest interval or the whole run starts over from the first.
    pub fn toggle_play(&mut self, n: usize) {
        if self.playing || n == 0 {
            self.playing = false;
            return;
        }
        let start = if self.whole_run || self.selected + 1 >= n { 0 } else { self.selected };
        self.pick(start, n, false);
        self.playing = true;
        self.elapsed = 0.0;
    }

    /// Moves playback on by `dt` seconds. Returns whether it is still playing; it stops at the latest interval,
    /// which leaves the views following a live run.
    pub fn advance(&mut self, dt: f32, n: usize) -> bool {
        if !self.playing || n == 0 {
            return false;
        }
        self.elapsed += dt * self.speed;
        let steps = self.elapsed.floor();
        self.elapsed -= steps;
        if steps >= 1.0 {
            self.pick(self.selected + steps as usize, n, false);
        }
        self.playing = self.selected + 1 < n;
        self.playing
    }

    /// Play/pause button and speed.
    pub fn playback_controls(&mut self, ui: &mut Ui, n: usize) {
        let (icon, hint) = if self.playing { ("⏸", "Pause (Space)") } else { ("⏵", "Play through the run (Space)") };
        if ui.add_enabled(n > 1, egui::Button::new(icon)).on_hover_text(hint).clicked() {
            self.toggle_play(n);
        }
        ui.add(egui::DragValue::new(&mut self.speed).range(1.0..=200.0).speed(0.2).max_decimals(0).suffix(" intervals/s"))
            .on_hover_text("Playback speed; drag to change");
    }

    /// Interval / whole run toggle, scrubber and follow checkbox.
    pub fn controls(&mut self, ui: &mut Ui, history: &UnitHistory) {
        let n = history.intervals.len();
        if n == 0 {
            return;
        }
        ui.selectable_value(&mut self.whole_run, false, "Interval");
        ui.selectable_value(&mut self.whole_run, true, "Whole run");
        if !self.whole_run {
            ui.separator();
            let slider = ui.add(egui::Slider::new(&mut self.selected, 0..=n - 1).show_value(false));
            if slider.changed() {
                self.follow = self.selected == n - 1;
            }
            ui.checkbox(&mut self.follow, "Follow live");
            ui.label(self.describe(history));
            if self.range().is_some() && ui.small_button("Clear range").clicked() {
                self.anchor = None;
            }
        }
    }

    pub fn describe(&self, history: &UnitHistory) -> String {
        let Some((start, end)) = self.cycles(history) else { return "whole run".to_owned() };
        match self.range() {
            Some(range) => format!("cycles {}–{} ({} intervals)", si(start as f64), si(end as f64), range.count()),
            None => format!("interval ending at cycle {}", si(end as f64)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::UnitLogs;
    use crate::units::ChipLog;

    fn history(n: usize) -> UnitHistory {
        let mut history = UnitHistory::default();
        for i in 1..=n as u64 {
            history.push(i * 100, 100, UnitLogs::default(), &[i], ChipLog::default());
        }
        history
    }

    #[test]
    fn range_sums_the_intervals_between_its_ends() {
        let history = history(5);
        let mut selection = Selection::default();
        selection.update(&history);
        selection.pick(3, 5, false);
        selection.pick(1, 5, true);
        selection.update(&history);
        assert_eq!(selection.range(), Some(1..=3));
        assert_eq!(selection.cycles(&history), Some((100, 400)));
        let sample = selection.sample(&history).unwrap();
        assert_eq!(sample.cycles, 300);
        assert_eq!(selection.describe(&history), "cycles 100–400 (3 intervals)");

        selection.pick(2, 5, false);
        assert_eq!(selection.range(), None, "a plain pick clears the range");
    }

    #[test]
    fn playback_steps_and_stops_at_the_latest_interval() {
        let history = history(5);
        let mut selection = Selection::default();
        selection.update(&history);
        selection.toggle_play(5);
        assert_eq!((selection.selected, selection.follow), (0, false), "playing from live starts over");
        assert!(selection.advance(0.25, 5), "10 intervals/s: 2.5 steps");
        assert_eq!(selection.selected, 2);
        assert!(selection.advance(0.05, 5), "the half step carried over");
        assert_eq!(selection.selected, 3);
        assert!(!selection.advance(1.0, 5));
        assert_eq!((selection.selected, selection.follow), (4, true), "back to following live");
    }
}
