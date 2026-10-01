//! The "Architecture" tab: a block diagram laid out from the topology Arches describes where it
//! constructs its units, optionally colored by live per-unit metrics.
//!
//! Layout is layered: within each container (the chip, or a group with children such as a TM),
//! blocks are placed in rows by the longest chain of links leading to them, so requests flow
//! top to bottom from the thread processors toward DRAM.

use std::collections::HashMap;

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use crate::heatmap;
use crate::model::Run;
use crate::protocol::{Hello, Topology};
use crate::units::{self, Kind, Metric};

/// A block's overlay: its metric, one value per unit, and the color scale.
type Overlaid = Option<(Metric, Vec<Option<f32>>, (f32, f32))>;
use crate::units_view::{Selection, value_text};

const PAD: f32 = 8.0;
const GAP_X: f32 = 18.0;
const GAP_Y: f32 = 34.0;
const TITLE_H: f32 = 18.0;
const SUBTITLE_H: f32 = 15.0;
const GRID_MAX: f32 = 96.0;
const MARGIN: f32 = 12.0;

#[derive(Clone, Copy, PartialEq)]
enum Overlay {
    None,
    Activity,
    HitRate,
    Stalls,
}

impl Overlay {
    const ALL: [Overlay; 4] = [Overlay::None, Overlay::Activity, Overlay::HitRate, Overlay::Stalls];

    fn label(self) -> &'static str {
        match self {
            Overlay::None => "None",
            Overlay::Activity => "Activity",
            Overlay::HitRate => "Hit rate",
            Overlay::Stalls => "MSHR stalls",
        }
    }

    fn metric(self, stats: &str) -> Option<Metric> {
        match (self, stats) {
            (Overlay::Activity, "tp") => Some(Metric::TpIpc),
            (Overlay::Activity, "l1d") => Some(Metric::L1dBandwidth),
            (Overlay::Activity, "rtc") => Some(Metric::RtRays),
            (Overlay::Activity, "l2") => Some(Metric::L2Bandwidth),
            (Overlay::Activity, "l3") => Some(Metric::L3Bandwidth),
            (Overlay::Activity, "dram") => Some(Metric::DramBandwidth),
            (Overlay::HitRate, "l1d") => Some(Metric::L1dHitRate),
            (Overlay::HitRate, "l2") => Some(Metric::L2HitRate),
            (Overlay::HitRate, "l3") => Some(Metric::L3HitRate),
            (Overlay::Stalls, "l1d") => Some(Metric::L1dStalls),
            (Overlay::Stalls, "l2") => Some(Metric::L2Stalls),
            (Overlay::Stalls, "l3") => Some(Metric::L3Stalls),
            _ => None,
        }
    }
}

pub struct DiagramView {
    overlay: Overlay,
}

impl Default for DiagramView {
    fn default() -> Self {
        Self { overlay: Overlay::Activity }
    }
}

/// Parent/child structure of the topology, by group index.
struct Graph<'a> {
    topo: &'a Topology,
    parent: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    roots: Vec<usize>,
    index: HashMap<&'a str, usize>,
}

impl<'a> Graph<'a> {
    fn new(topo: &'a Topology) -> Self {
        let index: HashMap<&str, usize> = topo.groups.iter().enumerate().map(|(i, g)| (g.id.as_str(), i)).collect();
        let parent: Vec<Option<usize>> = topo.groups.iter().map(|g| index.get(g.parent.as_str()).copied()).collect();
        let mut children = vec![Vec::new(); topo.groups.len()];
        let mut roots = Vec::new();
        for (i, p) in parent.iter().enumerate() {
            match p {
                Some(p) => children[*p].push(i),
                None => roots.push(i),
            }
        }
        Self { topo, parent, children, roots, index }
    }

    /// The ancestor of `g` (or `g` itself) that is one of `members`.
    fn lift(&self, g: usize, members: &[usize]) -> Option<usize> {
        let mut current = Some(g);
        while let Some(c) = current {
            if members.contains(&c) {
                return Some(c);
            }
            current = self.parent[c];
        }
        None
    }

    /// Units of `g` per unit of its parent, or its total count at the top level.
    fn per_parent(&self, g: usize) -> u32 {
        let count = self.topo.groups[g].count;
        match self.parent[g] {
            Some(p) => count / self.topo.groups[p].count.max(1),
            None => count,
        }
    }

    fn title(&self, g: usize) -> String {
        let group = &self.topo.groups[g];
        match self.per_parent(g) {
            1 => group.label.clone(),
            n => format!("{} ×{n}", group.label),
        }
    }

    fn subtitle(&self, g: usize) -> String {
        self.topo.groups[g].props.first().map(|(k, v)| format!("{k}: {v}")).unwrap_or_default()
    }
}

/// Where each block went, relative to the diagram origin.
struct Layout {
    rects: Vec<Option<Rect>>,
    grids: Vec<Option<(Rect, usize, usize)>>,
}

impl Layout {
    fn offset(&mut self, from: usize, delta: Vec2, graph: &Graph) {
        if let Some(r) = &mut self.rects[from] {
            *r = r.translate(delta);
        }
        if let Some((r, _, _)) = &mut self.grids[from] {
            *r = r.translate(delta);
        }
        for &c in &graph.children[from] {
            self.offset(c, delta, graph);
        }
    }
}

fn text_width(ui: &Ui, text: &str, font: FontId) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), font, Color32::WHITE).size().x
}

/// Lays out `g` with its top-left at the origin and returns its size.
fn measure(ui: &Ui, graph: &Graph, hello: &Hello, g: usize, layout: &mut Layout) -> Vec2 {
    let title_w = text_width(ui, &graph.title(g), FontId::proportional(14.0));
    let sub_w = text_width(ui, &graph.subtitle(g), FontId::proportional(11.0));
    let header = PAD + TITLE_H + SUBTITLE_H;

    let size = if graph.children[g].is_empty() {
        let group = &graph.topo.groups[g];
        let grid = units::kind_for_stats(&group.stats).map(|kind| {
            let (rows, cols) = units::grid(kind, hello, group.count as usize);
            let cell = (GRID_MAX / rows.max(cols).max(1) as f32).floor().clamp(2.0, 14.0);
            (vec2(cols as f32 * cell, rows as f32 * cell), rows, cols)
        });
        let grid_w = grid.map_or(0.0, |(s, _, _)| s.x);
        let width = title_w.max(sub_w).max(grid_w).max(90.0) + 2.0 * PAD;
        if let Some((grid_size, rows, cols)) = grid {
            let min = pos2((width - grid_size.x) / 2.0, header + 4.0);
            layout.grids[g] = Some((Rect::from_min_size(min, grid_size), rows, cols));
        }
        vec2(width, header + grid.map_or(0.0, |(s, _, _)| s.y + 4.0) + PAD)
    } else {
        let inner = arrange(ui, graph, hello, &graph.children[g], layout);
        let width = title_w.max(sub_w).max(inner.x) + 2.0 * PAD;
        let delta = vec2((width - inner.x) / 2.0, header + 6.0);
        for &c in &graph.children[g] {
            layout.offset(c, delta, graph);
        }
        vec2(width, header + 6.0 + inner.y + PAD)
    };
    layout.rects[g] = Some(Rect::from_min_size(Pos2::ZERO, size));
    size
}

/// Places `members` in rows by link depth, centered, with the first row at the origin.
fn arrange(ui: &Ui, graph: &Graph, hello: &Hello, members: &[usize], layout: &mut Layout) -> Vec2 {
    let edges: Vec<(usize, usize)> = graph
        .topo
        .links
        .iter()
        .filter_map(|l| {
            let from = graph.lift(*graph.index.get(l.from.as_str())?, members)?;
            let to = graph.lift(*graph.index.get(l.to.as_str())?, members)?;
            (from != to).then_some((from, to))
        })
        .collect();

    // longest-path layering; the iteration cap keeps an accidental cycle from hanging
    let mut level: HashMap<usize, usize> = members.iter().map(|&m| (m, 0)).collect();
    for _ in 0..members.len() {
        let mut changed = false;
        for &(a, b) in &edges {
            let next = level[&a] + 1;
            if level[&b] < next && next < members.len() {
                level.insert(b, next);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let sizes: HashMap<usize, Vec2> = members.iter().map(|&m| (m, measure(ui, graph, hello, m, layout))).collect();
    let depth = level.values().copied().max().unwrap_or(0);
    let rows: Vec<Vec<usize>> = (0..=depth).map(|d| members.iter().copied().filter(|m| level[m] == d).collect()).collect();
    let row_width = |row: &[usize]| row.iter().map(|m| sizes[m].x).sum::<f32>() + GAP_X * row.len().saturating_sub(1) as f32;
    let width = rows.iter().map(|r| row_width(r)).fold(0.0, f32::max);

    let mut y = 0.0;
    for row in rows.iter().filter(|r| !r.is_empty()) {
        let mut x = (width - row_width(row)) / 2.0;
        let height = row.iter().map(|m| sizes[m].y).fold(0.0, f32::max);
        for &m in row {
            layout.offset(m, vec2(x, y), graph);
            x += sizes[&m].x + GAP_X;
        }
        y += height + GAP_Y;
    }
    vec2(width, (y - GAP_Y).max(0.0))
}

fn link_label(map: &str, from: u32, to: u32) -> String {
    match map {
        "one" => "1 : 1".to_owned(),
        "group" => format!("{} : 1", from / to.max(1)),
        "all" => "all-to-all".to_owned(),
        _ => String::new(),
    }
}

impl DiagramView {
    pub fn show(&mut self, ui: &mut Ui, run: &Run, selection: &mut Selection) {
        let hello = &run.hello;
        let topo = &hello.topology;
        if topo.groups.is_empty() {
            ui.label("This run has no architecture description. It needs an Arches build from the live-stream branch that sends one.");
            return;
        }
        let history = &run.units;
        selection.update(history.intervals.len());

        ui.horizontal(|ui| {
            ui.label("Color by");
            for overlay in Overlay::ALL {
                ui.selectable_value(&mut self.overlay, overlay, overlay.label());
            }
            if self.overlay != Overlay::None && !history.intervals.is_empty() {
                ui.separator();
                selection.controls(ui, history);
            }
        });
        let sample = if self.overlay == Overlay::None { None } else { selection.sample(history) };
        match (self.overlay, &sample) {
            (Overlay::None, _) => ui.small("Hover a block for its configuration."),
            (_, None) => ui.small("No per-unit data yet."),
            (overlay, Some(_)) => ui.small(format!(
                "{} — {}. One cell per unit; each block uses its own scale (dark = low, bright = high), hover for values. Link width shows bandwidth used.",
                overlay.label(),
                selection.describe(history)
            )),
        };
        ui.add_space(6.0);

        let graph = Graph::new(topo);
        let n = topo.groups.len();
        let mut layout = Layout { rects: vec![None; n], grids: vec![None; n] };
        let size = arrange(ui, &graph, hello, &graph.roots, &mut layout);

        egui::ScrollArea::both().show(ui, |ui| {
            // use the full width so the diagram can be centered on wide screens
            let width = (size.x + 2.0 * MARGIN).max(ui.available_width());
            let (rect, response) = ui.allocate_exact_size(vec2(width, size.y + 2.0 * MARGIN), Sense::hover());
            let origin = rect.min.to_vec2() + vec2((width - size.x) / 2.0, MARGIN);
            let at = |r: Rect| r.translate(origin);
            let painter = ui.painter_at(rect);
            let visuals = ui.visuals().clone();
            let dark = visuals.dark_mode;

            // per-group overlay values and scales
            let overlay_values: Vec<Overlaid> = topo
                .groups
                .iter()
                .map(|g| {
                    let metric = self.overlay.metric(&g.stats).filter(|m| m.available(hello))?;
                    let values = metric.values(sample.as_ref()?, hello);
                    Some((metric, values, units::range(metric, history, hello)))
                })
                .collect();

            // containers first, so links and blocks draw over them
            for g in 0..n {
                let Some(r) = layout.rects[g].map(at) else { continue };
                if graph.children[g].is_empty() {
                    continue;
                }
                painter.rect(r, 6.0, visuals.faint_bg_color, visuals.widgets.noninteractive.bg_stroke, StrokeKind::Inside);
                draw_header(&painter, &graph, g, r, &visuals);
            }

            for link in &topo.links {
                let (Some(&a), Some(&b)) = (graph.index.get(link.from.as_str()), graph.index.get(link.to.as_str())) else { continue };
                let (Some(ra), Some(rb)) = (layout.rects[a].map(at), layout.rects[b].map(at)) else { continue };
                let utilization = sample.as_ref().and_then(|s| units::link_utilization(&link.traffic, s, hello));
                let label = link_label(&link.map, topo.groups[a].count, topo.groups[b].count);
                draw_link(&painter, ra, rb, utilization, &label, &visuals);
            }

            for (g, overlaid) in overlay_values.iter().enumerate() {
                let Some(r) = layout.rects[g].map(at) else { continue };
                if !graph.children[g].is_empty() {
                    continue;
                }
                painter.rect(r, 4.0, visuals.extreme_bg_color, visuals.widgets.noninteractive.fg_stroke, StrokeKind::Inside);
                draw_header(&painter, &graph, g, r, &visuals);
                if let Some((grid, rows, cols)) = layout.grids[g] {
                    let grid = at(grid);
                    let cell = grid.width() / cols as f32;
                    let gap = if cell >= 6.0 { 1.0 } else { 0.0 };
                    for i in 0..(rows * cols).min(topo.groups[g].count as usize) {
                        let min = grid.min + vec2((i % cols) as f32 * cell, (i / cols) as f32 * cell);
                        let color = match overlaid {
                            Some((_, values, range)) => heatmap::color(values.get(i).copied().flatten(), *range, dark),
                            None => visuals.faint_bg_color,
                        };
                        painter.rect_filled(Rect::from_min_size(min, Vec2::splat(cell - gap)), 0.0, color);
                    }
                }
            }

            // hover: innermost block under the pointer
            let Some(pointer) = response.hover_pos() else { return };
            let hovered = (0..n)
                .filter(|&g| layout.rects[g].map(at).is_some_and(|r| r.contains(pointer)))
                .max_by_key(|&g| graph.children[g].is_empty());
            let Some(g) = hovered else { return };
            let group = &topo.groups[g];
            let cell = layout.grids[g].and_then(|(grid, rows, cols)| {
                let grid = at(grid);
                let c = grid.width() / cols as f32;
                grid.contains(pointer).then(|| ((pointer.y - grid.min.y) / c) as usize * cols + ((pointer.x - grid.min.x) / c) as usize).filter(|&i| i < rows * cols)
            });
            response.on_hover_ui_at_pointer(|ui| {
                ui.strong(graph.title(g));
                if let Some(p) = graph.parent[g] {
                    ui.weak(format!("{} per {}, {} in total", graph.per_parent(g), topo.groups[p].label, group.count));
                }
                egui::Grid::new("block-props").num_columns(2).show(ui, |ui| {
                    for (k, v) in &group.props {
                        ui.label(k);
                        ui.label(v);
                        ui.end_row();
                    }
                });
                if let (Some(i), Some((metric, values, _))) = (cell, &overlay_values[g]) {
                    ui.separator();
                    let kind = units::kind_for_stats(&group.stats).unwrap_or(Kind::Partition);
                    ui.label(RichText::new(units::unit_name(kind, hello, i)).strong());
                    ui.label(format!("{}: {}", metric.label(), value_text(values.get(i).copied().flatten(), *metric)));
                }
            });
        });
    }
}

fn draw_header(painter: &egui::Painter, graph: &Graph, g: usize, r: Rect, visuals: &egui::Visuals) {
    painter.text(r.center_top() + vec2(0.0, PAD), Align2::CENTER_TOP, graph.title(g), FontId::proportional(14.0), visuals.strong_text_color());
    painter.text(
        r.center_top() + vec2(0.0, PAD + TITLE_H),
        Align2::CENTER_TOP,
        graph.subtitle(g),
        FontId::proportional(11.0),
        visuals.weak_text_color(),
    );
}

fn draw_link(painter: &egui::Painter, from: Rect, to: Rect, utilization: Option<f32>, label: &str, visuals: &egui::Visuals) {
    let (start, end) = if to.top() >= from.bottom() - 1.0 {
        (from.center_bottom(), to.center_top())
    } else if to.bottom() <= from.top() + 1.0 {
        (from.center_top(), to.center_bottom())
    } else if to.left() >= from.right() {
        (from.right_center(), to.left_center())
    } else {
        (from.left_center(), to.right_center())
    };
    let width = 1.5 + 8.0 * utilization.unwrap_or(0.0).clamp(0.0, 1.0);
    let color = visuals.text_color().gamma_multiply(0.55);
    painter.line_segment([start, end], Stroke::new(width, color));

    // arrowhead in the request direction
    let dir = (end - start).normalized();
    let normal = vec2(-dir.y, dir.x);
    let size = 5.0 + width / 2.0;
    painter.add(egui::Shape::convex_polygon(vec![end, end - dir * size * 1.6 + normal * size, end - dir * size * 1.6 - normal * size], color, Stroke::NONE));

    let text = match utilization {
        Some(u) if !label.is_empty() => format!("{label} · {:.1}%", u * 100.0),
        Some(u) => format!("{:.1}%", u * 100.0),
        None => label.to_owned(),
    };
    if !text.is_empty() {
        let mid = start + (end - start) / 2.0 + vec2(8.0, 0.0);
        let galley = painter.layout_no_wrap(text, FontId::proportional(11.0), visuals.text_color());
        let rect = Align2::LEFT_CENTER.anchor_size(mid, galley.size()).expand(2.0);
        painter.rect_filled(rect, 3.0, visuals.panel_fill);
        painter.galley(rect.min + vec2(2.0, 2.0), galley, visuals.text_color());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Link, UnitGroup};

    fn group(id: &str, count: u32, parent: &str) -> UnitGroup {
        UnitGroup { id: id.into(), label: id.to_uppercase(), count, parent: parent.into(), ..Default::default() }
    }

    fn link(from: &str, to: &str, map: &str) -> Link {
        Link { from: from.into(), to: to.into(), map: map.into(), ..Default::default() }
    }

    #[test]
    fn lifts_child_links_to_their_container() {
        let topo = Topology {
            groups: vec![group("l2", 8, ""), group("tm", 64, ""), group("tp", 4096, "tm"), group("l1d", 64, "tm")],
            links: vec![link("tp", "l1d", "local"), link("l1d", "l2", "group")],
        };
        let graph = Graph::new(&topo);
        assert_eq!(graph.roots, [0, 1]);
        assert_eq!(graph.children[1], [2, 3]);
        assert_eq!(graph.lift(3, &graph.roots), Some(1), "l1d is drawn inside tm at the top level");
        assert_eq!(graph.per_parent(2), 64);
        assert_eq!(graph.title(2), "TP ×64");
        assert_eq!(graph.title(3), "L1D");
        assert_eq!(link_label("group", 64, 8), "8 : 1");
    }
}
