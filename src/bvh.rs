//! BVH data streamed by Arches for the treemap view: the BVH message (topology, sent once after HELLO)
//! and one BVH_STATS message after each STATS. Layouts are documented in Arches'
//! src/arches-v2/units/trax/bvh-probe.hpp.
//!
//! Node ids are unified: internal nodes are `0..internal`, leaves (triangle blocks) follow.

use std::collections::HashMap;

use anyhow::{Context as _, bail};

/// Marks "no node": the root's parent, or the hit leaf of a ray that missed.
pub const NONE: u32 = u32::MAX;

/// Which level of the memory hierarchy served a node fetch, indexing `NodeCounters::served`.
pub const SERVED_LABELS: [&str; 4] = ["DRAM", "L1d$", "L2$", "L3$"];

#[derive(Debug, Clone, Copy, Default)]
pub struct Node {
    pub parent: u32,
    /// `min.xyz, max.xyz`, the dequantized box the parent stores for this node.
    pub bounds: [f32; 6],
    /// Leaves: number of triangles and their summed area. Internal nodes: 0.
    pub tri_count: u8,
    pub tri_area: f32,
    /// Leaves: index of the first triangle in the mesh.
    pub first_tri: u32,
    child_start: u32,
    child_count: u8,

    // derived from the tree
    pub depth: u16,
    pub subtree_tris: u32,
    pub subtree_area: f32,
}

#[derive(Debug, Clone, Default)]
pub struct Topology {
    /// Maximum children per internal node.
    pub width: u32,
    pub internal: u32,
    /// Traces are recorded for pixels whose x and y are both multiples of this.
    pub trace_stride: u32,
    pub nodes: Vec<Node>,
    children: Vec<u32>,
    /// Node ids from the root down, level by level; reversed, every child comes before its parent.
    order: Vec<u32>,
    pub max_depth: u16,
}

impl Topology {
    pub fn decode(payload: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader::new(payload);
        let version = r.u32()?;
        if version != 1 {
            bail!("BVH version {version} is not supported");
        }
        let width = r.u32()?;
        let internal = r.u32()?;
        let leaves = r.u32()?;
        let trace_stride = r.u32()?;
        let total = internal as usize + leaves as usize;
        if total == 0 || total > payload.len() / 38 + 1 {
            bail!("BVH node count {total} does not fit a {} byte message", payload.len());
        }

        let mut nodes = Vec::with_capacity(total);
        let mut children = Vec::with_capacity(total);
        for id in 0..total {
            let parent = r.u32()?;
            let mut bounds = [0.0; 6];
            for b in &mut bounds {
                *b = r.f32()?;
            }
            let tri_area = r.f32()?;
            let first_tri = r.u32()?;
            let tri_count = r.u8()?;
            let child_count = r.u8()?;
            let child_start = children.len() as u32;
            for _ in 0..child_count {
                let child = r.u32()?;
                if child as usize >= total {
                    bail!("BVH node {id} has child {child} out of range");
                }
                children.push(child);
            }
            if parent != NONE && parent as usize >= total {
                bail!("BVH node {id} has parent {parent} out of range");
            }
            nodes.push(Node { parent, bounds, tri_count, tri_area, first_tri, child_start, child_count, ..Default::default() });
        }
        if !r.is_empty() {
            bail!("BVH has {} trailing bytes", r.remaining());
        }

        let mut topology = Topology { width, internal, trace_stride, nodes, children, order: Vec::new(), max_depth: 0 };
        topology.derive();
        Ok(topology)
    }

    /// Depths and subtree totals, walking from the root so the id order doesn't matter.
    fn derive(&mut self) {
        let mut order = Vec::with_capacity(self.nodes.len());
        order.push(0u32);
        let mut i = 0;
        while i < order.len() {
            let id = order[i];
            let depth = self.nodes[id as usize].depth + 1;
            let (start, count) = (self.nodes[id as usize].child_start as usize, self.nodes[id as usize].child_count as usize);
            for k in start..start + count {
                let child = self.children[k];
                self.nodes[child as usize].depth = depth;
                order.push(child);
            }
            i += 1;
        }
        for &id in order.iter().rev() {
            let node = &mut self.nodes[id as usize];
            node.subtree_tris += node.tri_count as u32;
            node.subtree_area += node.tri_area;
            let (parent, tris, area, depth) = (node.parent, node.subtree_tris, node.subtree_area, node.depth);
            self.max_depth = self.max_depth.max(depth);
            if parent != NONE {
                let p = &mut self.nodes[parent as usize];
                p.subtree_tris += tris;
                p.subtree_area += area;
            }
        }
        self.order = order;
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn leaves(&self) -> u32 {
        self.nodes.len() as u32 - self.internal
    }

    pub fn is_leaf(&self, id: u32) -> bool {
        id >= self.internal
    }

    pub fn children(&self, id: u32) -> &[u32] {
        let node = &self.nodes[id as usize];
        &self.children[node.child_start as usize..node.child_start as usize + node.child_count as usize]
    }

    /// Surface area of the node's box: the SAH's measure of how likely a ray is to enter it.
    pub fn surface_area(&self, id: u32) -> f32 {
        let b = &self.nodes[id as usize].bounds;
        let (x, y, z) = ((b[3] - b[0]).max(0.0), (b[4] - b[1]).max(0.0), (b[5] - b[2]).max(0.0));
        2.0 * (x * y + y * z + z * x)
    }

    /// `id` and its ancestors up to the root.
    pub fn path_to_root(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        std::iter::successors((id != NONE).then_some(id), |&n| Some(self.nodes[n as usize].parent).filter(|&p| p != NONE))
    }

}

/// Counters for one node over an interval or a range of them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NodeCounters {
    /// Fetches of the node, restart revisits included.
    pub visits: u32,
    /// Visits by rays whose closest hit is not in this node's subtree.
    pub wasted: u32,
    /// Triangle intersection tests (leaves only).
    pub tri_tests: u32,
    /// 32 B sectors fetched, by the level that served them; indexed like `SERVED_LABELS`.
    pub served: [u32; 4],
}

impl NodeCounters {
    fn add(&mut self, other: &NodeCounters) {
        self.visits = self.visits.saturating_add(other.visits);
        self.wasted = self.wasted.saturating_add(other.wasted);
        self.tri_tests = self.tri_tests.saturating_add(other.tri_tests);
        for (a, b) in self.served.iter_mut().zip(other.served) {
            *a = a.saturating_add(b);
        }
    }

    pub fn sectors(&self) -> u64 {
        self.served.iter().map(|&s| s as u64).sum()
    }
}

/// One finished primary ray: the query cost of its pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayRecord {
    pub pixel: u32,
    /// Leaf holding the closest hit, or `NONE` on a miss.
    pub hit_leaf: u32,
    /// Internal nodes visited.
    pub nodes: u16,
    /// Leaves visited.
    pub leaves: u16,
}

/// Every node a sampled pixel's ray visited, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Trace {
    pub pixel: u32,
    pub hit_leaf: u32,
    pub visits: Vec<u32>,
}

/// The contents of one BVH_STATS message.
#[derive(Debug, Clone, Default)]
pub struct Interval {
    pub cycle: u64,
    /// Sorted by node id; nodes without activity are left out.
    pub nodes: Vec<(u32, NodeCounters)>,
    pub rays: Vec<RayRecord>,
    pub traces: Vec<Trace>,
}

impl Interval {
    pub fn decode(payload: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader::new(payload);
        let cycle = r.u64()?;
        let n = r.count(32)?;
        let mut nodes = Vec::with_capacity(n);
        for _ in 0..n {
            let id = r.u32()?;
            let counters = NodeCounters { visits: r.u32()?, wasted: r.u32()?, tri_tests: r.u32()?, served: [r.u32()?, r.u32()?, r.u32()?, r.u32()?] };
            nodes.push((id, counters));
        }
        let n = r.count(12)?;
        let mut rays = Vec::with_capacity(n);
        for _ in 0..n {
            rays.push(RayRecord { pixel: r.u32()?, hit_leaf: r.u32()?, nodes: r.u16()?, leaves: r.u16()? });
        }
        let n = r.count(12)?;
        let mut traces = Vec::with_capacity(n);
        for _ in 0..n {
            let pixel = r.u32()?;
            let hit_leaf = r.u32()?;
            let len = r.count(4)?;
            let visits = (0..len).map(|_| r.u32()).collect::<anyhow::Result<_>>()?;
            traces.push(Trace { pixel, hit_leaf, visits });
        }
        if !r.is_empty() {
            bail!("BVH_STATS has {} trailing bytes", r.remaining());
        }
        Ok(Interval { cycle, nodes, rays, traces })
    }
}

/// Query cost of a pixel, once its ray has finished.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PixelCost {
    pub hit: bool,
    pub nodes: u16,
    pub leaves: u16,
    /// End cycle of the interval in which the ray finished.
    pub cycle: u64,
}

/// All BVH data of a run.
#[derive(Default)]
pub struct BvhRun {
    pub topology: Topology,
    pub width: u32,
    pub height: u32,
    /// Per-node counters of each interval, in arrival order.
    pub intervals: Vec<(u64, Vec<(u32, NodeCounters)>)>,
    /// Indexed by pixel (`y * width + x`, y up as Arches generates rays); `None` until its ray finishes.
    pub pixels: Vec<Option<PixelCost>>,
    pub traces: HashMap<u32, Trace>,
    /// Most leaves any hitting / missing ray visited, for the pixel grid's color scales.
    pub max_leaves: [u16; 2],
    /// The scene, for the 3D view; absent from older Arches builds.
    pub mesh: Option<Mesh>,
}

impl BvhRun {
    pub fn new(topology: Topology, width: u32, height: u32) -> Self {
        let pixels = vec![None; width as usize * height as usize];
        Self { topology, width, height, pixels, ..Default::default() }
    }

    pub fn ingest(&mut self, interval: Interval) {
        let len = self.topology.len() as u32;
        for ray in &interval.rays {
            let Some(slot) = self.pixels.get_mut(ray.pixel as usize) else { continue };
            let hit = ray.hit_leaf != NONE;
            *slot = Some(PixelCost { hit, nodes: ray.nodes, leaves: ray.leaves, cycle: interval.cycle });
            let max = &mut self.max_leaves[usize::from(!hit)];
            *max = (*max).max(ray.leaves);
        }
        for trace in interval.traces {
            self.traces.insert(trace.pixel, trace);
        }
        let nodes = interval.nodes.into_iter().filter(|(id, _)| *id < len).collect();
        self.intervals.push((interval.cycle, nodes));
    }

    /// Per-node counters over the intervals ending in `(start, end]`, or the whole run for `None`.
    pub fn sum(&self, span: Option<(u64, u64)>) -> Aggregate {
        let mut agg = Aggregate { nodes: vec![NodeCounters::default(); self.topology.len()], subtree_tri_tests: Vec::new() };
        for (cycle, counters) in &self.intervals {
            if span.is_some_and(|(start, end)| *cycle <= start || *cycle > end) {
                continue;
            }
            agg.add(counters);
        }
        agg.finish(&self.topology);
        agg
    }

    /// Number of intervals ending at or before `end`: the frame so far, as of that cycle.
    pub fn intervals_until(&self, end: u64) -> usize {
        self.intervals.partition_point(|(cycle, _)| *cycle <= end)
    }

    /// Counters summed over the first `count` intervals, from the start of the frame.
    pub fn sum_first(&self, count: usize) -> Aggregate {
        let mut agg = Aggregate { nodes: vec![NodeCounters::default(); self.topology.len()], subtree_tri_tests: Vec::new() };
        self.extend(&mut agg, 0, count);
        agg
    }

    /// Adds intervals `from..to` to `agg`, so a running total grows without summing the frame again.
    pub fn extend(&self, agg: &mut Aggregate, from: usize, to: usize) {
        for (_, counters) in &self.intervals[from.min(self.intervals.len())..to.min(self.intervals.len())] {
            agg.add(counters);
        }
        agg.finish(&self.topology);
    }

    pub fn pixel_xy(&self, pixel: u32) -> (u32, u32) {
        (pixel % self.width.max(1), pixel / self.width.max(1))
    }

    /// The traced pixel nearest `(x, y)`.
    pub fn nearest_traced(&self, x: u32, y: u32) -> Option<u32> {
        let stride = self.topology.trace_stride;
        if stride == 0 {
            return None;
        }
        let snap = |v: u32, limit: u32| ((v + stride / 2) / stride * stride).min((limit.saturating_sub(1)) / stride * stride);
        let pixel = snap(y, self.height) * self.width + snap(x, self.width);
        self.traces.contains_key(&pixel).then_some(pixel)
    }
}

/// Counters summed over the selection.
pub struct Aggregate {
    pub nodes: Vec<NodeCounters>,
    /// Triangle tests in each node's subtree.
    pub subtree_tri_tests: Vec<u64>,
}

impl Aggregate {
    fn add(&mut self, counters: &[(u32, NodeCounters)]) {
        for (id, c) in counters {
            self.nodes[*id as usize].add(c);
        }
    }

    /// Triangle tests happen in leaves only; gives each internal node the total of its subtree.
    fn finish(&mut self, topology: &Topology) {
        self.subtree_tri_tests = self.nodes.iter().map(|c| c.tri_tests as u64).collect();
        for &id in topology.order.iter().rev() {
            let parent = topology.nodes[id as usize].parent;
            if parent != NONE {
                self.subtree_tri_tests[parent as usize] += self.subtree_tri_tests[id as usize];
            }
        }
    }
}

/// What a trace says about each node, for labeling the treemap the way the paper does.
#[derive(Debug, Default)]
pub struct TraceSummary {
    /// Leaf visits in traversal order (1-based) within each node's subtree, for nodes with any.
    pub leaf_visits: HashMap<u32, Vec<u32>>,
    /// How often the ray fetched each node; the ancestors of fetched nodes are present with 0 if never
    /// fetched themselves (the trace can start below them after a restart's short stack drain).
    pub entered: HashMap<u32, u32>,
    /// Number of leaf visits in the whole trace.
    pub leaves: u32,
    pub hit_leaf: u32,
}

impl TraceSummary {
    pub fn new(topology: &Topology, trace: &Trace) -> Self {
        let mut summary = TraceSummary { hit_leaf: trace.hit_leaf, ..Default::default() };
        for &id in &trace.visits {
            if id as usize >= topology.len() {
                continue;
            }
            let leaf = topology.is_leaf(id);
            if leaf {
                summary.leaves += 1;
            }
            for n in topology.path_to_root(id) {
                *summary.entered.entry(n).or_default() += u32::from(n == id);
                if leaf {
                    let list = summary.leaf_visits.entry(n).or_default();
                    if list.last() != Some(&summary.leaves) {
                        list.push(summary.leaves);
                    }
                }
            }
        }
        summary
    }

    /// First leaf visit inside the node, for its color.
    pub fn first_leaf(&self, id: u32) -> Option<u32> {
        self.leaf_visits.get(&id).and_then(|v| v.first().copied())
    }

    /// The node's leaf visits as compact ranges, such as `3–5, 9`. With restarts a subtree can be
    /// re-entered later, so unlike the paper's depth-first traversals this is not always one range.
    pub fn label(&self, id: u32) -> Option<String> {
        self.leaf_visits.get(&id).map(|v| ranges(v))
    }
}

/// Formats ascending numbers as ranges: `[1, 2, 3, 7]` gives `1–3, 7`.
pub fn ranges(values: &[u32]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < values.len() {
        let start = values[i];
        let mut end = start;
        while i + 1 < values.len() && values[i + 1] == end + 1 {
            end += 1;
            i += 1;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        if end == start {
            out.push_str(&start.to_string());
        } else {
            out.push_str(&format!("{start}–{end}"));
        }
        i += 1;
    }
    out
}

/// Arches' `rtm::Camera`: a ray through image coordinates `u`, `v` in -0.5..=0.5 (y up) has direction
/// `x * u + y * v - z` from `position`. `x` and `y` are scaled by the field of view and aspect.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ArchesCamera {
    pub position: [f32; 3],
    pub x: [f32; 3],
    pub y: [f32; 3],
    pub z: [f32; 3],
}

impl ArchesCamera {
    /// Direction of the primary ray through the center of pixel `(px, py)` of a `width` x `height` frame.
    pub fn ray_direction(&self, px: u32, py: u32, width: u32, height: u32) -> [f32; 3] {
        let u = (px as f32 + 0.5) / width as f32 - 0.5;
        let v = (py as f32 + 0.5) / height as f32 - 0.5;
        std::array::from_fn(|k| self.x[k] * u + self.y[k] * v - self.z[k])
    }
}

/// The scene from the MESH message: the camera and every triangle, in BVH leaf order.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub camera: ArchesCamera,
    pub bounds: [[f32; 3]; 2],
    /// Three vertices per triangle, dequantized.
    pub vertices: Vec<[f32; 3]>,
    /// Leaf `l`'s triangles are `leaf_first[l]..leaf_first[l + 1]`, filled in by [`Mesh::link`].
    pub leaf_first: Vec<u32>,
}

impl Mesh {
    pub fn decode(payload: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader::new(payload);
        let version = r.u32()?;
        if version != 1 {
            bail!("unsupported MESH version {version}");
        }
        let mut vec3 = || -> anyhow::Result<[f32; 3]> { Ok([r.f32()?, r.f32()?, r.f32()?]) };
        let camera = ArchesCamera { position: vec3()?, x: vec3()?, y: vec3()?, z: vec3()? };
        let bounds = [vec3()?, vec3()?];
        let count = r.count(18)?;
        let scale: [f32; 3] = std::array::from_fn(|k| (bounds[1][k] - bounds[0][k]) / 65535.0);
        let mut vertices = Vec::with_capacity(count * 3);
        for _ in 0..count * 3 {
            let q = [r.u16()?, r.u16()?, r.u16()?];
            vertices.push(std::array::from_fn(|k| bounds[0][k] + q[k] as f32 * scale[k]));
        }
        if !r.is_empty() {
            bail!("{} trailing bytes", r.remaining());
        }
        Ok(Self { camera, bounds, vertices, leaf_first: Vec::new() })
    }

    pub fn triangles(&self) -> usize {
        self.vertices.len() / 3
    }

    /// Maps leaves to their triangles; fails if the mesh doesn't hold exactly the leaves' triangles.
    pub fn link(&mut self, topology: &Topology) -> anyhow::Result<()> {
        let mut first = Vec::with_capacity(topology.leaves() as usize + 1);
        let mut at = 0u32;
        for leaf in topology.internal..topology.len() as u32 {
            first.push(at);
            at += topology.nodes[leaf as usize].tri_count as u32;
        }
        first.push(at);
        if at as usize != self.triangles() {
            bail!("MESH has {} triangles, the BVH's leaves {at}", self.triangles());
        }
        self.leaf_first = first;
        Ok(())
    }

    /// Triangle indices of leaf node `id`.
    pub fn leaf_triangles(&self, topology: &Topology, id: u32) -> std::ops::Range<usize> {
        let l = (id - topology.internal) as usize;
        match (self.leaf_first.get(l), self.leaf_first.get(l + 1)) {
            (Some(&a), Some(&b)) => a as usize..b as usize,
            _ => 0..0,
        }
    }

    /// Distance along `dir` (not normalized) to the closest of `tris` the ray hits.
    pub fn intersect(&self, origin: [f32; 3], dir: [f32; 3], tris: impl Iterator<Item = usize>) -> Option<f32> {
        let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let mut best: Option<f32> = None;
        for t in tris {
            let [v0, v1, v2] = [self.vertices[3 * t], self.vertices[3 * t + 1], self.vertices[3 * t + 2]];
            let (e1, e2) = (sub(v1, v0), sub(v2, v0));
            let p = cross(dir, e2);
            let det = dot(e1, p);
            if det.abs() < 1e-12 {
                continue;
            }
            let s = sub(origin, v0);
            let u = dot(s, p) / det;
            let q = cross(s, e1);
            let v = dot(dir, q) / det;
            let eps = 1e-4;
            if u < -eps || v < -eps || u + v > 1.0 + eps {
                continue;
            }
            let dist = dot(e2, q) / det;
            if dist > 0.0 && best.is_none_or(|b| dist < b) {
                best = Some(dist);
            }
        }
        best
    }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn take<const N: usize>(&mut self) -> anyhow::Result<[u8; N]> {
        let bytes = self.data.get(self.at..self.at + N).context("message is too short")?;
        self.at += N;
        Ok(bytes.try_into().unwrap())
    }

    fn u8(&mut self) -> anyhow::Result<u8> {
        Ok(self.take::<1>()?[0])
    }
    fn u16(&mut self) -> anyhow::Result<u16> {
        Ok(u16::from_le_bytes(self.take()?))
    }
    fn u32(&mut self) -> anyhow::Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn u64(&mut self) -> anyhow::Result<u64> {
        Ok(u64::from_le_bytes(self.take()?))
    }
    fn f32(&mut self) -> anyhow::Result<f32> {
        Ok(f32::from_le_bytes(self.take()?))
    }

    /// A count of records of at least `record` bytes each, checked against what is left.
    fn count(&mut self, record: usize) -> anyhow::Result<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(record) > self.remaining() {
            bail!("{n} records of {record} bytes do not fit the {} bytes left", self.remaining());
        }
        Ok(n)
    }

    fn remaining(&self) -> usize {
        self.data.len() - self.at
    }

    fn is_empty(&self) -> bool {
        self.remaining() == 0
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn put<T: Copy>(out: &mut Vec<u8>, v: T) {
        let bytes = unsafe { std::slice::from_raw_parts(&v as *const T as *const u8, size_of::<T>()) };
        out.extend_from_slice(bytes);
    }

    /// Root 0 with internal child 1 and leaf 2; node 1 has leaves 3 and 4.
    pub fn sample_topology() -> Vec<u8> {
        let mut p = Vec::new();
        for v in [1u32, 7, 2, 3, 4] {
            put(&mut p, v);
        }
        let mut node = |parent: u32, size: f32, area: f32, tris: u8, children: &[u32]| {
            put(&mut p, parent);
            for v in [0.0f32, 0.0, 0.0, size, size, size] {
                put(&mut p, v);
            }
            put(&mut p, area);
            put(&mut p, if tris > 0 { 10u32 } else { NONE });
            put(&mut p, tris);
            put(&mut p, children.len() as u8);
            for &c in children {
                put(&mut p, c);
            }
        };
        node(NONE, 4.0, 0.0, 0, &[1, 2]);
        node(0, 2.0, 0.0, 0, &[3, 4]);
        node(0, 1.0, 3.0, 2, &[]);
        node(1, 1.0, 1.0, 1, &[]);
        node(1, 1.0, 0.5, 4, &[]);
        p
    }

    pub fn sample_interval(cycle: u64) -> Vec<u8> {
        let mut p = Vec::new();
        put(&mut p, cycle);
        put(&mut p, 2u32);
        for v in [0u32, 5, 1, 0, 2, 6, 2, 0] {
            put(&mut p, v);
        }
        for v in [3u32, 2, 2, 6, 0, 1, 1, 0] {
            put(&mut p, v);
        }
        put(&mut p, 1u32);
        put(&mut p, 0u32);
        put(&mut p, 3u32);
        put(&mut p, 2u16);
        put(&mut p, 3u16);
        put(&mut p, 1u32);
        for v in [0u32, 3, 6, 0, 1, 3, 1, 4, 3] {
            put(&mut p, v);
        }
        p
    }

    #[test]
    fn decodes_topology_and_derives_subtree_totals() {
        let t = Topology::decode(&sample_topology()).unwrap();
        assert_eq!((t.width, t.internal, t.leaves(), t.trace_stride), (7, 2, 3, 4));
        assert_eq!(t.children(0), [1, 2]);
        assert_eq!(t.children(3), [] as [u32; 0]);
        assert_eq!(t.nodes[0].subtree_tris, 7);
        assert_eq!(t.nodes[1].subtree_tris, 5);
        assert_eq!(t.nodes[0].subtree_area, 4.5);
        assert_eq!((t.nodes[0].depth, t.nodes[4].depth, t.max_depth), (0, 2, 2));
        assert_eq!(t.surface_area(1), 24.0);
        assert_eq!(t.path_to_root(4).collect::<Vec<_>>(), [4, 1, 0]);
        assert!(t.is_leaf(2) && !t.is_leaf(1));
    }

    #[test]
    fn rejects_truncated_messages() {
        let p = sample_topology();
        assert!(Topology::decode(&p[..p.len() - 1]).is_err());
        let p = sample_interval(10);
        assert!(Interval::decode(&p[..p.len() - 2]).is_err());
    }

    #[test]
    fn sums_intervals_in_a_span_and_tracks_pixels() {
        let t = Topology::decode(&sample_topology()).unwrap();
        let mut run = BvhRun::new(t, 8, 8);
        run.ingest(Interval::decode(&sample_interval(100)).unwrap());
        run.ingest(Interval::decode(&sample_interval(200)).unwrap());

        let whole = run.sum(None);
        assert_eq!(whole.nodes[0], NodeCounters { visits: 10, wasted: 2, tri_tests: 0, served: [4, 12, 4, 0] });
        assert_eq!(whole.nodes[3].tri_tests, 12);
        assert_eq!(whole.subtree_tri_tests[0], 12);
        assert_eq!(whole.subtree_tri_tests[1], 12);
        let second = run.sum(Some((100, 200)));
        assert_eq!(second.nodes[0].visits, 5);

        // the frame so far, as a running total grown one interval at a time
        assert_eq!((run.intervals_until(99), run.intervals_until(100), run.intervals_until(250)), (0, 1, 2));
        let mut running = run.sum_first(1);
        assert_eq!(running.nodes[0].visits, 5);
        run.extend(&mut running, 1, 2);
        assert_eq!(running.nodes, whole.nodes);
        assert_eq!(running.subtree_tri_tests, whole.subtree_tri_tests);

        assert_eq!(run.pixels[0], Some(PixelCost { hit: true, nodes: 2, leaves: 3, cycle: 200 }));
        assert_eq!(run.pixels[1], None);
        assert_eq!(run.max_leaves, [3, 0]);
        assert_eq!(run.nearest_traced(1, 1), Some(0));
        assert_eq!(run.nearest_traced(3, 0), None, "pixel 4 was not traced");
    }

    #[test]
    fn summarizes_a_trace_with_leaf_visit_ranges() {
        let t = Topology::decode(&sample_topology()).unwrap();
        let trace = Trace { pixel: 0, hit_leaf: 3, visits: vec![0, 1, 3, 1, 4, 3] };
        let s = TraceSummary::new(&t, &trace);
        assert_eq!(s.leaves, 3);
        assert_eq!(s.leaf_visits[&3], [1, 3]);
        assert_eq!(s.leaf_visits[&1], [1, 2, 3]);
        assert_eq!(s.label(1).as_deref(), Some("1–3"));
        assert_eq!(s.label(3).as_deref(), Some("1, 3"));
        assert_eq!(s.first_leaf(4), Some(2));
        assert_eq!(s.entered[&1], 2);
        assert!(!s.leaf_visits.contains_key(&2));
    }

    #[test]
    fn formats_ranges() {
        assert_eq!(ranges(&[1, 2, 3, 7, 9, 10]), "1–3, 7, 9–10");
        assert_eq!(ranges(&[]), "");
    }
}
