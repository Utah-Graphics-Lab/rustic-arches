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
- The window keeps listening while a file is open; a new Arches run takes over the view when it connects.

## Views

- **Charts**: chip-wide rates over time (bandwidth, hit rates, stalls, IPC, rays).
- **Units**: per-unit heatmaps for one metric, as a chip snapshot and over time.
- **Architecture**: a block diagram of the simulated chip. Arches describes its own topology (`Topology` in `util/live-stream.hpp`), recording each group of units where `run_sim_trax` builds it, so the diagram follows architecture changes without touching the visualizer. Groups that contain other units, such as the TM, are drawn once per unit, with that unit's own share of the units inside it grouped as heatmaps and colored swatches. Blocks can be colored per unit by activity, hit rate or MSHR stalls, and link width shows bandwidth used. Hover a block for its configuration.

- **Summary**: a memory chart of the selected interval or the whole run, laid out and colored like Nsight Compute's ([reference](docs/memory-chart-example.png)). Green boxes are the instruction types that touch memory, with how many were issued; navy blocks are the hardware from the topology (L1d$, atomic registers, L2$, crossbar, L3$, DRAM) with cache hit rates. Every link is colored by % of peak bandwidth on the scale at the right, where markers show each link's value; idle links are black.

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
