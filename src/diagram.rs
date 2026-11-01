//! The "Architecture" tab: a block diagram laid out from the topology Arches describes where it
//! constructs its units, optionally colored by live per-unit metrics.
//!
//! Groups with children (such as the TM) are drawn once per unit: an array of instances, each
//! holding its own share of the child units. Layout is layered: within each container (the chip,
//! or one instance), blocks are placed in rows by the longest chain of links leading to them, so
//! requests flow top to bottom from the thread processors toward DRAM.

use std::collections::HashMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use crate::heatmap;
use crate::model::Run;
use crate::protocol::{Hello, Link, Topology};
use crate::units::{self, Kind, Metric};

/// A block's overlay: its metric, one value per unit, and the color scale.
type Overlaid = Option<(Metric, Vec<Option<f32>>, (f32, f32))>;
use crate::selection::Selection;
use crate::units_view::value_text;

const PAD: f32 = 8.0;
const GAP_X: f32 = 18.0;
const GAP_Y: f32 = 34.0;
const COMPACT_GAP_X: f32 = 10.0;
const TILE_GAP: f32 = 10.0;
const TITLE_H: f32 = 18.0;
const SUBTITLE_H: f32 = 15.0;
const GRID_MAX: f32 = 96.0;
const COMPACT_GRID_MAX: f32 = 64.0;
/// Inside an instance: the name above a heatmap, and one line per unit without one.
const LABEL_H: f32 = 14.0;
const ROW_H: f32 = 15.0;
const SWATCH: f32 = 10.0;
const MARGIN: f32 = 12.0;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Overlay {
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
    pub overlay: Overlay,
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

    fn count(&self, g: usize) -> usize {
        self.topo.groups[g].count as usize
    }

    /// Units of `g` per unit of its parent, or its total count at the top level.
    fn per_parent(&self, g: usize) -> usize {
        match self.parent[g] {
            Some(p) => self.count(g) / self.count(p).max(1),
            None => self.count(g),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Shape {
    /// A group without children: a heatmap of its units.
    Block,
    /// One unit of a group with children, holding its share of each child group.
    Instance,
    /// All units of a group with children, tiled as instances.
    Array,
}

/// One box in the diagram.
struct Node {
    group: usize,
    shape: Shape,
    /// The units of `group` this box stands for.
    units: Range<usize>,
    parent: Option<usize>,
    children: Vec<usize>,
    /// Inside an instance, where space is tight: smaller titles, no subtitle.
    compact: bool,
}

/// The topology expanded into boxes, with every container group split into its instances.
struct Diagram<'a> {
    graph: Graph<'a>,
    hello: &'a Hello,
    nodes: Vec<Node>,
    roots: Vec<usize>,
}

impl<'a> Diagram<'a> {
    fn new(hello: &'a Hello) -> Self {
        let graph = Graph::new(&hello.topology);
        let mut diagram = Self { graph, hello, nodes: Vec::new(), roots: Vec::new() };
        let roots = diagram.graph.roots.clone();
        diagram.roots = roots.into_iter().map(|g| diagram.add(g, None, 0..diagram.graph.count(g), false)).collect();
        diagram
    }

    fn add(&mut self, g: usize, parent: Option<usize>, units: Range<usize>, compact: bool) -> usize {
        let id = self.nodes.len();
        let shape = match (self.graph.children[g].is_empty(), units.len()) {
            (true, _) => Shape::Block,
            (false, 1) => Shape::Instance,
            (false, _) => Shape::Array,
        };
        self.nodes.push(Node { group: g, shape, units: units.clone(), parent, children: Vec::new(), compact });
        let children = match shape {
            Shape::Block => Vec::new(),
            Shape::Array => units.map(|u| self.add(g, Some(id), u..u + 1, compact)).collect(),
            Shape::Instance => {
                let u = units.start;
                self.graph.children[g]
                    .clone()
                    .into_iter()
                    .map(|c| {
                        let per = self.graph.per_parent(c);
                        self.add(c, Some(id), u * per..(u + 1) * per, true)
                    })
                    .collect()
            }
        };
        self.nodes[id].children = children;
        id
    }

    fn title(&self, n: usize) -> String {
        let node = &self.nodes[n];
        let label = &self.graph.topo.groups[node.group].label;
        match (node.shape, node.units.len()) {
            (Shape::Instance, _) if self.graph.count(node.group) > 1 => format!("{label} {}", node.units.start),
            (_, 1) => label.clone(),
            (_, len) => format!("{label} ×{len}"),
        }
    }

    fn subtitle(&self, n: usize) -> String {
        let node = &self.nodes[n];
        if node.compact || node.shape == Shape::Instance {
            return String::new();
        }
        self.graph.topo.groups[node.group].props.first().map(|(k, v)| format!("{k}: {v}")).unwrap_or_default()
    }

    fn header_height(&self, n: usize) -> f32 {
        let subtitle = if self.subtitle(n).is_empty() { 0.0 } else { SUBTITLE_H };
        PAD + TITLE_H + subtitle
    }

    /// A unit inside an instance shown as one line (swatch and name) rather than a heatmap.
    fn is_line(&self, n: usize) -> bool {
        let node = &self.nodes[n];
        node.shape == Shape::Block && node.compact && self.grid(n).is_none_or(|(_, rows, cols)| rows * cols <= 1)
    }

    /// The member whose group is `g` or one of its ancestors.
    fn lift(&self, g: usize, members: &[usize]) -> Option<usize> {
        let mut current = Some(g);
        while let Some(c) = current {
            if let Some(&m) = members.iter().find(|&&m| self.nodes[m].group == c) {
                return Some(m);
            }
            current = self.graph.parent[c];
        }
        None
    }

    /// Links between `members` of one container, with links from inside a member lifted to it.
    fn edges(&self, members: &[usize]) -> Vec<(usize, usize, &'a Link)> {
        let topo = self.graph.topo;
        topo.links
            .iter()
            .filter_map(|l| {
                let from = self.lift(*self.graph.index.get(l.from.as_str())?, members)?;
                let to = self.lift(*self.graph.index.get(l.to.as_str())?, members)?;
                (from != to).then_some((from, to, l))
            })
            .collect()
    }

    /// Heatmap grid `(rows, cols)` for a block, if its group has per-unit counters.
    fn grid(&self, n: usize) -> Option<(Kind, usize, usize)> {
        let node = &self.nodes[n];
        let kind = units::kind_for_stats(&self.graph.topo.groups[node.group].stats)?;
        let len = node.units.len();
        let (rows, cols) = if len == self.graph.count(node.group) {
            units::grid(kind, self.hello, len)
        } else {
            // a slice of the units, e.g. the TPs of one TM: as square as possible
            let cols = (len as f32).sqrt().ceil().max(1.0) as usize;
            (len.div_ceil(cols), cols)
        };
        Some((kind, rows, cols))
    }

    /// Columns for tiling an array's instances: TMs in rows by the L2 they share.
    fn tile_columns(&self, n: usize) -> usize {
        let node = &self.nodes[n];
        let len = node.units.len().max(1);
        let per_l2 = self.hello.tms_per_l2 as usize;
        let cols = if self.graph.topo.groups[node.group].id == "tm" && per_l2 > 0 {
            per_l2
        } else {
            (len as f32).sqrt().ceil() as usize
        };
        cols.clamp(1, len)
    }
}

/// Where each box went, relative to the diagram origin.
struct Layout {
    rects: Vec<Rect>,
    grids: Vec<Option<(Rect, usize, usize)>>,
}

impl Layout {
    fn offset(&mut self, from: usize, delta: Vec2, diagram: &Diagram) {
        self.rects[from] = self.rects[from].translate(delta);
        if let Some((r, _, _)) = &mut self.grids[from] {
            *r = r.translate(delta);
        }
        for &c in &diagram.nodes[from].children {
            self.offset(c, delta, diagram);
        }
    }
}

fn text_width(ui: &Ui, text: &str, font: FontId) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), font, Color32::WHITE).size().x
}

/// Lays out node `n` with its top-left at the origin and returns its size.
fn measure(ui: &Ui, d: &Diagram, n: usize, layout: &mut Layout) -> Vec2 {
    let node = &d.nodes[n];
    let title_w = text_width(ui, &d.title(n), FontId::proportional(14.0));
    let sub_w = text_width(ui, &d.subtitle(n), FontId::proportional(11.0));
    let header = d.header_height(n);

    let size = match node.shape {
        Shape::Block if node.compact => {
            let label_w = text_width(ui, &d.title(n), FontId::proportional(11.0));
            match d.grid(n) {
                Some((_, rows, cols)) if rows * cols > 1 => {
                    // a heatmap with its name above
                    let cell = (COMPACT_GRID_MAX / rows.max(cols) as f32).floor().clamp(2.0, 14.0);
                    let grid = vec2(cols as f32 * cell, rows as f32 * cell);
                    let width = label_w.max(grid.x);
                    layout.grids[n] = Some((Rect::from_min_size(pos2((width - grid.x) / 2.0, LABEL_H), grid), rows, cols));
                    vec2(width, LABEL_H + grid.y)
                }
                grid => {
                    // one line: a swatch, colored if the unit has counters, and its name
                    if grid.is_some() {
                        layout.grids[n] = Some((Rect::from_min_size(pos2(0.0, (ROW_H - SWATCH) / 2.0), Vec2::splat(SWATCH)), 1, 1));
                    }
                    vec2(SWATCH + 4.0 + label_w, ROW_H)
                }
            }
        }
        Shape::Block => {
            let grid = d.grid(n).map(|(_, rows, cols)| {
                let cell = (GRID_MAX / rows.max(cols).max(1) as f32).floor().clamp(2.0, 14.0);
                (vec2(cols as f32 * cell, rows as f32 * cell), rows, cols)
            });
            let grid_w = grid.map_or(0.0, |(s, _, _)| s.x);
            let width = title_w.max(sub_w).max(grid_w).max(90.0) + 2.0 * PAD;
            if let Some((grid_size, rows, cols)) = grid {
                let min = pos2((width - grid_size.x) / 2.0, header + 4.0);
                layout.grids[n] = Some((Rect::from_min_size(min, grid_size), rows, cols));
            }
            vec2(width, header + grid.map_or(0.0, |(s, _, _)| s.y + 4.0) + PAD)
        }
        Shape::Instance | Shape::Array => {
            let inner = if node.shape == Shape::Array { tile(ui, d, n, layout) } else { group(ui, d, &node.children, layout) };
            let width = title_w.max(sub_w).max(inner.x) + 2.0 * PAD;
            let delta = vec2((width - inner.x) / 2.0, header + 6.0);
            for &c in &node.children {
                layout.offset(c, delta, d);
            }
            vec2(width, header + 6.0 + inner.y + PAD)
        }
    };
    layout.rects[n] = Rect::from_min_size(Pos2::ZERO, size);
    size
}

/// Places an array's instances in a grid of equal cells, with the first at the origin.
fn tile(ui: &Ui, d: &Diagram, n: usize, layout: &mut Layout) -> Vec2 {
    let members = &d.nodes[n].children;
    let sizes: Vec<Vec2> = members.iter().map(|&m| measure(ui, d, m, layout)).collect();
    let cell = sizes.iter().fold(Vec2::ZERO, |a, &b| a.max(b));
    let cols = d.tile_columns(n);
    let rows = members.len().div_ceil(cols);
    for (i, (&m, size)) in members.iter().zip(sizes).enumerate() {
        // stretch every instance to the cell so the tiles line up, keeping its contents centered
        for &c in &d.nodes[m].children {
            layout.offset(c, vec2((cell.x - size.x) / 2.0, 0.0), d);
        }
        layout.rects[m] = Rect::from_min_size(Pos2::ZERO, cell);
        let at = vec2((i % cols) as f32 * (cell.x + TILE_GAP), (i / cols) as f32 * (cell.y + TILE_GAP));
        layout.offset(m, at, d);
    }
    let size = |count: usize, step: f32| (count as f32 * (step + TILE_GAP) - TILE_GAP).max(0.0);
    vec2(size(cols.min(members.len()), cell.x), size(rows, cell.y))
}

/// Places an instance's units without links: heatmaps side by side on the left, then one line
/// per remaining unit on the right.
fn group(ui: &Ui, d: &Diagram, members: &[usize], layout: &mut Layout) -> Vec2 {
    let (lines, heatmaps): (Vec<usize>, Vec<usize>) = members.iter().partition(|&&m| d.is_line(m));
    let mut x = 0.0;
    let mut height = 0.0f32;
    for &m in &heatmaps {
        let size = measure(ui, d, m, layout);
        layout.offset(m, vec2(x, 0.0), d);
        x += size.x + COMPACT_GAP_X;
        height = height.max(size.y);
    }
    let mut y = 0.0;
    let mut width = 0.0f32;
    for &m in &lines {
        let size = measure(ui, d, m, layout);
        layout.offset(m, vec2(x, y), d);
        y += size.y;
        width = width.max(size.x);
    }
    let width = if lines.is_empty() { (x - COMPACT_GAP_X).max(0.0) } else { x + width };
    vec2(width, height.max(y))
}

/// Places `members` in rows by link depth, centered, with the first row at the origin.
fn arrange(ui: &Ui, d: &Diagram, members: &[usize], layout: &mut Layout) -> Vec2 {
    let rows = rows(d, members);
    let sizes: HashMap<usize, Vec2> = members.iter().map(|&m| (m, measure(ui, d, m, layout))).collect();
    let row_width = |row: &[usize]| row.iter().map(|m| sizes[m].x).sum::<f32>() + GAP_X * row.len().saturating_sub(1) as f32;
    let width = rows.iter().map(|r| row_width(r)).fold(0.0, f32::max);

    let mut y = 0.0;
    for row in &rows {
        let mut x = (width - row_width(row)) / 2.0;
        let height = row.iter().map(|m| sizes[m].y).fold(0.0, f32::max);
        for &m in row {
            layout.offset(m, vec2(x, y), d);
            x += sizes[&m].x + GAP_X;
        }
        y += height + GAP_Y;
    }
    vec2(width, (y - GAP_Y).max(0.0))
}

/// Splits `members` into rows, top to bottom, by the longest chain of links leading to them.
fn rows(d: &Diagram, members: &[usize]) -> Vec<Vec<usize>> {
    let edges = d.edges(members);

    // longest-path layering; the iteration cap keeps an accidental cycle from hanging
    let mut level: HashMap<usize, usize> = members.iter().map(|&m| (m, 0)).collect();
    for _ in 0..members.len() {
        let mut changed = false;
        for &(a, b, _) in &edges {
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

    // a block that only receives requests, all from the top row (e.g. the atomic registers the
    // TMs' schedulers use), goes above that row so it does not crowd the memory path below;
    // unless nothing else follows the top row, which would turn the diagram upside down
    let mut above: Vec<usize> = members
        .iter()
        .copied()
        .filter(|&m| edges.iter().any(|&(_, b, _)| b == m) && edges.iter().all(|&(a, b, _)| a != m && (b != m || level[&a] == 0)))
        .collect();
    if members.iter().all(|m| level[m] != 1 || above.contains(m)) {
        above.clear();
    }

    let depth = level.values().copied().max().unwrap_or(0);
    std::iter::once(above.clone())
        .chain((0..=depth).map(|l| members.iter().copied().filter(|m| level[m] == l && !above.contains(m)).collect()))
        .filter(|row: &Vec<usize>| !row.is_empty())
        .collect()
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
        selection.update(history);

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
                "{} — {}. One cell per unit; each kind of block uses its own scale across the chip (dark = low, bright = high), hover for values. Link width shows bandwidth used.",
                overlay.label(),
                selection.describe(history)
            )),
        };
        ui.add_space(6.0);

        let d = Diagram::new(hello);
        let n = d.nodes.len();
        let mut layout = Layout { rects: vec![Rect::NOTHING; n], grids: vec![None; n] };
        let size = arrange(ui, &d, &d.roots, &mut layout);

        egui::ScrollArea::both().show(ui, |ui| {
            // use the full width so the diagram can be centered on wide screens
            let width = (size.x + 2.0 * MARGIN).max(ui.available_width());
            let (rect, response) = ui.allocate_exact_size(vec2(width, size.y + 2.0 * MARGIN), Sense::hover());
            crate::snapshot::menu(ui, &response, rect, "Architecture");
            let origin = rect.min.to_vec2() + vec2((width - size.x) / 2.0, MARGIN);
            let at = |r: Rect| r.translate(origin);
            let painter = ui.painter_at(rect);
            let visuals = ui.visuals().clone();
            let dark = visuals.dark_mode;
            // skip boxes outside the visible part of the scroll area; a big chip has thousands
            let visible = ui.clip_rect();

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

            // containers first (parents before children), so links and blocks draw over them
            for (i, node) in d.nodes.iter().enumerate() {
                let r = at(layout.rects[i]);
                if node.shape == Shape::Block || !r.intersects(visible) {
                    continue;
                }
                let fill = if node.shape == Shape::Instance { visuals.panel_fill } else { visuals.faint_bg_color };
                painter.rect(r, 6.0, fill, visuals.widgets.noninteractive.bg_stroke, StrokeKind::Inside);
                draw_header(&painter, &d, i, r, &visuals);
            }

            // links only between top-level blocks; inside a TM its units are just grouped
            for (a, b, link) in d.edges(&d.roots) {
                let utilization = sample.as_ref().and_then(|s| units::link_utilization(&link.traffic, s, hello));
                let label = link_label(&link.map, d.nodes[a].units.len() as u32, d.nodes[b].units.len() as u32);
                draw_link(&painter, at(layout.rects[a]), at(layout.rects[b]), utilization, &label, &visuals);
            }

            for (i, node) in d.nodes.iter().enumerate() {
                let r = at(layout.rects[i]);
                if node.shape != Shape::Block || !r.intersects(visible) {
                    continue;
                }
                if !node.compact {
                    painter.rect(r, 4.0, visuals.extreme_bg_color, visuals.widgets.noninteractive.fg_stroke, StrokeKind::Inside);
                    draw_header(&painter, &d, i, r, &visuals);
                } else if d.is_line(i) {
                    let swatch = Rect::from_min_size(r.left_center() - vec2(0.0, SWATCH / 2.0), Vec2::splat(SWATCH));
                    if layout.grids[i].is_none() {
                        // no counters to color it by
                        painter.rect(swatch, 0.0, visuals.faint_bg_color, visuals.widgets.noninteractive.bg_stroke, StrokeKind::Inside);
                    }
                    painter.text(r.left_center() + vec2(SWATCH + 4.0, 0.0), Align2::LEFT_CENTER, d.title(i), FontId::proportional(11.0), visuals.text_color());
                } else {
                    painter.text(r.center_top(), Align2::CENTER_TOP, d.title(i), FontId::proportional(11.0), visuals.text_color());
                }
                if let Some((grid, rows, cols)) = layout.grids[i] {
                    let grid = at(grid);
                    let cell = grid.width() / cols as f32;
                    let gap = if cell >= 6.0 { 1.0 } else { 0.0 };
                    for j in 0..(rows * cols).min(node.units.len()) {
                        let min = grid.min + vec2((j % cols) as f32 * cell, (j / cols) as f32 * cell);
                        let color = match &overlay_values[node.group] {
                            Some((_, values, range)) => heatmap::color(values.get(node.units.start + j).copied().flatten(), *range, dark),
                            None => visuals.faint_bg_color,
                        };
                        painter.rect_filled(Rect::from_min_size(min, Vec2::splat(cell - gap)), 0.0, color);
                    }
                }
            }

            // hover: innermost box under the pointer (children come after their parents)
            let Some(pointer) = response.hover_pos() else { return };
            let Some(i) = (0..n).rev().find(|&i| at(layout.rects[i]).contains(pointer)) else { return };
            let node = &d.nodes[i];
            let group = &topo.groups[node.group];
            let cell = layout.grids[i].and_then(|(grid, rows, cols)| {
                let grid = at(grid);
                let c = grid.width() / cols as f32;
                let index = ((pointer.y - grid.min.y) / c) as usize * cols + ((pointer.x - grid.min.x) / c) as usize;
                (grid.contains(pointer) && index < rows * cols && index < node.units.len()).then(|| node.units.start + index)
            });
            response.on_hover_ui_at_pointer(|ui| {
                ui.strong(d.title(i));
                if let Some(p) = node.parent.filter(|&p| d.nodes[p].shape == Shape::Instance) {
                    ui.weak(format!("in {}", d.title(p)));
                }
                if let Some(p) = d.graph.parent[node.group] {
                    let per = d.graph.per_parent(node.group);
                    ui.weak(format!("{per} per {}, {} in total", topo.groups[p].label, group.count));
                }
                egui::Grid::new("block-props").num_columns(2).show(ui, |ui| {
                    for (k, v) in &group.props {
                        ui.label(k);
                        ui.label(v);
                        ui.end_row();
                    }
                });
                if let (Some(u), Some((metric, values, _))) = (cell, &overlay_values[node.group]) {
                    ui.separator();
                    let kind = units::kind_for_stats(&group.stats).unwrap_or(Kind::Partition);
                    ui.label(RichText::new(units::unit_name(kind, hello, u)).strong());
                    ui.label(format!("{}: {}", metric.label(), value_text(values.get(u).copied().flatten(), *metric)));
                }
            });
        });
    }
}

fn draw_header(painter: &egui::Painter, d: &Diagram, n: usize, r: Rect, visuals: &egui::Visuals) {
    painter.text(r.center_top() + vec2(0.0, PAD), Align2::CENTER_TOP, d.title(n), FontId::proportional(14.0), visuals.strong_text_color());
    let subtitle = d.subtitle(n);
    if !subtitle.is_empty() {
        painter.text(r.center_top() + vec2(0.0, PAD + TITLE_H), Align2::CENTER_TOP, subtitle, FontId::proportional(11.0), visuals.weak_text_color());
    }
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
    use crate::protocol::UnitGroup;

    fn group(id: &str, count: u32, parent: &str) -> UnitGroup {
        UnitGroup { id: id.into(), label: id.to_uppercase(), count, parent: parent.into(), ..Default::default() }
    }

    fn link(from: &str, to: &str, map: &str) -> Link {
        Link { from: from.into(), to: to.into(), map: map.into(), ..Default::default() }
    }

    #[test]
    fn expands_containers_into_instances() {
        let mut hello = Hello { num_tms: 4, num_tps: 2, tms_per_l2: 2, ..Default::default() };
        hello.topology = Topology {
            groups: vec![group("l2", 2, ""), group("tm", 4, ""), group("tp", 8, "tm"), group("l1d", 4, "tm")],
            links: vec![link("tp", "l1d", "local"), link("l1d", "l2", "group")],
        };
        for g in &mut hello.topology.groups[2..] {
            g.stats = g.id.clone();
        }
        let d = Diagram::new(&hello);
        let [l2, tms] = d.roots[..] else { panic!("two roots") };
        assert_eq!(d.nodes[l2].shape, Shape::Block);
        assert_eq!(d.nodes[tms].shape, Shape::Array);
        assert_eq!(d.title(tms), "TM ×4");
        assert_eq!(d.tile_columns(tms), 2, "TMs in rows by L2");

        let tm1 = d.nodes[tms].children[1];
        assert_eq!(d.nodes[tm1].shape, Shape::Instance);
        assert_eq!(d.title(tm1), "TM 1");
        let [tp, l1d] = d.nodes[tm1].children[..] else { panic!("two children") };
        assert_eq!(d.nodes[tp].units, 2..4);
        assert_eq!(d.title(tp), "TP ×2");
        assert_eq!(d.nodes[l1d].units, 1..2);
        assert_eq!(d.title(l1d), "L1D");

        assert!(d.is_line(l1d), "a single L1d per TM is one line");
        assert!(!d.is_line(tp), "the TPs of a TM are a heatmap");
        assert_eq!(d.edges(&d.roots).iter().map(|&(a, b, _)| (a, b)).collect::<Vec<_>>(), [(tms, l2)], "the L2 link leaves the TM array");
        assert_eq!(rows(&d, &d.roots), [[tms], [l2]], "the L2 is the only block below the TMs, so it stays there");
        assert_eq!(link_label("group", 4, 2), "2 : 1");
    }

    #[test]
    fn puts_blocks_fed_only_by_the_top_row_above_it() {
        let topology = Topology {
            groups: vec![group("tm", 2, ""), group("sched", 2, "tm"), group("atomic", 1, ""), group("l2", 1, ""), group("dram", 1, "")],
            links: vec![link("sched", "atomic", "all"), link("tm", "l2", "group"), link("l2", "dram", "one")],
        };
        let hello = Hello { topology, ..Default::default() };
        let d = Diagram::new(&hello);
        let [tms, atomic, l2, dram] = d.roots[..] else { panic!("four roots") };
        assert_eq!(rows(&d, &d.roots), [[atomic], [tms], [l2], [dram]], "DRAM is fed by L2, so it stays below");
    }
}
