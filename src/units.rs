//! Per-unit history and the metrics the heatmaps can show.

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::protocol::{CacheConfig, Hello, UnitCacheLogs, UnitLogs};

/// One logging interval of per-unit counters.
pub struct UnitInterval {
    pub cycle: u64,
    pub cycles: u64,
    pub logs: UnitLogs,
    /// Instructions issued per TP. Stored narrow because this is the bulk of the history
    /// (one entry per TP per interval); a TP cannot issue more than `cycles` instructions.
    pub tp_issued: Vec<u32>,
    pub chip: ChipLog,
}

/// Counters Arches only reports summed over the chip, kept per interval for the memory chart.
#[derive(Default, Debug)]
pub struct ChipLog {
    /// Instructions issued per type, indexed like `Hello::instr_types`.
    pub issued: Vec<u64>,
    /// TP-cycles stalled, by the type of the instruction waited on (data) or the busy unit (resource).
    pub resource_stalls: Vec<u64>,
    pub data_stalls: Vec<u64>,
    pub texture_loads: u64,
    pub dram_bytes_written: u64,
}

/// Counters summed over several intervals (the whole run so far, or a range), per unit.
#[derive(Default)]
pub struct UnitTotals {
    pub cycles: u64,
    pub logs: UnitLogs,
    pub tp_issued: Vec<u64>,
    pub chip: ChipLog,
}

impl UnitTotals {
    fn add(&mut self, cycles: u64, logs: &UnitLogs, tp_issued: impl ExactSizeIterator<Item = u64>, chip: &ChipLog) {
        self.cycles += cycles;
        for (total, delta) in [(&mut self.logs.l1d, &logs.l1d), (&mut self.logs.l2, &logs.l2), (&mut self.logs.l3, &logs.l3)] {
            add_cache(total, delta);
        }
        add(&mut self.logs.dram.bytes_read, &logs.dram.bytes_read);
        add(&mut self.logs.dram.loads, &logs.dram.loads);
        add(&mut self.logs.dram.stores, &logs.dram.stores);
        add(&mut self.logs.rtc.rays, &logs.rtc.rays);
        add_iter(&mut self.tp_issued, tp_issued);
        add(&mut self.chip.issued, &chip.issued);
        add(&mut self.chip.resource_stalls, &chip.resource_stalls);
        add(&mut self.chip.data_stalls, &chip.data_stalls);
        self.chip.texture_loads += chip.texture_loads;
        self.chip.dram_bytes_written += chip.dram_bytes_written;
    }

    pub fn sample(&self) -> Option<Sample<'_>> {
        (self.cycles > 0).then(|| Sample { cycles: self.cycles, logs: &self.logs, tp: Tp::Wide(&self.tp_issued), chip: &self.chip })
    }
}

#[derive(Default)]
pub struct UnitHistory {
    pub intervals: Vec<UnitInterval>,
    pub totals: UnitTotals,
}

impl UnitHistory {
    pub fn push(&mut self, cycle: u64, cycles: u64, logs: UnitLogs, tp_issued: &[u64], chip: ChipLog) {
        self.totals.add(cycles, &logs, tp_issued.iter().copied(), &chip);

        let tp_issued = tp_issued.iter().map(|&v| v.min(u32::MAX as u64) as u32).collect();
        self.intervals.push(UnitInterval { cycle, cycles, logs, tp_issued, chip });
    }

    pub fn sample(&self, index: usize) -> Option<Sample<'_>> {
        self.intervals.get(index).map(|i| Sample { cycles: i.cycles, logs: &i.logs, tp: Tp::Narrow(&i.tp_issued), chip: &i.chip })
    }

    pub fn whole_run(&self) -> Option<Sample<'_>> {
        self.totals.sample()
    }

    /// Counters summed over a range of intervals.
    pub fn sum(&self, range: RangeInclusive<usize>) -> UnitTotals {
        let mut totals = UnitTotals::default();
        for i in &self.intervals[range] {
            totals.add(i.cycles, &i.logs, i.tp_issued.iter().map(|&v| v as u64), &i.chip);
        }
        totals
    }

    /// Index of the interval covering `cycle`: the first one ending at or after it.
    pub fn index_at(&self, cycle: f64) -> usize {
        self.intervals.partition_point(|i| (i.cycle as f64) < cycle).min(self.intervals.len().saturating_sub(1))
    }
}

pub enum Tp<'a> {
    Narrow(&'a [u32]),
    Wide(&'a [u64]),
}

impl Tp<'_> {
    pub fn get(&self, i: usize) -> Option<f64> {
        match self {
            Tp::Narrow(v) => v.get(i).map(|&x| x as f64),
            Tp::Wide(v) => v.get(i).map(|&x| x as f64),
        }
    }
}

/// Counters over some span of cycles: one interval, or the whole run.
pub struct Sample<'a> {
    pub cycles: u64,
    pub logs: &'a UnitLogs,
    pub tp: Tp<'a>,
    pub chip: &'a ChipLog,
}

/// What a group of units is and how it is laid out on the chip.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Thread processors: one row per TM, one column per TP.
    Tp,
    /// Per TM (L1d, RT core), grouped in rows by the L2 they share.
    Tm,
    L2,
    /// Per memory partition (L3 slice group and DRAM channel).
    Partition,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum Metric {
    TpIpc,
    L1dHitRate,
    L1dStalls,
    L1dBandwidth,
    RtRays,
    L2HitRate,
    L2Stalls,
    L2Bandwidth,
    L3HitRate,
    L3Stalls,
    L3Bandwidth,
    DramBandwidth,
}

impl Metric {
    pub const ALL: [Metric; 12] = [
        Metric::TpIpc,
        Metric::L1dHitRate,
        Metric::L1dStalls,
        Metric::L1dBandwidth,
        Metric::RtRays,
        Metric::L2HitRate,
        Metric::L2Stalls,
        Metric::L2Bandwidth,
        Metric::L3HitRate,
        Metric::L3Stalls,
        Metric::L3Bandwidth,
        Metric::DramBandwidth,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Metric::TpIpc => "TP · instructions per cycle",
            Metric::L1dHitRate => "L1d$ · hit rate",
            Metric::L1dStalls => "L1d$ · MSHR stalls",
            Metric::L1dBandwidth => "L1d$ · read bandwidth",
            Metric::RtRays => "RT core · ray throughput",
            Metric::L2HitRate => "L2$ · hit rate",
            Metric::L2Stalls => "L2$ · MSHR stalls",
            Metric::L2Bandwidth => "L2$ · read bandwidth",
            Metric::L3HitRate => "L3$ · hit rate",
            Metric::L3Stalls => "L3$ · MSHR stalls",
            Metric::L3Bandwidth => "L3$ · read bandwidth",
            Metric::DramBandwidth => "DRAM · read bandwidth",
        }
    }

    pub fn unit(self) -> &'static str {
        match self {
            Metric::TpIpc => "IPC",
            Metric::L1dHitRate | Metric::L2HitRate | Metric::L3HitRate => "% of accesses",
            Metric::L1dStalls | Metric::L2Stalls | Metric::L3Stalls => "% of bank-cycles",
            Metric::L1dBandwidth | Metric::L2Bandwidth | Metric::L3Bandwidth => "B/clk",
            Metric::RtRays => "MRays/s",
            Metric::DramBandwidth => "GB/s",
        }
    }

    pub fn kind(self) -> Kind {
        match self {
            Metric::TpIpc => Kind::Tp,
            Metric::L1dHitRate | Metric::L1dStalls | Metric::L1dBandwidth | Metric::RtRays => Kind::Tm,
            Metric::L2HitRate | Metric::L2Stalls | Metric::L2Bandwidth => Kind::L2,
            Metric::L3HitRate | Metric::L3Stalls | Metric::L3Bandwidth | Metric::DramBandwidth => Kind::Partition,
        }
    }

    pub fn available(self, hello: &Hello) -> bool {
        self != Metric::RtRays || hello.has_rt_core != 0
    }

    /// Scales that have a natural bound stay fixed so colors compare across runs.
    /// Everything else is scaled to the largest value seen in the run.
    pub fn fixed_range(self) -> Option<(f32, f32)> {
        match self {
            // a TP issues at most one instruction per cycle
            Metric::TpIpc => Some((0.0, 1.0)),
            Metric::L1dHitRate | Metric::L2HitRate | Metric::L3HitRate => Some((0.0, 100.0)),
            _ => None,
        }
    }

    /// One value per unit, laid out as `Kind` describes. `None` means undefined (e.g. no accesses).
    pub fn values(self, s: &Sample, hello: &Hello) -> Vec<Option<f32>> {
        let cycles = s.cycles.max(1) as f64;
        let seconds = cycles / hello.core_clock_hz;
        let l = s.logs;
        let v: Vec<Option<f64>> = match self {
            Metric::TpIpc => {
                let n = hello.num_tms as usize * hello.num_tps as usize;
                (0..n).map(|i| s.tp.get(i).map(|x| x / cycles)).collect()
            }
            Metric::L1dHitRate => hit_rate(&l.l1d),
            Metric::L2HitRate => hit_rate(&l.l2),
            Metric::L3HitRate => hit_rate(&l.l3),
            Metric::L1dStalls => stalls(&l.l1d, &hello.l1d, cycles),
            Metric::L2Stalls => stalls(&l.l2, &hello.l2, cycles),
            Metric::L3Stalls => stalls(&l.l3, &hello.l3, cycles),
            Metric::L1dBandwidth => per(&l.l1d.bytes_read, cycles),
            Metric::L2Bandwidth => per(&l.l2.bytes_read, cycles),
            Metric::L3Bandwidth => per(&l.l3.bytes_read, cycles),
            Metric::DramBandwidth => per(&l.dram.bytes_read, seconds * 1e9),
            Metric::RtRays => per(&l.rtc.rays, seconds * 1e6),
        };
        v.into_iter().map(|x| x.map(|x| x as f32)).collect()
    }

    /// Like `values`, but TPs are averaged per TM so the timeline has one row per TM.
    pub fn row_values(self, s: &Sample, hello: &Hello) -> Vec<Option<f32>> {
        let values = self.values(s, hello);
        if self.kind() != Kind::Tp {
            return values;
        }
        values
            .chunks(hello.num_tps.max(1) as usize)
            .map(|tm| {
                let known: Vec<f32> = tm.iter().flatten().copied().collect();
                (!known.is_empty()).then(|| known.iter().sum::<f32>() / known.len() as f32)
            })
            .collect()
    }
}

/// Color scale for a metric: its fixed range, or 0 to the largest value seen in the run.
pub fn range(metric: Metric, history: &UnitHistory, hello: &Hello) -> (f32, f32) {
    metric.fixed_range().unwrap_or_else(|| {
        let max = (0..history.intervals.len())
            .filter_map(|i| history.sample(i))
            .flat_map(|s| metric.row_values(&s, hello))
            .flatten()
            .fold(0.0f32, f32::max);
        (0.0, if max > 0.0 { max } else { 1.0 })
    })
}

/// Layout kind of a topology group's per-unit counters (`UnitGroup::stats`).
pub fn kind_for_stats(stats: &str) -> Option<Kind> {
    match stats {
        "tp" => Some(Kind::Tp),
        "l1d" | "rtc" => Some(Kind::Tm),
        "l2" => Some(Kind::L2),
        "l3" | "dram" => Some(Kind::Partition),
        _ => None,
    }
}

/// Bandwidth used across a link whose traffic is measured by the `traffic` counters,
/// as a fraction of that level's peak. `None` if unknown.
pub fn link_utilization(traffic: &str, s: &Sample, hello: &Hello) -> Option<f32> {
    let (bytes, peak): (u64, f64) = match traffic {
        "l1d" => (s.logs.l1d.bytes_read.iter().sum(), hello.l1d.peak_bytes_per_cycle),
        "l2" => (s.logs.l2.bytes_read.iter().sum(), hello.l2.peak_bytes_per_cycle),
        "l3" => (s.logs.l3.bytes_read.iter().sum(), hello.l3.peak_bytes_per_cycle),
        "dram" => (s.logs.dram.bytes_read.iter().sum(), hello.dram.peak_bytes_per_cycle),
        _ => return None,
    };
    (peak > 0.0).then(|| (bytes as f64 / s.cycles.max(1) as f64 / peak) as f32)
}

/// Snapshot grid dimensions `(rows, cols)` for a kind of unit.
pub fn grid(kind: Kind, hello: &Hello, units: usize) -> (usize, usize) {
    match kind {
        Kind::Tp => (hello.num_tms as usize, hello.num_tps as usize),
        Kind::Tm => {
            let cols = match hello.tms_per_l2 as usize {
                0 => 8,
                n => n,
            }
            .min(units.max(1));
            (units.div_ceil(cols), cols)
        }
        Kind::L2 | Kind::Partition => (1, units),
    }
}

/// Human-readable name of unit `index` for tooltips.
pub fn unit_name(kind: Kind, hello: &Hello, index: usize) -> String {
    match kind {
        Kind::Tp => {
            let tps = hello.num_tps.max(1) as usize;
            format!("TM {} · TP {}", index / tps, index % tps)
        }
        Kind::Tm => {
            let per_l2 = hello.tms_per_l2.max(1) as usize;
            format!("TM {index} (L2 {})", index / per_l2)
        }
        Kind::L2 => format!("L2 {index}"),
        Kind::Partition => format!("Partition {index}"),
    }
}

/// Name of timeline row `index` (TPs are averaged per TM there).
pub fn row_name(kind: Kind, hello: &Hello, index: usize) -> String {
    match kind {
        Kind::Tp => format!("TM {index} (average of {} TPs)", hello.num_tps),
        _ => unit_name(kind, hello, index),
    }
}

fn hit_rate(log: &UnitCacheLogs) -> Vec<Option<f64>> {
    (0..log.hits.len())
        .map(|i| {
            let hits = log.hits[i] as f64;
            let total = hits + at(&log.half_misses, i) + at(&log.misses, i);
            (total > 0.0).then(|| 100.0 * hits / total)
        })
        .collect()
}

fn stalls(log: &UnitCacheLogs, config: &CacheConfig, cycles: f64) -> Vec<Option<f64>> {
    let banks = (config.slices.max(1) * config.banks.max(1)) as f64;
    log.mshr_stalls.iter().map(|&s| Some(100.0 * s as f64 / (banks * cycles))).collect()
}

fn per(values: &[u64], divisor: f64) -> Vec<Option<f64>> {
    values.iter().map(|&v| Some(v as f64 / divisor)).collect()
}

fn at(values: &[u64], i: usize) -> f64 {
    values.get(i).copied().unwrap_or(0) as f64
}

fn add(total: &mut Vec<u64>, delta: &[u64]) {
    add_iter(total, delta.iter().copied());
}

fn add_iter(total: &mut Vec<u64>, delta: impl ExactSizeIterator<Item = u64>) {
    if total.len() < delta.len() {
        total.resize(delta.len(), 0);
    }
    for (t, d) in total.iter_mut().zip(delta) {
        *t += d;
    }
}

fn add_cache(total: &mut UnitCacheLogs, delta: &UnitCacheLogs) {
    add(&mut total.hits, &delta.hits);
    add(&mut total.half_misses, &delta.half_misses);
    add(&mut total.misses, &delta.misses);
    add(&mut total.mshr_stalls, &delta.mshr_stalls);
    add(&mut total.bytes_read, &delta.bytes_read);
    add(&mut total.bytes_written, &delta.bytes_written);
    add(&mut total.load_requests, &delta.load_requests);
    add(&mut total.store_requests, &delta.store_requests);
    add(&mut total.texture_requests, &delta.texture_requests);
    add(&mut total.rt_requests, &delta.rt_requests);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello() -> Hello {
        let mut hello = Hello { core_clock_hz: 1e9, num_tms: 2, num_tps: 2, tms_per_l2: 2, ..Default::default() };
        hello.l1d.banks = 4;
        hello
    }

    #[test]
    fn per_unit_metrics() {
        let hello = hello();
        let mut history = UnitHistory::default();
        let mut logs = UnitLogs::default();
        logs.l1d.hits = vec![3, 0];
        logs.l1d.misses = vec![1, 0];
        logs.l1d.mshr_stalls = vec![400, 0];
        history.push(100, 100, logs, &[100, 50, 0, 25], ChipLog::default());

        let s = history.sample(0).unwrap();
        assert_eq!(Metric::L1dHitRate.values(&s, &hello), [Some(75.0), None]);
        assert_eq!(Metric::L1dStalls.values(&s, &hello), [Some(100.0), Some(0.0)]);
        assert_eq!(Metric::TpIpc.values(&s, &hello), [Some(1.0), Some(0.5), Some(0.0), Some(0.25)]);
        assert_eq!(Metric::TpIpc.row_values(&s, &hello), [Some(0.75), Some(0.125)]);
    }

    #[test]
    fn whole_run_accumulates() {
        let hello = hello();
        let mut history = UnitHistory::default();
        for _ in 0..2 {
            let mut logs = UnitLogs::default();
            logs.l1d.bytes_read = vec![200, 100];
            history.push(0, 100, logs, &[10, 20, 30, 40], ChipLog::default());
        }
        let whole = history.whole_run().unwrap();
        assert_eq!(whole.cycles, 200);
        let range = history.sum(1..=1);
        assert_eq!(Metric::L1dBandwidth.values(&range.sample().unwrap(), &hello), [Some(2.0), Some(1.0)]);
        assert_eq!(range.tp_issued, [10, 20, 30, 40]);
        assert_eq!(Metric::L1dBandwidth.values(&whole, &hello), [Some(2.0), Some(1.0)]);
        assert_eq!(Metric::TpIpc.values(&whole, &hello)[3], Some(0.4));
    }

    #[test]
    fn tm_grid_groups_by_l2() {
        let mut hello = hello();
        hello.tms_per_l2 = 8;
        assert_eq!(grid(Kind::Tm, &hello, 64), (8, 8));
        assert_eq!(grid(Kind::Tm, &hello, 46), (6, 8));
        assert_eq!(unit_name(Kind::Tm, &hello, 17), "TM 17 (L2 2)");
    }
}
