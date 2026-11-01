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
