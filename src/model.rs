//! Turns the raw per-interval counters from Arches into plottable time series.

use egui_plot::PlotPoint;

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use anyhow::Context as _;

use crate::bvh::BvhRun;
use crate::protocol::{self, Bookmark, CacheConfig, CacheLog, Done, Hello, Message, Stats};
use crate::units::{ChipLog, UnitHistory};

pub const CACHE_LEVELS: [&str; 3] = ["L1d$", "L2$", "L3$"];
/// Intervals the time remaining estimate extrapolates from.
const ESTIMATE_WINDOW: usize = 10;

#[derive(Default)]
pub struct Series(pub Vec<PlotPoint>);

impl Series {
    fn push(&mut self, x: f64, y: f64) {
        if y.is_finite() {
            self.0.push(PlotPoint::new(x, y));
        }
    }

    pub fn last(&self) -> Option<f64> {
        self.0.last().map(|p| p.y)
    }
}

/// Everything known about one simulation run.
#[derive(Default)]
pub struct Run {
    pub hello: Hello,
    pub done: Option<Done>,
    pub last: Option<Stats>,
    pub intervals: u64,

    /// Utilization of peak bandwidth in percent: DRAM, L3, L2, L1d.
    pub bandwidth_util: [Series; 4],
    pub dram_gbps: Series,
    /// Indexed like `CACHE_LEVELS`.
    pub hit_rate: [Series; 3],
    pub half_miss_rate: [Series; 3],
    pub mshr_stall_rate: [Series; 3],
    /// Instructions issued per cycle across the whole chip.
    pub ipc: Series,
    pub mrays_per_s: Series,
    pub sim_rate_khz: Series,
    pub progress: Series,
    /// `(cycle, wall_time_s, threads_launched)` at the end of each interval, for the time remaining estimate.
    pub launches: Vec<(u64, f64, u64)>,

    /// Cumulative per instruction type counters.
    pub issued: Vec<u64>,
    pub resource_stalls: Vec<u64>,
    pub data_stalls: Vec<u64>,
    pub totals: Totals,
    pub units: UnitHistory,
    /// Sorted by cycle.
    pub bookmarks: Vec<Bookmark>,
    /// Treemap data, when Arches streams it.
    pub bvh: Option<BvhRun>,
}

/// A second run loaded to compare against the one on screen.
pub struct Baseline {
    /// File name of its recording.
    pub name: String,
    pub run: Run,
}

/// How much of a run is left, extrapolated from its recent intervals.
#[derive(Debug, PartialEq)]
pub struct Estimate {
    pub cycles_left: f64,
    /// Wall time left, as of the latest interval.
    pub seconds_left: f64,
}

#[derive(Default)]
pub struct Totals {
    pub caches: [CacheLog; 3],
    pub dram_bytes_read: u64,
    pub rays: u64,
}

impl Run {
    pub fn new(hello: Hello) -> Self {
        Self { hello, ..Default::default() }
    }

    /// Reads a whole recording, skipping its framebuffer snapshots. A recording cut short
    /// (a run that crashed) gives the intervals before the cut.
    pub fn load(path: &Path) -> anyhow::Result<Run> {
        let file = File::open(path).with_context(|| format!("could not open {}", path.display()))?;
        let mut reader = BufReader::with_capacity(1 << 20, file);
        let mut run: Option<Run> = None;
        loop {
            let (ty, payload) = match protocol::read_raw(&mut reader) {
                Ok(Some(raw)) => raw,
                Ok(None) => break,
                Err(_) if run.is_some() => break,
                Err(e) => return Err(e).context("could not read the recording"),
            };
            if ty == protocol::FRAME {
                continue;
            }
            match (protocol::decode(ty, &payload)?, &mut run) {
                (Some(Message::Hello(hello)), _) => run = Some(Run::new(*hello)),
                (Some(Message::Stats(stats)), Some(run)) => run.ingest(*stats),
                (Some(Message::Done(done)), Some(run)) => run.done = Some(done),
                (Some(Message::Bookmarks(mut list)), Some(run)) => {
                    list.sort_by_key(|b| b.cycle);
                    run.bookmarks = list;
                }
                (Some(message @ (Message::Bvh(_) | Message::BvhStats(_) | Message::Mesh(_))), Some(run)) => run.ingest_bvh(message),
                _ => {}
            }
        }
        run.context("not an Arches recording: it has no HELLO")
    }

    pub fn pixels(&self) -> u64 {
        self.hello.framebuffer_width as u64 * self.hello.framebuffer_height as u64
    }

    pub fn ingest(&mut self, mut stats: Stats) {
        let hello = &self.hello;
        let x = stats.cycle as f64;
        let cycles = stats.cycles.max(1) as f64;
        let seconds = cycles / hello.core_clock_hz;

        let dram_bpc = stats.dram.bytes_read as f64 / cycles;
        self.dram_gbps.push(x, stats.dram.bytes_read as f64 / seconds / 1e9);
        self.bandwidth_util[0].push(x, percent(dram_bpc, hello.dram.peak_bytes_per_cycle));

        let caches = [(&stats.l1d, &hello.l1d), (&stats.l2, &hello.l2), (&stats.l3, &hello.l3)];
        for (level, (log, config)) in caches.into_iter().enumerate() {
            // a level Arches doesn't describe (no L3 in most configs) stays empty: banks() would
            // otherwise count it as one bank and chart its zero stalls as 0%
            if config.units == 0 {
                continue;
            }
            let accesses = log.accesses() as f64;
            self.hit_rate[level].push(x, percent(log.hits as f64, accesses));
            self.half_miss_rate[level].push(x, percent(log.half_misses as f64, accesses));
            self.mshr_stall_rate[level].push(x, percent(log.mshr_stalls as f64, banks(config) * cycles));
            // bandwidth_util is ordered DRAM, L3, L2, L1d
            self.bandwidth_util[3 - level].push(x, percent(log.bytes_read as f64 / cycles, config.peak_bytes_per_cycle));
            accumulate(&mut self.totals.caches[level], log);
        }

        let issued: u64 = stats.tp.issued.iter().sum();
        self.ipc.push(x, issued as f64 / cycles);
        if hello.has_rt_core != 0 {
            self.mrays_per_s.push(x, stats.rtc.rays as f64 / seconds / 1e6);
        }
        if stats.wall_time_s > 0.0 {
            self.sim_rate_khz.push(x, stats.cycle as f64 / stats.wall_time_s / 1e3);
        }
        self.progress.push(x, percent(stats.threads_launched as f64, self.pixels() as f64));
        self.launches.push((stats.cycle, stats.wall_time_s, stats.threads_launched));

        add_into(&mut self.issued, &stats.tp.issued);
        add_into(&mut self.resource_stalls, &stats.tp.resource_stalls);
        add_into(&mut self.data_stalls, &stats.tp.data_stalls);
        self.totals.dram_bytes_read += stats.dram.bytes_read;
        self.totals.rays += stats.rtc.rays;

        if !stats.units.is_empty() {
            let logs = std::mem::take(&mut stats.units);
            let tp_issued = std::mem::take(&mut stats.tp.issued_per_tp);
            let chip = ChipLog {
                issued: stats.tp.issued.clone(),
                resource_stalls: stats.tp.resource_stalls.clone(),
                data_stalls: stats.tp.data_stalls.clone(),
                texture_loads: stats.tu.loads,
                dram_bytes_written: stats.dram.bytes_written,
            };
            self.units.push(stats.cycle, stats.cycles, logs, &tp_issued, chip);
        }

        self.intervals += 1;
        self.last = Some(stats);
    }

    /// Takes a BVH, BVH_STATS or MESH message; anything else is ignored.
    pub fn ingest_bvh(&mut self, message: Message) {
        match message {
            Message::Bvh(topology) => {
                self.bvh = Some(BvhRun::new(*topology, self.hello.framebuffer_width, self.hello.framebuffer_height));
            }
            Message::BvhStats(interval) => {
                if let Some(bvh) = &mut self.bvh {
                    bvh.ingest(*interval);
                }
            }
            Message::Mesh(mut mesh) => {
                if let Some(bvh) = &mut self.bvh {
                    match mesh.link(&bvh.topology) {
                        Ok(()) => bvh.mesh = Some(*mesh),
                        Err(e) => eprintln!("ignoring the mesh: {e:#}"),
                    }
                }
            }
            _ => {}
        }
    }

    pub fn cycle(&self) -> u64 {
        match (&self.done, &self.last) {
            (Some(done), _) => done.cycles,
            (None, Some(last)) => last.cycle,
            _ => 0,
        }
    }

    /// Fraction of pixels whose threads have been launched, 0..=1.
    pub fn launch_progress(&self) -> f32 {
        if self.done.is_some() {
            return 1.0;
        }
        self.progress.last().map_or(0.0, |p| (p / 100.0).clamp(0.0, 1.0) as f32)
    }

    /// Cycles and wall time left, from the launch rate and simulation speed over the last few intervals.
    /// `None` once the run is done, or while there is too little to go on.
    pub fn estimate(&self) -> Option<Estimate> {
        let n = self.launches.len();
        if self.done.is_some() || n < 2 {
            return None;
        }
        let (c0, w0, l0) = self.launches[n.saturating_sub(ESTIMATE_WINDOW + 1)];
        let (c1, w1, l1) = self.launches[n - 1];
        // `threads_launched` counts thread fetches. Every hardware thread fetches once more than the
        // pixels it renders and finds none left, so the run ends when the count reaches pixels plus
        // hardware threads; those last fetches come as the final threads finish, so the estimate
        // covers draining the threads still in flight, not just launching the last pixel.
        let h = &self.hello;
        let target = (self.pixels() + h.num_tms as u64 * h.num_tps as u64 * h.num_threads as u64) as f64;
        let rate = l1.saturating_sub(l0) as f64 / c1.saturating_sub(c0) as f64;
        let speed = c1.saturating_sub(c0) as f64 / (w1 - w0);
        if !(rate > 0.0 && speed > 0.0 && speed.is_finite()) || l1 as f64 >= target {
            return None;
        }
        let cycles_left = (target - l1 as f64) / rate;
        Some(Estimate { cycles_left, seconds_left: cycles_left / speed })
    }

    /// Instruction types sorted by cumulative issue count, largest first, zeros dropped.
    pub fn instruction_mix(&self) -> Vec<(&str, u64, u64, u64)> {
        let mut mix: Vec<_> = (0..self.issued.len())
            .map(|i| {
                let name = self.hello.instr_types.get(i).map_or("?", String::as_str);
                let get = |v: &Vec<u64>| v.get(i).copied().unwrap_or(0);
                (name, get(&self.issued), get(&self.resource_stalls), get(&self.data_stalls))
            })
            .filter(|&(_, issued, resource, data)| issued + resource + data > 0)
            .collect();
        mix.sort_by_key(|&(_, issued, _, _)| std::cmp::Reverse(issued));
        mix
    }
}

/// Banks across all units of a cache level.
pub fn banks(config: &CacheConfig) -> f64 {
    (config.units.max(1) * config.slices.max(1) * config.banks.max(1)) as f64
}

fn percent(value: f64, whole: f64) -> f64 {
    if whole > 0.0 { 100.0 * value / whole } else { f64::NAN }
}

fn accumulate(total: &mut CacheLog, log: &CacheLog) {
    total.hits += log.hits;
    total.misses += log.misses;
    total.half_misses += log.half_misses;
    total.uncached_requests += log.uncached_requests;
    total.mshr_stalls += log.mshr_stalls;
    total.bytes_read += log.bytes_read;
    total.tag_array_access += log.tag_array_access;
    total.data_array_reads += log.data_array_reads;
    total.data_array_writes += log.data_array_writes;
}

fn add_into(total: &mut Vec<u64>, delta: &[u64]) {
    if total.len() < delta.len() {
        total.resize(delta.len(), 0);
    }
    for (t, d) in total.iter_mut().zip(delta) {
        *t += d;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CacheConfig, TpLog};

    #[test]
    fn derives_rates_from_counters() {
        let mut hello = Hello { core_clock_hz: 1e9, framebuffer_width: 10, framebuffer_height: 10, ..Default::default() };
        hello.l1d = CacheConfig { units: 2, banks: 4, peak_bytes_per_cycle: 100.0, ..Default::default() };
        hello.dram.peak_bytes_per_cycle = 50.0;
        let mut run = Run::new(hello);

        let mut stats = Stats { cycle: 1000, cycles: 1000, threads_launched: 25, ..Default::default() };
        stats.dram.bytes_read = 10_000; // 10 B/clk
        stats.l1d.hits = 3;
        stats.l1d.misses = 1;
        stats.l1d.mshr_stalls = 800; // 8 banks * 1000 cycles
        stats.tp = TpLog { issued: vec![500, 1500], ..Default::default() };
        run.ingest(stats);

        assert_eq!(run.bandwidth_util[0].last(), Some(20.0));
        assert_eq!(run.dram_gbps.last(), Some(10.0));
        assert_eq!(run.hit_rate[0].last(), Some(75.0));
        assert_eq!(run.mshr_stall_rate[0].last(), Some(10.0));
        assert_eq!(run.ipc.last(), Some(2.0));
        assert_eq!(run.launch_progress(), 0.25);
        // L2 had no accesses, so no hit rate point is recorded rather than NaN
        assert!(run.hit_rate[1].0.is_empty());
        // L3 isn't described by the HELLO, so it gets no MSHR stall line either
        assert!(run.mshr_stall_rate[2].0.is_empty());
    }

    #[test]
    fn estimates_time_left_from_recent_intervals() {
        // 100 pixels and 10 hardware threads: the run ends at 110 fetches
        let hello = Hello { framebuffer_width: 10, framebuffer_height: 10, num_tms: 1, num_tps: 5, num_threads: 2, ..Default::default() };
        let mut run = Run::new(hello);
        // a slow start that falls outside the window, then 1 fetch per 100 cycles at 1000 cycles/s
        run.ingest(Stats { cycle: 1000, threads_launched: 10, wall_time_s: 50.0, ..Default::default() });
        assert_eq!(run.estimate(), None, "one interval is too little to go on");
        for i in 1..=ESTIMATE_WINDOW as u64 + 1 {
            run.ingest(Stats { cycle: 1000 + i * 1000, threads_launched: 10 + i * 10, wall_time_s: 50.0 + i as f64, ..Default::default() });
        }
        assert_eq!(run.estimate(), None, "120 fetches is past the 110 that end the run, but no DONE yet");

        let mut run = Run::new(run.hello.clone());
        for i in 0..=ESTIMATE_WINDOW as u64 {
            run.ingest(Stats { cycle: i * 1000, threads_launched: 10 + i * 5, wall_time_s: i as f64, ..Default::default() });
        }
        // 60 fetches so far at 5 per 1000 cycles: 50 to go is 10000 cycles, 10 s at 1000 cycles/s
        assert_eq!(run.estimate(), Some(Estimate { cycles_left: 10_000.0, seconds_left: 10.0 }));
        run.done = Some(Done::default());
        assert_eq!(run.estimate(), None);
    }
}
