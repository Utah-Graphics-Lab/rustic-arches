//! The "BVH" tab: a zoomable squarified treemap of the BVH, after Madan & Nobre, "Visualizing Query
//! Traversals Over Bounding Volume Hierarchies Using Treemaps" (IEEE VIS 2023), next to a pixel grid of
//! per-pixel query costs. Unlike the paper's three levels, it shows one level at a time: the children of
//! the node on view, each a cell with a short text summary; clicking one goes into it.
//! Without a selected pixel the treemap shows counters aggregated over the
//! scrubber's selection; clicking a traced pixel shows that ray's traversal instead.

use eframe::egui::{self, Align2, Color32, ColorImage, FontId, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, pos2, vec2};
use serde::{Deserialize, Serialize};

use crate::app::si;
use crate::bvh::{Aggregate, BvhRun, NONE, SERVED_LABELS, Topology, TraceSummary};
use crate::heatmap;
use crate::model::Run;
use crate::selection::Selection;
use crate::viewport::{Line, Scene, Viewport};

/// Height of the strip at the top that stands for the zoomed-in node.
const HEADER: f32 = 22.0;
/// Arches' camera frustum in the 3D view: a hue nothing else there uses.
const FRUSTUM: Color32 = Color32::from_rgb(80, 210, 255);

/// Gap between neighboring cells.
const GAP: f32 = 2.0;
/// Hover highlight, the paper's yellow.
const HOVER: Color32 = Color32::from_rgb(255, 200, 40);
/// Pixel grid hues: the paper's green for hits and orange for misses.
const HIT: Color32 = Color32::from_rgb(70, 190, 110);
const MISS: Color32 = Color32::from_rgb(240, 140, 50);
const SIDE_WIDTH: f32 = 300.0;

/// What a cell's area is proportional to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum AreaMetric {
    SurfaceArea,
    TriangleArea,
    Triangles,
    Visits,
}

impl AreaMetric {
    const ALL: [AreaMetric; 4] = [AreaMetric::SurfaceArea, AreaMetric::TriangleArea, AreaMetric::Triangles, AreaMetric::Visits];

    fn label(self) -> &'static str {
        match self {
            AreaMetric::SurfaceArea => "Box surface area",
            AreaMetric::TriangleArea => "Triangle area",
            AreaMetric::Triangles => "Triangles",
            AreaMetric::Visits => "Visits",
        }
    }

    fn help(self) -> &'static str {
        match self {
            AreaMetric::SurfaceArea => "Surface area of the node's bounding box: what the surface area heuristic expects ray hits to scale with",
            AreaMetric::TriangleArea => "Summed area of the triangles in the subtree (the paper's choice)",
            AreaMetric::Triangles => "Number of triangles in the subtree",
            AreaMetric::Visits => "Fetches of the node in the selection; nodes never visited disappear",
        }
    }
}

/// What a cell's color shows when no pixel is selected.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ColorMetric {
    Visits,
    Wasted,
    TriTests,
    L1Hits,
    Dram,
}

impl ColorMetric {
    const ALL: [ColorMetric; 5] = [ColorMetric::Visits, ColorMetric::Wasted, ColorMetric::TriTests, ColorMetric::L1Hits, ColorMetric::Dram];

    fn label(self) -> &'static str {
        match self {
            ColorMetric::Visits => "Visits",
            ColorMetric::Wasted => "Wasted visits",
            ColorMetric::TriTests => "Triangle tests",
            ColorMetric::L1Hits => "L1d$ hit rate",
            ColorMetric::Dram => "Served by DRAM",
        }
    }

    fn help(self) -> &'static str {
        match self {
            ColorMetric::Visits => "Fetches of the node by the RT cores, restart revisits included (log scale)",
            ColorMetric::Wasted => "Share of the node's visits by rays whose closest hit is not in its subtree",
            ColorMetric::TriTests => "Triangle intersection tests in the subtree (log scale)",
            ColorMetric::L1Hits => "Share of the node's fetched sectors the L1d$ served",
            ColorMetric::Dram => "Share of the node's fetched sectors that missed every cache level",
        }
    }

    /// Counts span orders of magnitude, so they are colored on a log scale; shares are 0..1.
    fn is_share(self) -> bool {
        matches!(self, ColorMetric::Wasted | ColorMetric::L1Hits | ColorMetric::Dram)
    }

    fn value(self, agg: &Aggregate, id: u32) -> Option<f32> {
        let c = &agg.nodes[id as usize];
        let share = |part: u64, whole: u64| (whole > 0).then(|| part as f32 / whole as f32);
        match self {
            ColorMetric::Visits => Some((c.visits as f32).ln_1p()),
            ColorMetric::Wasted => share(c.wasted as u64, c.visits as u64),
            ColorMetric::TriTests => Some((agg.subtree_tri_tests[id as usize] as f32).ln_1p()),
            ColorMetric::L1Hits => share(c.served[1] as u64, c.sectors()),
            ColorMetric::Dram => share(c.served[0] as u64, c.sectors()),
        }
    }

    fn format(self, v: f32) -> String {
        if self.is_share() { format!("{:.0}%", v * 100.0) } else { si(v.exp_m1().round() as f64) }
    }
}

/// One rectangle of the treemap.
struct Cell {
    id: u32,
    rect: Rect,
    /// The strip at the top standing for the node on view; the others are its children.
    header: bool,
}

/// What the cached aggregate sums.
#[derive(Clone, Copy, PartialEq, Debug)]
enum AggKey {
    /// The frame so far: its first `n` intervals, up to the selected one. Grows as the frame goes on.
    FirstIntervals(usize),
    /// A range picked with shift on the scrubber, and how many intervals had arrived.
    Range((u64, u64), usize),
}

pub struct BvhView {
    pub area: AreaMetric,
    pub color: ColorMetric,
    /// Share of the width the pixel grid and treemap column gets next to the 3D view.
    pub split: f32,
    viewport: Viewport,
    /// Traced pixel under the pointer in the pixel grid, whose ray the 3D view draws.
    hover_pixel: Option<u32>,
    /// Node shift-clicked (or leaf double-clicked) in the treemap: framed in the 3D view (`request`, applied
    /// next frame), its triangles kept filled until the treemap moves to another node (`framed_root` is the
    /// node on view when it was framed) or the view goes back to Arches' camera.
    /// filled there until the view goes back to Arches' camera.
    frame_request: Option<u32>,
    framed: Option<u32>,
    framed_root: u32,
    /// Root of the subtree on view.
    root: u32,
    /// Traced pixel whose traversal is shown.
    pixel: Option<u32>,
    hovered: Option<u32>,
    aggregate: Option<(AggKey, Aggregate)>,
    summary: Option<(u32, TraceSummary)>,
    grid: Option<TextureHandle>,
    grid_key: Option<(u64, usize, bool)>,
    /// Color scale of the treemap as last drawn, for the legend.
    scale: (f32, f32),
    /// Largest value of the color metric over the whole tree, for the aggregate it was computed from.
    tree_max: Option<((AggKey, ColorMetric), f32)>,
    /// Per traced pixel, how often its ray fetched the hovered node.
    highlight: Option<Highlight>,
}

/// Fetches of one node by each traced pixel's ray, for highlighting the pixel grid.
struct Highlight {
    node: u32,
    /// Traces and end cycle it was counted for.
    traces: usize,
    end_cycle: u64,
    /// `(pixel, fetches)` for every traced pixel rendered by `end_cycle`.
    counts: Vec<(u32, u32)>,
    max: u32,
}

impl Highlight {
    fn new(bvh: &BvhRun, node: u32, end_cycle: u64) -> Self {
        let counts: Vec<(u32, u32)> = bvh
            .traces
            .values()
            .filter(|t| bvh.pixels.get(t.pixel as usize).copied().flatten().is_some_and(|c| c.cycle <= end_cycle))
            .map(|t| (t.pixel, t.visits.iter().filter(|&&v| v == node).count() as u32))
            .collect();
        let max = counts.iter().map(|c| c.1).max().unwrap_or(0);
        Self { node, traces: bvh.traces.len(), end_cycle, counts, max }
    }
}

impl Default for BvhView {
    fn default() -> Self {
        Self {
            area: AreaMetric::SurfaceArea,
            color: ColorMetric::Visits,
            split: 0.4,
            viewport: Viewport::default(),
            hover_pixel: None,
            frame_request: None,
            framed: None,
            framed_root: 0,
            root: 0,
            pixel: None,
            hovered: None,
            aggregate: None,
            summary: None,
            grid: None,
            grid_key: None,
            scale: (0.0, 1.0),
            tree_max: None,
            highlight: None,
        }
    }
}

impl BvhView {
    /// For a new run: back to the root and aggregate mode, keeping the metric choices.
    pub fn reset(&mut self) {
        let mut viewport = std::mem::take(&mut self.viewport);
        viewport.reset();
        *self = Self { area: self.area, color: self.color, split: self.split, viewport, ..Default::default() };
    }

    pub fn show(&mut self, ui: &mut Ui, run: &Run, selection: &mut Selection, render_state: Option<&eframe::egui_wgpu::RenderState>) {
        let Some(bvh) = &run.bvh else {
            ui.label(if run.hello.has_bvh != 0 {
                "Waiting for the BVH…"
            } else {
                "This run has no BVH data. It needs an Arches build from the live-stream branch with an RT core, run with --bvh-stream=1 (the default)."
            });
            return;
        };
        let topology = &bvh.topology;
        if self.root as usize >= topology.len() || topology.is_leaf(self.root) {
            self.root = 0;
        }

        let history = &run.units;
        selection.update(history);
        let span = selection.cycles(history);
        // visits add up as the frame goes on: from its start to the selected interval (all of it for the
        // whole run), unless a range was picked on purpose
        let key = match (selection.range(), span) {
            (Some(_), Some(span)) => AggKey::Range(span, bvh.intervals.len()),
            (_, Some((_, end))) => AggKey::FirstIntervals(bvh.intervals_until(end)),
            (_, None) => AggKey::FirstIntervals(bvh.intervals.len()),
        };
        match (&mut self.aggregate, key) {
            (Some((cached, _)), _) if *cached == key => {}
            // following a live run: add just the intervals that arrived since
            (Some((AggKey::FirstIntervals(have), agg)), AggKey::FirstIntervals(want)) if want > *have => {
                bvh.extend(agg, *have, want);
                *have = want;
            }
            _ => {
                let agg = match key {
                    AggKey::FirstIntervals(n) => bvh.sum_first(n),
                    AggKey::Range(span, _) => bvh.sum(Some(span)),
                };
                self.aggregate = Some((key, agg));
            }
        }
        let cumulative_end = match key {
            AggKey::FirstIntervals(n) => n.checked_sub(1).map(|i| bvh.intervals[i].0),
            AggKey::Range(..) => None,
        };
        // one color scale for the whole tree, so colors compare across subtrees and depths
        if !self.color.is_share() && self.tree_max.as_ref().map(|t| t.0) != Some((key, self.color)) {
            let agg = self.agg();
            let max = (0..topology.len() as u32).filter_map(|id| self.color.value(agg, id)).fold(0.0f32, f32::max);
            self.tree_max = Some(((key, self.color), max));
        }
        if let Some(pixel) = self.pixel
            && self.summary.as_ref().map(|s| s.0) != Some(pixel)
        {
            self.summary = bvh.traces.get(&pixel).map(|trace| (pixel, TraceSummary::new(topology, trace)));
        }

        ui.horizontal(|ui| {
            ui.label("Area");
            egui::ComboBox::from_id_salt("bvh-area").selected_text(self.area.label()).show_ui(ui, |ui| {
                for metric in AreaMetric::ALL {
                    ui.selectable_value(&mut self.area, metric, metric.label()).on_hover_text(metric.help());
                }
            });
            ui.label("Color");
            ui.add_enabled_ui(self.pixel.is_none(), |ui| {
                egui::ComboBox::from_id_salt("bvh-color").selected_text(self.color.label()).show_ui(ui, |ui| {
                    for metric in ColorMetric::ALL {
                        ui.selectable_value(&mut self.color, metric, metric.label()).on_hover_text(metric.help());
                    }
                });
            })
            .response
            .on_disabled_hover_text("A pixel's traversal is on view; clear it to color by a metric");
            ui.separator();
            if self.pixel.is_none() {
                selection.controls(ui, history);
                ui.separator();
                ui.weak(match (key, cumulative_end) {
                    (AggKey::Range(..), _) => "Counters summed over the range".to_owned(),
                    (_, Some(end)) => format!("Counters summed from the start of the frame to cycle {}", si(end as f64)),
                    (_, None) => "No BVH data yet".to_owned(),
                });
            }
        });
        if let Some(pixel) = self.pixel {
            ui.horizontal(|ui| {
                let (x, y) = bvh.pixel_xy(pixel);
                ui.label(RichText::new(format!("Traversal of pixel ({x}, {y})")).strong());
                if let Some((_, s)) = &self.summary {
                    let hit = if s.hit_leaf != NONE { "hit" } else { "miss" };
                    ui.label(format!("{hit} · {} leaf visits · colored by the order of the first leaf visited in each node", s.leaves));
                }
                if ui.small_button("Show aggregate").on_hover_text("Back to counters over the selected intervals").clicked() {
                    self.pixel = None;
                    self.summary = None;
                }
            });
        }
        self.breadcrumbs(ui, topology);
        ui.add_space(4.0);

        let side = SIDE_WIDTH.min(ui.available_width() * 0.4);
        let height = ui.available_height().max(200.0);
        let mut new_root = None;
        ui.horizontal_top(|ui| {
            let width = (ui.available_width() - side - ui.spacing().item_spacing.x).max(100.0);
            let Some(mesh) = &bvh.mesh else {
                let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
                new_root = self.treemap(ui, rect, &response, bvh);
                self.side_panel(ui, bvh, span, side);
                return;
            };

            // 3D view | divider | pixel grid over the treemap
            ui.spacing_mut().item_spacing.x = 0.0;
            const DIVIDER: f32 = 8.0;
            let shared = (ui.available_width() - DIVIDER).max(300.0);
            let column = (shared * self.split).clamp(200.0, shared - 150.0);

            if let Some(node) = self.frame_request {
                // bounds of every triangle under the node
                let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
                let mut any = false;
                for leaf in subtree_leaves(topology, node) {
                    let tris = mesh.leaf_triangles(topology, leaf);
                    for v in &mesh.vertices[tris.start * 3..tris.end * 3] {
                        any = true;
                        min = std::array::from_fn(|k| min[k].min(v[k]));
                        max = std::array::from_fn(|k| max[k].max(v[k]));
                    }
                }
                // kept until the view has a camera to move
                if !any || self.viewport.frame(min, max) {
                    self.frame_request = None;
                    self.framed = any.then_some(node);
                    self.framed_root = self.root;
                }
            }
            if self.viewport.at_home() || self.framed_root != self.root {
                self.framed = None;
            }
            let scene = self.scene(ui, bvh, mesh);
            // the viewport is taken out while the colors closure reads the rest of the view
            let mut viewport = std::mem::take(&mut self.viewport);
            let visuals = ui.visuals().clone();
            let view_rect = viewport.show(ui, render_state, vec2(shared - column, height), scene, || self.triangle_colors(&visuals, bvh, mesh));
            self.viewport = viewport;
            self.details_box(ui, bvh, view_rect);

            let (divider, drag) = ui.allocate_exact_size(vec2(DIVIDER, height), Sense::drag());
            let drag = drag.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            if drag.dragged() {
                self.split = ((column - drag.drag_delta().x) / shared).clamp(0.15, 0.85);
            }
            let stroke = if drag.hovered() || drag.dragged() { ui.visuals().widgets.hovered.fg_stroke } else { ui.visuals().widgets.noninteractive.bg_stroke };
            ui.painter().vline(divider.center().x, divider.y_range(), stroke);

            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.set_width(column);
                let end = span.map_or(u64::MAX, |(_, end)| end);
                self.pixel_grid(ui, bvh, end, column, height * 0.4);
                ui.add_space(4.0);
                let size = vec2(column, ui.available_height().max(150.0));
                let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                new_root = self.treemap(ui, rect, &response, bvh);
            });
        });
        if let Some(root) = new_root {
            self.root = root;
        }
    }

    /// Legend and node panel in a collapsible box over the 3D view's top-left corner.
    fn details_box(&mut self, ui: &Ui, bvh: &BvhRun, view: Rect) {
        egui::Area::new(egui::Id::new("bvh-details"))
            .fixed_pos(view.min + vec2(8.0, 8.0))
            .constrain_to(view)
            .order(egui::Order::Middle)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(SIDE_WIDTH);
                    egui::CollapsingHeader::new(RichText::new("Details").strong()).id_salt("bvh-details-open").default_open(true).show(ui, |ui| {
                        self.legend(ui);
                        ui.separator();
                        self.node_panel(ui, bvh);
                    });
                });
            });
    }

    /// Pixel grid, legend and node panel, to the right, for runs without a mesh.
    fn side_panel(&mut self, ui: &mut Ui, bvh: &BvhRun, span: Option<(u64, u64)>, side: f32) {
        {
            ui.vertical(|ui| {
                ui.set_width(side);
                let end = span.map_or(u64::MAX, |(_, end)| end);
                self.pixel_grid(ui, bvh, end, side, 240.0);
                ui.separator();
                self.legend(ui);
                ui.separator();
                self.node_panel(ui, bvh);
            });
        }
    }

    /// One sRGBA color per triangle: the hovered node's subtree filled, the trace's visited leaves filled
    /// by traversal order, everything else a wireframe.
    fn triangle_colors(&self, visuals: &egui::Visuals, bvh: &BvhRun, mesh: &crate::bvh::Mesh) -> Vec<u32> {
        let topology = &bvh.topology;
        // alpha 255 fills a triangle, 0 draws it as a wireframe
        let filled = |c: Color32| u32::from_le_bytes([c.r(), c.g(), c.b(), 255]);
        let wire = Color32::from_gray(if visuals.dark_mode { 175 } else { 120 }).lerp_to_gamma(visuals.extreme_bg_color, 0.5);
        let trace = self.trace();
        let lit = self.hovered.filter(|&id| (id as usize) < topology.len());
        let mut colors = vec![u32::from_le_bytes([wire.r(), wire.g(), wire.b(), 0]); mesh.triangles()];
        let mut paint = |leaf: u32, color: Color32| {
            for t in mesh.leaf_triangles(topology, leaf) {
                colors[t] = filled(color);
            }
        };
        for node in [self.framed.filter(|&id| (id as usize) < topology.len()), lit].into_iter().flatten() {
            for leaf in subtree_leaves(topology, node) {
                paint(leaf, HOVER);
            }
        }
        if let Some(t) = trace {
            for (&leaf, visits) in &t.leaf_visits {
                if topology.is_leaf(leaf)
                    && let Some(&k) = visits.first()
                {
                    paint(leaf, heatmap::color(Some((t.leaves - k) as f32), self.scale, visuals.dark_mode));
                }
            }
        }
        colors
    }

    /// What the 3D view shows: triangles lit for the hovered node or colored by the trace, and rays.
    fn scene<'a>(&self, ui: &Ui, bvh: &'a BvhRun, mesh: &'a crate::bvh::Mesh) -> Scene<'a> {
        let topology = &bvh.topology;
        let visuals = ui.visuals();
        let dark = visuals.dark_mode;
        let trace = self.trace();
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (self.hovered, self.framed, trace.map(|t| (self.pixel, t.leaves, t.hit_leaf)), dark, mesh.triangles()).hash(&mut h);
            self.scale.0.to_bits().hash(&mut h);
            self.scale.1.to_bits().hash(&mut h);
            h.finish()
        };

        let mut lines = Vec::new();
        if !self.viewport.at_home() {
            lines.extend(Viewport::frustum(mesh, FRUSTUM));
        }
        let diagonal = {
            let d: [f32; 3] = std::array::from_fn(|k| mesh.bounds[1][k] - mesh.bounds[0][k]);
            (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
        };
        let mut ray = |pixel: u32, color: Color32| {
            let (x, y) = bvh.pixel_xy(pixel);
            let camera = &mesh.camera;
            let dir = camera.ray_direction(x, y, bvh.width, bvh.height);
            let hit_leaf = bvh.traces.get(&pixel).map_or(NONE, |t| t.hit_leaf);
            let length = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt().max(1e-9);
            let t = (hit_leaf != NONE && topology.is_leaf(hit_leaf))
                .then(|| mesh.intersect(camera.position, dir, mesh.leaf_triangles(topology, hit_leaf)))
                .flatten()
                .unwrap_or(diagonal / length);
            let to = std::array::from_fn(|k| camera.position[k] + dir[k] * t);
            lines.push(Line { from: camera.position, to, color });
        };
        if let Some(pixel) = self.pixel {
            ray(pixel, visuals.strong_text_color());
        }
        if let Some(pixel) = self.hover_pixel.filter(|&p| Some(p) != self.pixel) {
            ray(pixel, HOVER);
        }

        Scene {
            mesh,
            mesh_id: mesh.vertices.as_ptr() as usize ^ mesh.vertices.len(),
            colors_key: key,
            lines,
        }
    }

    fn agg(&self) -> &Aggregate {
        &self.aggregate.as_ref().expect("computed in show").1
    }

    fn trace(&self) -> Option<&TraceSummary> {
        self.pixel.and(self.summary.as_ref().map(|s| &s.1))
    }

    fn breadcrumbs(&mut self, ui: &mut Ui, topology: &Topology) {
        let mut path: Vec<u32> = topology.path_to_root(self.root).collect();
        path.reverse();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let skip = path.len().saturating_sub(10);
            if skip > 0 {
                ui.weak("…");
            }
            for (i, &id) in path.iter().enumerate().skip(skip) {
                if i > 0 {
                    ui.weak("›");
                }
                let text = if id == 0 { "root".to_owned() } else { format!("#{id}") };
                let selected = id == self.root;
                if ui.selectable_label(selected, text).on_hover_text(format!("Depth {}, {} triangles", topology.nodes[id as usize].depth, si(topology.nodes[id as usize].subtree_tris as f64))).clicked() {
                    self.root = id;
                }
            }
            ui.weak("· click a node to show its children, the top strip or right-click to go up");
        });
    }

    fn weight(&self, topology: &Topology, id: u32) -> f32 {
        match self.area {
            AreaMetric::SurfaceArea => topology.surface_area(id),
            AreaMetric::TriangleArea => topology.nodes[id as usize].subtree_area,
            AreaMetric::Triangles => topology.nodes[id as usize].subtree_tris as f32,
            AreaMetric::Visits => self.agg().nodes[id as usize].visits as f32,
        }
    }

    /// The strip for the node on view, then one cell per child.
    fn layout(&self, topology: &Topology, rect: Rect) -> Vec<Cell> {
        let mut cells = vec![Cell { id: self.root, rect: Rect::from_min_size(rect.min, vec2(rect.width(), HEADER)), header: true }];
        let body = Rect::from_min_max(rect.min + vec2(0.0, HEADER + GAP), rect.max);
        let items: Vec<(u32, f32)> = topology.children(self.root).iter().map(|&c| (c, self.weight(topology, c))).filter(|&(_, w)| w > 0.0 && w.is_finite()).collect();
        cells.extend(squarify(&items, body).into_iter().map(|(id, r)| Cell { id, rect: r, header: false }));
        cells
    }

    /// Text drawn inside a child's cell: its name, the color's value, and its size.
    fn cell_lines(&self, topology: &Topology, id: u32) -> Vec<String> {
        let node = &topology.nodes[id as usize];
        let name = if topology.is_leaf(id) { format!("leaf #{id}") } else { format!("#{id}") };
        let value = match self.trace() {
            Some(t) => match (t.label(id), t.entered.contains_key(&id)) {
                (Some(label), _) => format!("leaf visits {label}"),
                (None, true) => "entered, no leaves visited".to_owned(),
                (None, false) => "not visited".to_owned(),
            },
            None => match self.color.value(self.agg(), id) {
                Some(v) => format!("{}: {}", self.color.label(), self.color.format(v)),
                None => format!("{}: –", self.color.label()),
            },
        };
        let size = if topology.is_leaf(id) { format!("{} triangle{}", node.tri_count, if node.tri_count == 1 { "" } else { "s" }) } else { format!("{} triangles · {} children", si(node.subtree_tris as f64), topology.children(id).len()) };
        vec![name, value, size]
    }

    /// Draws the treemap and handles hover and clicks. Returns a new root to zoom to.
    fn treemap(&mut self, ui: &Ui, rect: Rect, response: &egui::Response, bvh: &BvhRun) -> Option<u32> {
        let topology = &bvh.topology;
        let visuals = ui.visuals().clone();
        let dark = visuals.dark_mode;
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);

        let cells = self.layout(topology, rect);
        let trace = self.trace();

        let range = match trace {
            Some(t) => (-1.0, t.leaves.saturating_sub(1) as f32),
            None if self.color.is_share() => (0.0, 1.0),
            None => (0.0, self.tree_max.as_ref().map_or(0.0, |t| t.1).max(1e-6)),
        };
        self.scale = range;
        let pointer = response.hover_pos().filter(|p| rect.contains(*p));
        let hovered = pointer.and_then(|p| cells.iter().rposition(|c| c.rect.contains(p)));
        self.hovered = hovered.map(|i| cells[i].id);

        let trace = self.trace();
        let fill = |id: u32| -> Color32 {
            match trace {
                Some(t) => match (t.first_leaf(id), t.entered.contains_key(&id)) {
                    (Some(k), _) => heatmap::color(Some((t.leaves - k) as f32), range, dark),
                    (None, true) => heatmap::color(Some(-1.0), range, dark),
                    (None, false) => heatmap::color(None, range, dark),
                },
                None => heatmap::color(self.color.value(self.agg(), id), range, dark),
            }
        };

        let hit_path: Vec<u32> = trace.map_or_else(Vec::new, |t| topology.path_to_root(t.hit_leaf).collect());

        let font = FontId::proportional(11.0);
        for cell in &cells {
            let r = cell.rect;
            if cell.header {
                painter.rect_filled(r, 0.0, visuals.widgets.inactive.bg_fill);
                let node = &topology.nodes[cell.id as usize];
                let text = if cell.id == 0 {
                    format!("BVH root · {} internal nodes, {} leaves, {} levels · {} triangles", si(topology.internal as f64), si(topology.leaves() as f64), topology.max_depth + 1, si(node.subtree_tris as f64))
                } else {
                    format!("Up from node #{} · depth {} · {} triangles · {} children", cell.id, node.depth, si(node.subtree_tris as f64), topology.children(cell.id).len())
                };
                painter.text(r.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER, text, font.clone(), visuals.text_color());
                continue;
            }
            let r = r.shrink(GAP / 2.0);
            let color = fill(cell.id);
            painter.rect_filled(r, 2.0, color);
            if hit_path.contains(&cell.id) {
                painter.rect_stroke(r, 2.0, Stroke::new(2.5, visuals.strong_text_color()), StrokeKind::Inside);
            }

            // text summary, as many lines as fit; laid out first so leaf hatching can keep clear of it
            let ink = if luminance(color) > 0.45 { Color32::BLACK } else { Color32::WHITE };
            let clip = painter.with_clip_rect(r.shrink(4.0));
            let mut lines = Vec::new();
            let mut y = r.top() + 5.0;
            let mut text_right = r.left();
            for (i, line) in self.cell_lines(topology, cell.id).into_iter().enumerate() {
                let line_font = if i == 0 { FontId::proportional(13.0) } else { font.clone() };
                let galley = clip.layout_no_wrap(line, line_font, ink);
                let size = galley.size();
                if y + size.y > r.bottom() - 4.0 {
                    break;
                }
                text_right = text_right.max(r.left() + 6.0 + size.x);
                lines.push((pos2(r.left() + 6.0, y), galley));
                y += size.y + 1.0;
            }
            if topology.is_leaf(cell.id) {
                // leaves can't be entered: faint diagonal hatching, lighter on dark fills and darker on light
                // ones (the text's contrast rule), kept out from behind the text
                let text = if lines.is_empty() { None } else { Some(Rect::from_min_max(r.min, pos2((text_right + 6.0).min(r.right()), y + 2.0))) };
                hatch(&painter, r, text, ink.gamma_multiply(0.28));
            }
            for (pos, galley) in lines {
                clip.galley(pos, galley, ink);
            }
        }
        if let Some(i) = hovered {
            painter.rect_stroke(cells[i].rect, 0.0, Stroke::new(2.0, HOVER), StrokeKind::Inside);
        }

        if let Some(i) = hovered {
            let cell = &cells[i];
            let tip = self.describe(bvh, cell.id);
            let hint = match (cell.header, topology.is_leaf(cell.id)) {
                (true, _) if cell.id == 0 => None,
                (true, _) => Some("Click to go up to the parent"),
                (false, false) => Some("Click to show its children"),
                (false, true) => Some("A leaf: the end of the tree"),
            };
            let frame_hint = bvh.mesh.as_ref().map(|_| if topology.is_leaf(cell.id) && !cell.header { "Double-click or shift-click to frame its triangles in the 3D view" } else { "Shift-click to frame its triangles in the 3D view" });
            // a pointing hand where a click does something; leaves (and the root strip at the top) keep the arrow
            let clickable = if cell.header { cell.id != 0 } else { !topology.is_leaf(cell.id) };
            if clickable {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            response.clone().on_hover_ui_at_pointer(|ui| {
                ui.label(RichText::new(tip.0).strong());
                ui.label(tip.1);
                if let Some(hint) = hint {
                    ui.weak(hint);
                }
                if let Some(hint) = frame_hint {
                    ui.weak(hint);
                }
            });
            let shift = ui.input(|i| i.modifiers.shift);
            let frame = (response.clicked() && shift) || (response.double_clicked() && !cell.header && topology.is_leaf(cell.id));
            if frame && bvh.mesh.is_some() {
                // the 3D view was drawn before the treemap this frame; it frames the node on the next
                self.frame_request = Some(cell.id);
                ui.ctx().request_repaint();
                return None;
            }
            if response.clicked() {
                return match cell.header {
                    true => Some(topology.nodes[cell.id as usize].parent).filter(|&p| p != NONE),
                    false if !topology.is_leaf(cell.id) => Some(cell.id),
                    false => None,
                };
            }
        }
        if response.secondary_clicked() {
            return Some(topology.nodes[self.root as usize].parent).filter(|&p| p != NONE);
        }
        None
    }

    /// Title and a short body for a node's tooltip.
    fn describe(&self, bvh: &BvhRun, id: u32) -> (String, String) {
        let topology = &bvh.topology;
        let node = &topology.nodes[id as usize];
        let kind = if topology.is_leaf(id) { "leaf" } else { "node" };
        let title = format!("{kind} #{id} · depth {}", node.depth);
        let mut body = format!("{} triangles", si(node.subtree_tris as f64));
        match self.trace() {
            Some(t) => {
                let fetched = t.entered.get(&id).copied().unwrap_or(0);
                body += &format!(" · fetched {fetched}×");
                if let Some(label) = t.label(id) {
                    body += &format!(" · leaf visits {label}");
                }
                if topology.path_to_root(t.hit_leaf).any(|n| n == id) {
                    body += " · contains the closest hit";
                }
            }
            None => {
                let c = &self.agg().nodes[id as usize];
                body += &format!(" · {} visits", si(c.visits as f64));
                if let Some(v) = self.color.value(self.agg(), id) {
                    body += &format!(" · {}: {}", self.color.label(), self.color.format(v));
                }
            }
        }
        (title, body)
    }

    fn legend(&self, ui: &mut Ui) {
        let dark = ui.visuals().dark_mode;
        let (title, lo, hi, range) = match self.trace() {
            Some(t) => ("Leaf visit order".to_owned(), "first".to_owned(), format!("last ({})", t.leaves), (0.0, 1.0)),
            None => (self.color.label().to_owned(), self.color.format(self.scale.0), self.color.format(self.scale.1), (0.0, 1.0)),
        };
        ui.label(RichText::new(title).strong());
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 12.0), Sense::hover());
        let steps = 48;
        for i in 0..steps {
            let t = i as f32 / (steps - 1) as f32;
            // traversal order runs from prominent (first) to receding (last)
            let v = if self.trace().is_some() { 1.0 - t } else { t };
            let x0 = rect.left() + rect.width() * i as f32 / steps as f32;
            let x1 = rect.left() + rect.width() * (i + 1) as f32 / steps as f32;
            ui.painter().rect_filled(Rect::from_min_max(pos2(x0, rect.top()), pos2(x1 + 0.5, rect.bottom())), 0.0, heatmap::color(Some(v), range, dark));
        }
        ui.horizontal(|ui| {
            ui.small(lo);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.small(hi));
        });
        if self.trace().is_none() && !self.color.is_share() {
            ui.small("Log scale over every node in the tree, so colors compare across levels.");
        }
    }

    fn node_panel(&self, ui: &mut Ui, bvh: &BvhRun) {
        let topology = &bvh.topology;
        let id = self.hovered.unwrap_or(self.root);
        let node = &topology.nodes[id as usize];
        let leaf = topology.is_leaf(id);
        ui.label(RichText::new(if self.hovered.is_some() { "Hovered node" } else { "Node on view" }).strong());
        // the label column is sized up front: a grid learns its widths a frame late, and rows change with
        // the hovered node and mode, so labels would otherwise run into values until the next repaint
        let label_width = ["Box surface area", "Closest hit inside", "Served by DRAM", "Triangle tests"]
            .iter()
            .map(|t| ui.painter().layout_no_wrap((*t).to_owned(), egui::TextStyle::Body.resolve(ui.style()), Color32::WHITE).size().x)
            .fold(0.0, f32::max);
        egui::Grid::new("bvh-node").num_columns(2).striped(true).min_col_width(label_width + 8.0).show(ui, |ui| {
            let mut row = |label: &str, value: String| {
                ui.add(egui::Label::new(label).extend());
                ui.add(egui::Label::new(value).extend());
                ui.end_row();
            };
            row("Node", format!("{} #{id} · depth {}", if leaf { "leaf" } else { "internal" }, node.depth));
            if leaf {
                row("Triangles", format!("{} (first #{})", node.tri_count, node.first_tri));
            } else {
                row("Children", format!("{} of {}", topology.children(id).len(), topology.width));
                row("Triangles", si(node.subtree_tris as f64));
            }
            row("Triangle area", format!("{:.4}", node.subtree_area));
            row("Box surface area", format!("{:.4}", topology.surface_area(id)));

            match self.trace() {
                Some(t) => {
                    row("Fetched", format!("{}×", t.entered.get(&id).copied().unwrap_or(0)));
                    row("Leaf visits", t.label(id).unwrap_or_else(|| "none".to_owned()));
                    row("Closest hit inside", if topology.path_to_root(t.hit_leaf).any(|n| n == id) { "yes" } else { "no" }.to_owned());
                }
                None => {
                    let agg = self.agg();
                    let c = &agg.nodes[id as usize];
                    row("Visits", si(c.visits as f64));
                    let pct = |part: u64, whole: u64| if whole > 0 { format!("{} ({:.0}%)", si(part as f64), 100.0 * part as f64 / whole as f64) } else { "–".to_owned() };
                    row("Wasted visits", pct(c.wasted as u64, c.visits as u64));
                    row("Triangle tests", si(agg.subtree_tri_tests[id as usize] as f64));
                    let sectors = c.sectors();
                    for (level, label) in [1, 2, 3, 0].into_iter().map(|i| (i, SERVED_LABELS[i])) {
                        row(&format!("Served by {label}"), pct(c.served[level] as u64, sectors));
                    }
                }
            }
        });
    }

    /// The paper's pixel grid: hue for hit or miss, lightness for leaves visited. Clicking picks the nearest traced pixel.
    fn pixel_grid(&mut self, ui: &mut Ui, bvh: &BvhRun, end_cycle: u64, width: f32, max_height: f32) {
        let (w, h) = (bvh.width as usize, bvh.height as usize);
        if w == 0 || h == 0 {
            return;
        }
        ui.label(RichText::new("Query cost per pixel").strong());
        let dark = ui.visuals().dark_mode;
        let key = (end_cycle, bvh.intervals.len(), dark);
        if self.grid_key != Some(key) || self.grid.is_none() {
            let image = grid_image(bvh, end_cycle, dark, ui.visuals().extreme_bg_color);
            match &mut self.grid {
                Some(texture) => texture.set(image, TextureOptions::NEAREST),
                None => self.grid = Some(ui.ctx().load_texture("bvh-pixel-grid", image, TextureOptions::NEAREST)),
            }
            self.grid_key = Some(key);
        }
        let texture = self.grid.as_ref().unwrap();
        let scale = (width / w as f32).min(max_height.max(80.0) / h as f32);
        let size = vec2(w as f32 * scale, h as f32 * scale);
        let response = ui.add(egui::Image::new(texture).fit_to_exact_size(size).sense(Sense::click()));
        let rect = response.rect;
        let to_pixel = |p: egui::Pos2| {
            let x = (((p.x - rect.left()) / scale) as usize).min(w - 1) as u32;
            let row = (((p.y - rect.top()) / scale) as usize).min(h - 1);
            (x, (h - 1 - row) as u32) // rays are generated with y up
        };
        let to_screen = |pixel: u32| {
            let (x, y) = bvh.pixel_xy(pixel);
            pos2(rect.left() + (x as f32 + 0.5) * scale, rect.top() + ((h as u32 - 1 - y) as f32 + 0.5) * scale)
        };

        let painter = ui.painter_at(rect);
        let stride = bvh.topology.trace_stride as f32;

        // while a treemap cell is hovered: how often each traced pixel's ray fetched that node
        match self.hovered {
            Some(node) => {
                let stale = self.highlight.as_ref().is_none_or(|h| h.node != node || h.traces != bvh.traces.len() || h.end_cycle != end_cycle);
                if stale {
                    self.highlight = Some(Highlight::new(bvh, node, end_cycle));
                }
            }
            None => self.highlight = None,
        }
        if let Some(hl) = &self.highlight {
            painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color.gamma_multiply(0.8));
            let side = (stride * scale * 0.7).clamp(3.0, 14.0);
            let faint = ui.visuals().weak_text_color().gamma_multiply(0.5);
            for &(pixel, count) in &hl.counts {
                let c = to_screen(pixel);
                if count == 0 {
                    painter.circle_filled(c, 1.0, faint);
                } else {
                    painter.rect_filled(Rect::from_center_size(c, vec2(side, side)), 1.0, fetch_color(count, hl.max, ui.visuals().extreme_bg_color));
                }
            }
        } else if stride * scale >= 6.0 {
            // mark the traced pixels when they are far enough apart to tell apart
            let mark = ui.visuals().weak_text_color().gamma_multiply(0.6);
            for &pixel in bvh.traces.keys() {
                painter.circle_filled(to_screen(pixel), 1.0, mark);
            }
        }
        if let Some(pixel) = self.pixel {
            let c = to_screen(pixel);
            let half = (scale * 0.5).max(3.0);
            painter.rect_stroke(Rect::from_center_size(c, vec2(half, half) * 2.0), 0.0, Stroke::new(2.0, HOVER), StrokeKind::Outside);
        }

        // the traced pixel nearest the pointer, whose ray the 3D view draws (a frame later, so ask for one)
        let hover_pixel = response.hover_pos().and_then(|p| {
            let (x, y) = to_pixel(p);
            bvh.nearest_traced(x, y)
        });
        if hover_pixel != self.hover_pixel {
            self.hover_pixel = hover_pixel;
            ui.ctx().request_repaint();
        }
        if let Some(p) = response.hover_pos() {
            let (x, y) = to_pixel(p);
            let pixel = y * bvh.width + x;
            let cost = bvh.pixels.get(pixel as usize).copied().flatten().filter(|c| c.cycle <= end_cycle);
            let nearest = bvh.nearest_traced(x, y);
            response.clone().on_hover_ui_at_pointer(|ui| {
                ui.label(RichText::new(format!("Pixel ({x}, {y})")).strong());
                match cost {
                    Some(c) => {
                        ui.label(format!("{} · {} leaves · {} internal nodes visited", if c.hit { "hit" } else { "miss" }, c.leaves, c.nodes));
                    }
                    None => {
                        ui.label("not rendered yet in the selection");
                    }
                }
                match nearest {
                    Some(n) => {
                        let (nx, ny) = bvh.pixel_xy(n);
                        ui.weak(format!("Click to show the traversal of pixel ({nx}, {ny})"));
                    }
                    None => {
                        ui.weak(format!("Traversals are recorded for every {}th pixel", bvh.topology.trace_stride));
                    }
                }
            });
            if response.clicked() && let Some(n) = nearest {
                self.pixel = Some(n);
            }
        }

        // color bars, as in the paper: one per hue, lightness by leaves visited; while a node is hovered,
        // one bar for its fetches instead. The space stays the same so the panel below doesn't jump.
        let bars: Vec<(&str, Color32, u16)> = [("Hit", HIT, bvh.max_leaves[0]), ("Miss", MISS, bvh.max_leaves[1])].into_iter().filter(|b| b.2 > 0).collect();
        let background = ui.visuals().extreme_bg_color;
        ui.vertical(|ui| {
            ui.set_min_height(bars.len().max(1) as f32 * (ui.spacing().interact_size.y));
            match &self.highlight {
                Some(hl) => {
                    let hit = hl.counts.iter().filter(|c| c.1 > 0).count();
                    if hl.max == 0 {
                        ui.small(format!("No traced pixel's ray fetched #{}", hl.node));
                    } else {
                        ui.horizontal(|ui| {
                            ui.small(format!("Fetches of #{}: 1", hl.node));
                            color_bar(ui, |t| fetch_color(1 + (t * hl.max.saturating_sub(1) as f32).round() as u32, hl.max, background));
                            ui.small(hl.max.to_string());
                        });
                    }
                    ui.small(format!("{hit} of {} traced pixels' rays fetched it (every {}th pixel is traced)", hl.counts.len(), bvh.topology.trace_stride));
                }
                None => {
                    for (label, hue, max) in &bars {
                        ui.horizontal(|ui| {
                            ui.small(format!("{label}: leaves 0"));
                            color_bar(ui, |t| shade(*hue, t, background));
                            ui.small(max.to_string());
                        });
                    }
                }
            }
        });
    }
}

/// Spacing of the hatching on leaf cells, along each axis.
const HATCH_SPACING: f32 = 8.0;

/// Diagonal hatching (bottom-left to top-right) over `rect`, leaving `keep_clear` (top-left aligned, such as
/// a text block) untouched. Lines sit on a screen-wide grid so neighboring leaves' stripes line up.
fn hatch(painter: &egui::Painter, rect: Rect, keep_clear: Option<Rect>, color: Color32) {
    // the parts of `rect` outside `keep_clear`: the band below it and the strip to its right
    let regions = match keep_clear {
        Some(text) => vec![
            Rect::from_min_max(pos2(rect.left(), text.bottom()), rect.max),
            Rect::from_min_max(pos2(text.right(), rect.top()), pos2(rect.right(), text.bottom())),
        ],
        None => vec![rect],
    };
    let stroke = Stroke::new(1.0, color);
    let first = ((rect.left() + rect.top()) / HATCH_SPACING).floor() as i32;
    let last = ((rect.right() + rect.bottom()) / HATCH_SPACING).ceil() as i32;
    for region in regions.into_iter().filter(|r| r.width() > 0.0 && r.height() > 0.0) {
        let clip = painter.with_clip_rect(region.intersect(rect));
        for k in first..=last {
            // the line x + y = c, drawn across the cell's full height and clipped
            let c = k as f32 * HATCH_SPACING;
            clip.line_segment([pos2(c - rect.bottom(), rect.bottom()), pos2(c - rect.top(), rect.top())], stroke);
        }
    }
}

/// A small horizontal color bar; `color` maps 0..=1 along it.
fn color_bar(ui: &mut Ui, color: impl Fn(f32) -> Color32) {
    let (bar, _) = ui.allocate_exact_size(vec2(110.0, 10.0), Sense::hover());
    let steps = 32;
    for i in 0..steps {
        let t = i as f32 / (steps - 1) as f32;
        let x0 = bar.left() + bar.width() * i as f32 / steps as f32;
        let x1 = bar.left() + bar.width() * (i + 1) as f32 / steps as f32;
        ui.painter().rect_filled(Rect::from_min_max(pos2(x0, bar.top()), pos2(x1 + 0.5, bar.bottom())), 0.0, color(t));
    }
}

/// Pixel highlight for a ray that fetched the hovered node `count` times (at least once): the
/// treemap's hover yellow, from dim for one fetch to full at the most fetches of any traced pixel.
fn fetch_color(count: u32, max: u32, background: Color32) -> Color32 {
    let t = if max > 1 { (count.saturating_sub(1)) as f32 / (max - 1) as f32 } else { 1.0 };
    background.lerp_to_gamma(HOVER, 0.35 + 0.65 * t.clamp(0.0, 1.0))
}

/// Leaves under `node` (the node itself if it is one).
fn subtree_leaves(topology: &Topology, node: u32) -> impl Iterator<Item = u32> + '_ {
    let mut stack = vec![node];
    std::iter::from_fn(move || {
        while let Some(id) = stack.pop() {
            if topology.is_leaf(id) {
                return Some(id);
            }
            stack.extend_from_slice(topology.children(id));
        }
        None
    })
}

/// Relative luminance in 0..=1, to pick text that reads on a fill.
fn luminance(c: Color32) -> f32 {
    (0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32) / 255.0
}

/// `t` in 0..=1 from the background (cheap) to the full hue (expensive).
fn shade(hue: Color32, t: f32, background: Color32) -> Color32 {
    background.lerp_to_gamma(hue, 0.2 + 0.8 * t)
}

fn grid_image(bvh: &BvhRun, end_cycle: u64, dark: bool, background: Color32) -> ColorImage {
    let (w, h) = (bvh.width as usize, bvh.height as usize);
    let none = heatmap::color(None, (0.0, 1.0), dark);
    let scale = bvh.max_leaves.map(|m| (m as f32).ln_1p().max(1e-6));
    let mut pixels = vec![none; w * h];
    for (i, cost) in bvh.pixels.iter().enumerate() {
        let Some(c) = cost.filter(|c| c.cycle <= end_cycle) else { continue };
        let class = usize::from(!c.hit);
        let t = (c.leaves as f32).ln_1p() / scale[class];
        let (x, y) = (i % w, i / w);
        pixels[(h - 1 - y) * w + x] = shade(if c.hit { HIT } else { MISS }, t.clamp(0.0, 1.0), background);
    }
    ColorImage::new([w, h], pixels)
}

/// Squarified treemap layout (Bruls, Huizing & van Wijk 2000): places `items` (id, weight) in `rect`
/// with areas proportional to their weights and aspect ratios kept near 1.
fn squarify(items: &[(u32, f32)], rect: Rect) -> Vec<(u32, Rect)> {
    let mut items = items.to_vec();
    items.sort_by(|a, b| b.1.total_cmp(&a.1));
    let total: f32 = items.iter().map(|i| i.1).sum();
    let mut out = Vec::with_capacity(items.len());
    if total.is_nan() || total <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return out;
    }
    let scale = rect.width() * rect.height() / total;
    let mut free = rect;
    let mut row: Vec<(u32, f32)> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let side = free.width().min(free.height());
        let area = items[i].1 * scale;
        let with = {
            let mut r = row.clone();
            r.push((items[i].0, area));
            worst(&r, side)
        };
        if row.is_empty() || worst(&row, side) >= with {
            row.push((items[i].0, area));
            i += 1;
        } else {
            free = lay_row(&row, free, &mut out);
            row.clear();
        }
    }
    if !row.is_empty() {
        lay_row(&row, free, &mut out);
    }
    out
}

/// Worst aspect ratio of a row of areas laid along a side of length `side`.
fn worst(row: &[(u32, f32)], side: f32) -> f32 {
    let sum: f32 = row.iter().map(|r| r.1).sum();
    if sum <= 0.0 || side <= 0.0 {
        return f32::INFINITY;
    }
    row.iter().map(|&(_, a)| (side * side * a / (sum * sum)).max(sum * sum / (side * side * a))).fold(0.0, f32::max)
}

/// Lays a row along the shorter side of `free` and returns the space left.
fn lay_row(row: &[(u32, f32)], free: Rect, out: &mut Vec<(u32, Rect)>) -> Rect {
    let sum: f32 = row.iter().map(|r| r.1).sum();
    if free.width() >= free.height() {
        // a column on the left
        let thickness = (sum / free.height()).min(free.width());
        let mut y = free.top();
        for &(id, a) in row {
            let h = a / thickness;
            out.push((id, Rect::from_min_size(pos2(free.left(), y), vec2(thickness, h))));
            y += h;
        }
        Rect::from_min_max(pos2(free.left() + thickness, free.top()), free.max)
    } else {
        // a row along the top
        let thickness = (sum / free.width()).min(free.height());
        let mut x = free.left();
        for &(id, a) in row {
            let w = a / thickness;
            out.push((id, Rect::from_min_size(pos2(x, free.top()), vec2(w, thickness))));
            x += w;
        }
        Rect::from_min_max(pos2(free.left(), free.top() + thickness), free.max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squarify_fills_the_rect_with_proportional_areas() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(6.0, 4.0));
        // the example from Bruls et al.
        let items: Vec<(u32, f32)> = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0].iter().enumerate().map(|(i, &w)| (i as u32, w)).collect();
        let cells = squarify(&items, rect);
        assert_eq!(cells.len(), 7);
        let total: f32 = cells.iter().map(|(_, r)| r.area()).sum();
        assert!((total - 24.0).abs() < 1e-3);
        for ((_, r), (_, w)) in cells.iter().zip(&items) {
            assert!((r.area() - w).abs() < 1e-3, "area {} for weight {w}", r.area());
            assert!(rect.expand(1e-3).contains_rect(*r));
        }
        // the first two items share the left column: 3 wide... each 3 x 2
        assert!((cells[0].1.width() - 3.0).abs() < 1e-3 && (cells[0].1.height() - 2.0).abs() < 1e-3);
        // no overlaps
        for (i, (_, a)) in cells.iter().enumerate() {
            for (_, b) in &cells[i + 1..] {
                assert!(a.intersect(*b).area() < 1e-3);
            }
        }
    }

    #[test]
    fn highlight_counts_fetches_of_the_hovered_node_per_traced_pixel() {
        use crate::bvh::{Interval, Topology, tests::{sample_interval, sample_topology}};
        let mut bvh = BvhRun::new(Topology::decode(&sample_topology()).unwrap(), 8, 8);
        bvh.ingest(Interval::decode(&sample_interval(200)).unwrap());
        // pixel 0's ray fetched 0, 1, 3, 1, 4, 3
        let fetches = |node| Highlight::new(&bvh, node, u64::MAX).counts;
        assert_eq!(fetches(1), [(0, 2)]);
        assert_eq!(fetches(4), [(0, 1)]);
        assert_eq!(fetches(2), [(0, 0)], "a traced pixel whose ray never fetched the node still counts, as 0");
        assert_eq!(Highlight::new(&bvh, 3, u64::MAX).max, 2);
        assert!(Highlight::new(&bvh, 1, 150).counts.is_empty(), "pixel 0 finished at cycle 200, after the selection");

        let bg = Color32::BLACK;
        assert_ne!(fetch_color(1, 2, bg), fetch_color(2, 2, bg), "more fetches, brighter");
        assert_eq!(fetch_color(2, 2, bg), bg.lerp_to_gamma(HOVER, 1.0));
    }

    #[test]
    fn subtree_leaves_walks_down_to_the_leaves() {
        use crate::bvh::{Topology, tests::sample_topology};
        // root 0 has internal 1 and leaf 2; 1 has leaves 3 and 4
        let topology = Topology::decode(&sample_topology()).unwrap();
        let mut all: Vec<u32> = subtree_leaves(&topology, 0).collect();
        all.sort();
        assert_eq!(all, [2, 3, 4]);
        let mut under_1: Vec<u32> = subtree_leaves(&topology, 1).collect();
        under_1.sort();
        assert_eq!(under_1, [3, 4]);
        assert_eq!(subtree_leaves(&topology, 2).collect::<Vec<_>>(), [2], "a leaf is its own subtree");
    }

    #[test]
    fn squarify_skips_empty_input() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(10.0, 10.0));
        assert!(squarify(&[], rect).is_empty());
        assert!(squarify(&[(1, 0.0)], rect).is_empty());
    }
}
