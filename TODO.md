# TODO

## Scrubbing and playback
- [x] Play/pause through history: advance the selection automatically at an adjustable speed
- [x] Keyboard stepping: ←/→ one interval, Home/End to the start / back to live
- [x] Range selection: shift-drag on the scrubber to aggregate per-unit counters over a span of intervals ("Whole run" becomes a special case)
- [x] Click a chart to select: clicking a point in a Charts plot moves the scrubber there

## Summary and analysis
- [x] Memory chart for the run summary, laid out and colored like Nsight Compute's ([reference](docs/memory-chart-example.png))
- [ ] Memory chart: per-source L1d$ requests (Arches only counts L1d$ accesses in total, so only texture requests are labeled) and write traffic between the caches
- [ ] Summary panel follows the selection: hit rates, IPC and DRAM bandwidth for the selected interval or range, next to the run totals
- [ ] Compare two runs: load a second recording and overlay its charts, or show a difference heatmap
- [ ] Bottleneck hints: rules that flag the likely limiter for an interval (e.g. high L2 MSHR stalls while DRAM is under peak)
- [ ] Outlier units: highlight TMs/TPs far from the chip average for the current metric

## Framebuffer
- [ ] Pixel-level linking: hover a pixel to see when it was written; "changed since previous snapshot" overlay
- [ ] Bounded memory: cap the snapshot history, keep only every Nth old snapshot, or compress stored images

## Export and workflow
- [ ] CSV/JSON export of the time series or of one interval's per-unit data
- [ ] Save charts and heatmaps as PNG
- [ ] Bookmarks/annotations on the timeline, saved with the recording
- [ ] Recent files menu; remember window and tab state between sessions

## Live session
- [ ] Alerts when a run finishes or the stream drops
- [ ] Time remaining estimate from launch rate and simulation speed
