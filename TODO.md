# TODO

## Scrubbing and playback
- [x] Play/pause through history: advance the selection automatically at an adjustable speed
- [x] Keyboard stepping: ←/→ one interval, Home/End to the start / back to live
- [x] Range selection: shift-drag on the scrubber to aggregate per-unit counters over a span of intervals ("Whole run" becomes a special case)
- [x] Click a chart to select: clicking a point in a Charts plot moves the scrubber there

## Summary and analysis
- [x] Memory chart for the run summary, laid out and colored like Nsight Compute's ([reference](docs/memory-chart-example.png))
- [x] Memory chart: per-source L1d$ requests (Arches only counts L1d$ accesses in total, so only texture requests are labeled) and write traffic between the caches
- [x] Summary panel follows the selection: hit rates, IPC and DRAM bandwidth for the selected interval or range, next to the run totals
- [x] Compare two runs: load a second recording and overlay its charts, or show a difference heatmap (overlay and a Baseline summary column; no difference heatmap)
- [x] Bottleneck hints: rules that flag the likely limiter for an interval (e.g. high L2 MSHR stalls while DRAM is under peak)
- [x] Outlier units: highlight TMs/TPs far from the chip average for the current metric

## Framebuffer
- [x] Pixel-level linking: hover a pixel to see when it was written; "changed since previous snapshot" overlay
- [x] Bounded memory: cap the snapshot history, keep only every Nth old snapshot, or compress stored images

## Export and workflow
- [x] CSV/JSON export of the time series or of one interval's per-unit data
- [x] Save charts and heatmaps as PNG
- [x] Bookmarks/annotations on the timeline, saved with the recording
- [x] Recent files menu; remember window and tab state between sessions

## Live session
- [x] Alerts when a run finishes or the stream drops
- [x] Time remaining estimate from launch rate and simulation speed

## BVH treemap
Based on Madan & Nobre, [Visualizing Query Traversals Over Bounding Volume Hierarchies Using Treemaps](docs/Visualizing_Query_Traversals_Over_Bounding_Volume_Hierarchies_Using_Treemaps.pdf) (VIS 2023), adapted to Arches' 7-wide CWBVH (`rtm::HE2CWBVH`).

### Arches stream (`live-stream` branch)
- [x] Check whether node fetches can carry a node ID through the memory system for per-node L1/L2 hit counts; propose a cheaper approximation if it's too invasive
- [x] BVH topology message, sent once after HELLO: parent/child links, AABBs, triangle counts, triangle area and AABB surface area per node
- [x] Per-node counters in each STATS interval: visits, leaf triangle tests, L1/L2 hits and misses, wasted visits (entered with no closer hit found underneath)
- [x] Per-pixel query cost for every pixel: hit/miss, leaves visited, nodes visited
- [x] Full traversal order (node sequence) for a sampled grid of pixels, every Nth pixel
- [x] Extend `tools/verify_stream.py` to check the new messages

### RusticArches
- [x] Decode the new messages in `protocol.rs` and store them in the data model
- [x] New BVH tab with a squarified treemap showing one level at a time (the children of the node on view, each with a text summary); click a cell to go into it, click the top strip to go up, hover to highlight
- [x] Switchable cell area: AABB surface area (default), triangle area, primitive count, visits
- [x] Aggregate mode: color cells by the chosen metric, summed from the start of the frame to the scrubber's selected interval (grows live as the frame renders); a shift-picked range sums just that range
- [x] Pixel grid: hue for hit (green) or miss (orange), lightness for leaves visited, two color bars, hover readout
- [x] Trace mode: click a sampled pixel to color visited nodes with a blue colormap by traversal order, label each with its leaf-visit index range, and outline the closest-hit node
- [x] Hovered node panel with its stats
- [x] Hovering a treemap cell highlights the traced pixels by how often their rays fetched that node
- [x] Keep BVH and trace data in saved recordings (they store the raw stream) and include them in export: File ▸ Export ▸ BVH data on view… writes every node with its counters summed like the treemap's, as CSV; JSON adds each finished pixel's cost and each traced ray's visit sequence

### 3D mesh viewport
- [x] Arches: MESH message sent once after the BVH topology: triangles in BVH order, positions quantized to 16 bits over the scene bounds, plus the camera (position, target, up, field of view)
- [x] Decode the mesh and camera; keep them in recordings (recordings store the raw stream, so MESH is kept as is)
- [x] wgpu renderer into an offscreen texture shown as an egui image (4x MSAA, reversed depth): vertex buffer uploaded once, depth buffer, per-triangle highlight buffer, flat shading
- [x] BVH tab layout: 3D view on the left; pixel grid over the treemap on the right, with a draggable divider; legend and node panel in a collapsible box over the 3D view
- [x] Camera starts at Arches' view; drag to orbit, scroll to zoom, right-drag or shift-drag to pan, double-click to return to Arches' view
- [x] Hovering a treemap cell lights up that node's triangles and dims the rest; nothing is highlighted otherwise
- [x] Trace mode: color the visited leaves' triangles by traversal order and draw the ray to its hit
- [x] Hovering a traced pixel in the pixel grid draws its ray
- [x] Shift-clicking a node (or double-clicking a leaf) in the treemap frames its triangles in the 3D view and keeps them filled until the treemap moves to another node or the view returns to Arches' camera
- [x] Draw Arches' camera frustum and image plane when orbited away from it (cyan, 2.5 px lines)
- [x] Unlit triangles drawn as a wireframe; only highlighted triangles are filled; wires fade into the background with distance
