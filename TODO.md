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
- [ ] Keep BVH and trace data in saved recordings and include them in export

### Later
- [ ] 3D mesh viewport linked to the treemap (Arches sends the mesh once): hover a node to highlight its triangles, color visited triangles by traversal order
