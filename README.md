# RusticArches

Live visualizer for the [Arches](https://github.com/Utah-Graphics-Lab/arches) cycle-level simulator.
Arches streams its per-interval counters and framebuffer snapshots over TCP; RusticArches plots them as the simulation runs.

## Usage

```sh
cargo run --release                          # listen on 127.0.0.1:7878
cargo run --release -- --record run.arches   # also save each stream
cargo run --release -- --replay run.arches   # play a recording back, no simulator needed
```

Recordings can also be handled from the window:

- **File ▸ Open recording…** (Ctrl/Cmd+O), or drop a `.arches` file on the window, loads a saved run. Turn on **File ▸ Animate replays** to play it back interval by interval instead.
- **File ▸ Save run as…** (Ctrl/Cmd+S) saves the run on screen. Every live run is recorded to a temporary file as it arrives; saving moves it to the chosen file, and a run that is still going keeps recording there. An unsaved live run is discarded when the next run starts or the window closes.
- **File ▸ Open recent** lists the last 10 recordings opened or saved, however they were opened (menu, drop or `--replay`).
- The window keeps listening while a file is open; a new Arches run takes over the view when it connects.

The window size and position, the tab, the Units metric, the Architecture overlay, **Highlight changes** and the File menu options are remembered between sessions. `--tab` overrides the remembered tab.

### Building an app

- **Windows**: `cargo build --release` gives `target\release\RusticArches.exe`, a single file with the app icon built in (see `build.rs`). Release builds open no console window.
- **macOS**: `cargo install cargo-bundle` once, then `cargo bundle --release` on a Mac gives `target/release/bundle/osx/Rustic Arches.app`, using `assets/icon.icns`. A plain `cargo run` still shows the icon in the Dock.

### Releasing

Bump `version` in `Cargo.toml`, commit, then push a matching tag:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

The Release workflow (`.github/workflows/release.yml`) builds Windows x64, macOS (Apple Silicon) and Linux x64 and attaches them to a draft release; review the notes on the Releases page and publish it. The workflow fails if the tag doesn't match the `Cargo.toml` version. It can also be started by hand from the Actions tab (**Release ▸ Run workflow**), which builds the chosen branch into a draft release for the `Cargo.toml` version. The macOS app is not signed, so on first launch right-click it and choose **Open**, or run `xattr -dr com.apple.quarantine "Rustic Arches.app"`.

## Views

- **Charts**: chip-wide rates over time (bandwidth, hit rates, stalls, IPC, rays).
- **Units**: per-unit heatmaps for one metric, as a chip snapshot and over time.
- **Architecture**: a block diagram of the simulated chip. Arches describes its own topology (`Topology` in `util/live-stream.hpp`), recording each group of units where `run_sim_trax` builds it, so the diagram follows architecture changes without touching the visualizer. Groups that contain other units, such as the TM, are drawn once per unit, with that unit's own share of the units inside it grouped as heatmaps and colored swatches. Blocks can be colored per unit by activity, hit rate or MSHR stalls, and link width shows bandwidth used. Hover a block for its configuration.

- **Summary**: a memory chart of the selected interval or the whole run, laid out and colored like Nsight Compute's ([reference](docs/memory-chart-example.png)). Green boxes are the instruction types that touch memory, with how many were issued; navy blocks are the hardware from the topology (L1d$, atomic registers, L2$, crossbar, L3$, DRAM) with cache hit rates. Every link is colored by % of peak bandwidth on the scale at the right, where markers show each link's value; idle links are black. Each instruction type's link to the L1d$ is labeled with the requests its units sent (loads and stores from the TPs, texture and ray requests from the texture unit and RT core). Between caches, the top arrow is data returned, the middle one requests, and the bottom one store bytes, which bypass the caches on their way to DRAM. Hover a block for its traffic and configuration.

### Scrubbing and playback

The bar under the status line spans the run in cycles. Click or drag it to pick the logging interval the Units, Architecture and Summary tabs show and the Charts tab marks; the framebuffer shows the latest snapshot up to it. Clicking a chart, or a column of the Units timeline, picks that interval too.

- **Ranges**: shift-drag on the scrubber or the Units timeline, or shift-click there or on a chart, to sum the per-unit counters over a span of intervals. **Whole run** is the range of every interval so far.
- **Keys**: ←/→ step one interval (shift extends the range), Home goes to the first interval, End back to live, Space plays or pauses.
- **Playback**: ⏵ steps through the run at the speed beside it (intervals per second, drag to change), starting over from the first interval if the view was at the end. It stops at the latest interval and follows a live run from there.

### Framebuffer

The panel on the left shows the latest snapshot up to the selection. Hover a pixel to see its color and the cycles in which it was first written and last changed (to the resolution of `--live-frame-interval`); the first-write window is also marked on the scrubber, and clicking the pixel moves the selection there. **Highlight changes** marks the pixels that changed since the previous snapshot.

Snapshots are stored as the pixels that changed since the one before, with a full copy whenever those changes add up to a whole image. Past 256 MB, snapshots are thinned evenly across the run, keeping the first and latest; the per-pixel write history still covers every snapshot received.

### Live runs

While a live run streams, the status bar shows an estimate of the time left. It extrapolates the thread launch rate and the simulation speed over the last 10 intervals to the point where every hardware thread has fetched once past the last pixel, which is when the run ends, so the threads still finishing after the last launch are included. Hover it for the cycles left.

When a live run finishes, or its stream drops before DONE, the window flashes in the taskbar and shows a desktop notification if it is in the background. Turn this off with **File ▸ Notify when a live run ends**. Both events are also written to the Log.

### Bookmarks

**+ Bookmark** beside the playback controls, or B, pins a note to the end of the interval or range on view (the latest cycle when following a live run) and puts the cursor in its note. Bookmarks are flagged on the scrubber (hover a flag for its note) and drawn as amber lines in the charts. The **Bookmarks** section of the side panel lists them: click a cycle to view it, edit a note in place, or remove one.

Bookmarks are saved with the recording: each change is appended to the `.arches` file as a BOOKMARKS message when you leave the note field (or close the window), and the last one in a file is the current list. A live run's bookmarks go into its recording, so they are kept when the run is saved. A recording on read-only media can't keep them; the Log says so.

### Export

- **File ▸ Export ▸ Time series…** writes every chart's series, one row per logging interval: CSV, or JSON (with the run's configuration and bookmarks) if the file name ends in `.json`. Series that are undefined in an interval, such as a hit rate with no accesses, are left empty.
- **File ▸ Export ▸ Per-unit data on view…** writes every heatmap metric and the raw per-unit counters (cache hits, half-misses, misses, MSHR stalls, bytes read and written, L1d$ requests by source, DRAM bytes and requests, rays, instructions issued per TP) for the interval or range on view, or the whole run. CSV has one row per unit and value (`cycle_start, cycle_end, section, name, measure, unit_index, unit, value`); JSON nests them by metric and adds the chip-wide instruction mix.
- **Save as PNG…** in the right-click menu of a chart, the Units heatmap or timeline, the Architecture diagram or the memory chart saves what is on screen of it, at screen resolution. Right-click the framebuffer for **Save frame as PNG…**, which saves the snapshot on view at full resolution.

### Summary and analysis

- **Summary** (side panel): cycles, IPC, TP issue slots used, stalls, hit/half-miss/miss rates and MSHR stalls per cache level, DRAM read and write bandwidth and ray throughput. The **Viewing** column covers the interval or range on view and the **Run** column the whole run, followed by rows that only describe whole runs (simulated time, frame time, power, wall time). Viewing is left out when the whole run is on view.
- **Bottlenecks** (side panel): rules over the same figures that flag the likely limiter of the interval or range on view. Limits (orange) are counted in the section title; notes (blue) are context. The rules:
  - **Bandwidth bound**: reads from DRAM or a cache use 70% of its peak bandwidth or more.
  - **MSHRs limit outstanding misses**: a cache's banks stall on a full MSHR file in 20% of bank-cycles or more while the level below it is under 50% of peak. If the level below is bandwidth bound, that explains the stalls and nothing is added; otherwise it is a note.
  - **Latency bound**: TPs stall on operands in 30% of their slots or more. The advice follows the instruction type they wait on most (loads and atomics, ray tracing, texture sampling, thread fetch).
  - **Functional units busy**: TPs stall on a busy unit in 20% of their slots or more.
  - **Most accesses miss** (note): half or more of a level's accesses miss, at 0.05 accesses per cycle or more, with its size per unit.
  - **Uneven load** (note): instructions issued per TP spread by half the mean or more.
- **Outlier units** (Units tab): with **Mark outliers** on, heatmap cells far from the chip median for the metric on view are outlined in magenta and listed under the legend. A unit is an outlier when its robust z-score, (value − median) / (1.4826 × median absolute deviation), is 3.5 or more, and it is at least 5% of the color scale from the median. The cutoff keeps chance deviations out at thousands of TPs. Hover an outlined cell to see how far off it is.
- **Compare with recording…** (File menu) loads a second recording as a baseline. Its charts are drawn as dashed lines under this run's, in the same colors, and the Summary gains a **Baseline** column with its whole-run figures. **Stop comparing** removes it. A difference heatmap is not implemented; the per-unit layout differs between configurations, so the overlay and the Baseline column cover comparison.

Per-source L1d$ requests and the write arrows need an Arches build that streams `load_requests`, `store_requests`, `texture_requests`, `rt_requests` and `bytes_written` (see `docs/live-stream.md` in Arches). With older recordings, only texture requests are labeled and the write arrows between caches are left out.

`--tab charts|units|architecture|summary` picks the tab to open at startup.

Then run Arches from the `live-stream` branch. It connects automatically, and if the visualizer isn't running it continues without it.

| Arches param            | Default     | Meaning                                                     |
|-------------------------|-------------|-------------------------------------------------------------|
| `--live-host`           | `127.0.0.1` | Visualizer address                                          |
| `--live-port`           | `7878`      | Visualizer port, `0` disables streaming                     |
| `--live-frame-interval` | `10`        | Send the framebuffer every N logging intervals, `0` = final frame only |
| `--logging-interval`    | `10000`     | Cycles per STATS message (existing Arches param)            |

## Protocol

Each message is `[u32 length][u8 type][payload]`, all little-endian, where `length` counts the type byte plus the payload.

| Type | Name  | Payload |
|------|-------|---------|
| 1    | HELLO | JSON: clocks, unit counts, cache configs, peak bandwidths, instruction type names |
| 2    | STATS | JSON: raw counters for one logging interval (DRAM, L3/L2/L1d, texture, RT core, per-instruction-type issue and stall counts), plus per-unit counters under `units` and `tp.issued_per_tp` for the Units heatmaps |
| 3    | FRAME | `u64 cycle, u32 width, u32 height`, then RGBA8 pixels, bottom row first |
| 4    | DONE  | JSON: final cycles, frame time, power, energy, rays |
| 5    | BOOKMARKS | JSON list of `{cycle, note}`. Written by RusticArches into recordings, never sent by Arches; the last one in a file wins |

## Verifying the stream

`tools/verify_stream.py` cross-checks a recording against Arches' own console output from the same run:

```sh
RusticArches --record run.arches
arches-v2 --print-intervals=1 --logging-interval=500 > run.log   # then copy out.png
python tools/verify_stream.py run.arches run.log out.png
```

It checks that every per-interval rate matches the console report, that the streamed intervals sum to the end-of-run totals, and that the final frame matches `out.png` pixel for pixel. Re-run it after changing what Arches streams.

Arches sends raw counters and RusticArches derives the rates (see `src/model.rs`), so adding a chart doesn't need a simulator rebuild.
The Arches side is in `src/arches-v2/util/live-stream.*` and `run_sim_trax` in `src/arches-v2/main.cpp`.
