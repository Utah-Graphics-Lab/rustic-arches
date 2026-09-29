# RusticArches

Live visualizer for the [Arches](https://github.com/Utah-Graphics-Lab/arches) cycle-level simulator.
Arches streams its per-interval counters and framebuffer snapshots over TCP; RusticArches plots them as the simulation runs.

## Usage

```sh
cargo run --release                          # listen on 127.0.0.1:7878
cargo run --release -- --record run.arches   # also save each stream
cargo run --release -- --replay run.arches   # play a recording back, no simulator needed
```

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
| 2    | STATS | JSON: raw counters for one logging interval (DRAM, L3/L2/L1d, texture, RT core, per-instruction-type issue and stall counts) |
| 3    | FRAME | `u64 cycle, u32 width, u32 height`, then RGBA8 pixels, bottom row first |
| 4    | DONE  | JSON: final cycles, frame time, power, energy, rays |

Arches sends raw counters and RusticArches derives the rates (see `src/model.rs`), so adding a chart doesn't need a simulator rebuild.
The Arches side is in `src/arches-v2/util/live-stream.*` and `run_sim_trax` in `src/arches-v2/main.cpp`.
