//! Turns the raw per-interval counters from Arches into plottable time series.

use egui_plot::PlotPoint;

use crate::protocol::{CacheConfig, CacheLog, Done, Hello, Stats};
use crate::units::{ChipLog, UnitHistory};

pub const CACHE_LEVELS: [&str; 3] = ["L1d$", "L2$", "L3$"];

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

    /// Cumulative per instruction type counters.
    pub issued: Vec<u64>,
    pub resource_stalls: Vec<u64>,
    pub data_stalls: Vec<u64>,
    pub totals: Totals,
    pub units: UnitHistory,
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

        add_into(&mut self.issued, &stats.tp.issued);
        add_into(&mut self.resource_stalls, &stats.tp.resource_stalls);
        add_into(&mut self.data_stalls, &stats.tp.data_stalls);
        self.totals.dram_bytes_read += stats.dram.bytes_read;
        self.totals.rays += stats.rtc.rays;

        if !stats.units.is_empty() {
            let logs = std::mem::take(&mut stats.units);
            let tp_issued = std::mem::take(&mut stats.tp.issued_per_tp);
            let chip = ChipLog { issued: stats.tp.issued.clone(), texture_loads: stats.tu.loads, dram_bytes_written: stats.dram.bytes_written };
            self.units.push(stats.cycle, stats.cycles, logs, &tp_issued, chip);
        }

        self.intervals += 1;
        self.last = Some(stats);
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
    }
}
