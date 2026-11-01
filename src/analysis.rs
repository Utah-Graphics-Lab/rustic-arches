//! Figures for a span of cycles (an interval, a range or the whole run), the rules that read a
//! likely bottleneck from them, and the units that stand out from the rest of the chip.

use crate::model::{CACHE_LEVELS, banks};
use crate::protocol::{CacheConfig, Hello};
use crate::units::Sample;

/// A level running at this much of its peak bandwidth is the limiter.
const BANDWIDTH_BOUND: f64 = 70.0;
/// Cache banks stalled on full MSHRs this often…
const MSHR_STALLED: f64 = 20.0;
/// …while the next level down has bandwidth to spare: misses queue at the MSHRs, not on the link.
const BELOW_HAS_ROOM: f64 = 50.0;
/// TP issue slots lost waiting on operands.
const DATA_STALLED: f64 = 30.0;
/// TP issue slots lost to busy functional units.
const RESOURCE_STALLED: f64 = 20.0;
/// Most accesses to a cache miss.
const MOSTLY_MISSES: f64 = 50.0;
/// Accesses per cycle below which a cache's miss rate is not worth a hint.
const BUSY_ENOUGH: f64 = 0.05;
/// Coefficient of variation of instructions issued per TP.
const UNEVEN: f64 = 0.5;
/// Robust z-score (median and MAD) past which a unit is an outlier: the usual cutoff for modified
/// z-scores, high enough that a chip of 4096 TPs does not flag a few by chance every interval.
pub const OUTLIER_Z: f32 = 3.5;

/// One cache level, summed over its units.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Cache {
    pub accesses: u64,
    /// Percent of accesses.
    pub hit: Option<f64>,
    pub half_miss: Option<f64>,
    pub miss: Option<f64>,
    /// Percent of bank-cycles stalled on full MSHRs.
    pub mshr_stall: Option<f64>,
    /// Read bandwidth, percent of peak.
    pub bandwidth: Option<f64>,
}

/// Chip-wide figures over a span of cycles.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Figures {
    pub cycles: u64,
    /// Instructions issued per cycle, chip-wide.
    pub ipc: f64,
    /// Percent of TP issue slots used.
    pub issue: f64,
    /// Indexed like `CACHE_LEVELS`.
    pub caches: [Cache; 3],
    pub dram_gbps: f64,
    /// DRAM read bandwidth, percent of peak.
    pub dram: Option<f64>,
    pub dram_write_gbps: f64,
    pub mrays_per_s: Option<f64>,
    /// Percent of TP issue slots stalled on operands, and the instruction type most waited on with its share.
    pub data_stall: f64,
    pub top_data_stall: Option<(String, f64)>,
    /// Percent of TP issue slots stalled on busy units, and the type most held up with its share.
    pub resource_stall: f64,
    pub top_resource_stall: Option<(String, f64)>,
    /// Coefficient of variation of instructions issued per TP.
    pub tp_spread: Option<f64>,
}

pub fn figures(s: &Sample, hello: &Hello) -> Figures {
    let cycles = s.cycles.max(1) as f64;
    let seconds = cycles / hello.core_clock_hz;
    let tps = hello.num_tms as usize * hello.num_tps as usize;
    let slots = tps.max(1) as f64 * cycles;
    let issued: u64 = s.chip.issued.iter().sum();
    let configs = [&hello.l1d, &hello.l2, &hello.l3];
    let logs = [&s.logs.l1d, &s.logs.l2, &s.logs.l3];
    let caches = std::array::from_fn(|level| {
        let (log, config) = (logs[level], configs[level]);
        let [hits, half_misses, misses, stalls, bytes] = [&log.hits, &log.half_misses, &log.misses, &log.mshr_stalls, &log.bytes_read].map(|v| v.iter().sum::<u64>());
        let accesses = hits + half_misses + misses;
        let share = |n: u64| (accesses > 0).then(|| 100.0 * n as f64 / accesses as f64);
        Cache {
            accesses,
            hit: share(hits),
            half_miss: share(half_misses),
            miss: share(misses),
            mshr_stall: (!log.mshr_stalls.is_empty()).then(|| 100.0 * stalls as f64 / (banks(config) * cycles)),
            bandwidth: peak_share(bytes, cycles, config.peak_bytes_per_cycle, !log.bytes_read.is_empty()),
        }
    });
    let dram_read: u64 = s.logs.dram.bytes_read.iter().sum();
    let top = |stalls: &[u64]| {
        let total: u64 = stalls.iter().sum();
        let (i, &most) = stalls.iter().enumerate().max_by_key(|&(_, &n)| n)?;
        (most > 0).then(|| (hello.instr_types.get(i).cloned().unwrap_or_else(|| format!("type {i}")), 100.0 * most as f64 / total as f64))
    };
    let per_tp: Vec<f64> = (0..tps).filter_map(|i| s.tp.get(i)).collect();
    Figures {
        cycles: s.cycles,
        ipc: issued as f64 / cycles,
        issue: 100.0 * issued as f64 / slots,
        caches,
        dram_gbps: dram_read as f64 / seconds / 1e9,
        dram: peak_share(dram_read, cycles, hello.dram.peak_bytes_per_cycle, !s.logs.dram.bytes_read.is_empty()),
        dram_write_gbps: s.chip.dram_bytes_written as f64 / seconds / 1e9,
        mrays_per_s: (hello.has_rt_core != 0).then(|| s.logs.rtc.rays.iter().sum::<u64>() as f64 / seconds / 1e6),
        data_stall: 100.0 * s.chip.data_stalls.iter().sum::<u64>() as f64 / slots,
        top_data_stall: top(&s.chip.data_stalls),
        resource_stall: 100.0 * s.chip.resource_stalls.iter().sum::<u64>() as f64 / slots,
        top_resource_stall: top(&s.chip.resource_stalls),
        tp_spread: spread(&per_tp),
    }
}

fn peak_share(bytes: u64, cycles: f64, peak: f64, counted: bool) -> Option<f64> {
    (counted && peak > 0.0).then(|| 100.0 * bytes as f64 / cycles / peak)
}

/// Standard deviation over mean, for a set with a non-zero mean.
fn spread(values: &[f64]) -> Option<f64> {
    if values.len() < 2 {
        return None;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    if mean <= 0.0 {
        return None;
    }
    let variance = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64;
    Some(variance.sqrt() / mean)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// The likely limiter.
    Limit,
    /// Worth knowing, but not what holds the run back on its own.
    Note,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hint {
    pub severity: Severity,
    pub title: String,
    /// The numbers behind it and what to try.
    pub detail: String,
}

impl Hint {
    fn limit(title: String, detail: String) -> Self {
        Self { severity: Severity::Limit, title, detail }
    }

    fn note(title: String, detail: String) -> Self {
        Self { severity: Severity::Note, title, detail }
    }
}

/// The likely limiters of a span, most important first. Empty when nothing stands out.
pub fn hints(f: &Figures, hello: &Hello) -> Vec<Hint> {
    let mut hints = Vec::new();
    let configs = [&hello.l1d, &hello.l2, &hello.l3];

    // levels from DRAM up: a saturated lower level explains the stalls above it
    let mut saturated = Vec::new();
    if let Some(dram) = f.dram.filter(|&u| u >= BANDWIDTH_BOUND) {
        saturated.push("DRAM");
        hints.push(Hint::limit(
            "DRAM bandwidth bound".into(),
            format!("Reads use {dram:.0}% of peak DRAM bandwidth ({:.1} GB/s). Fewer misses in the L3$, or more DRAM channels, would help.", f.dram_gbps),
        ));
    }
    for level in (0..3).rev() {
        if let Some(bandwidth) = f.caches[level].bandwidth.filter(|&u| u >= BANDWIDTH_BOUND) {
            saturated.push(CACHE_LEVELS[level]);
            hints.push(Hint::limit(
                format!("{} bandwidth bound", CACHE_LEVELS[level]),
                format!("Reads use {bandwidth:.0}% of the {}'s peak bandwidth. More banks or wider ports would help.", CACHE_LEVELS[level]),
            ));
        }
    }

    for level in 0..3 {
        let Some(stall) = f.caches[level].mshr_stall.filter(|&s| s >= MSHR_STALLED) else { continue };
        let (below, below_use) = match level {
            2 => ("DRAM", f.dram),
            _ => (CACHE_LEVELS[level + 1], f.caches[level + 1].bandwidth),
        };
        let name = CACHE_LEVELS[level];
        match below_use {
            Some(used) if used < BELOW_HAS_ROOM => hints.push(Hint::limit(
                format!("{name} MSHRs limit outstanding misses"),
                format!(
                    "{name} banks stall on full MSHRs in {stall:.0}% of bank-cycles while the {below} is at only {used:.0}% of peak bandwidth: misses wait for a free MSHR, not for data. {}",
                    more_mshrs(configs[level])
                ),
            )),
            _ if saturated.contains(&below) => {} // explained by the level below
            _ => hints.push(Hint::note(
                format!("{name} MSHRs often full"),
                format!("{name} banks stall on full MSHRs in {stall:.0}% of bank-cycles. {}", more_mshrs(configs[level])),
            )),
        }
    }

    if f.data_stall >= DATA_STALLED {
        let waited_on = match &f.top_data_stall {
            Some((ty, share)) => format!(", {share:.0}% of them on {ty} results"),
            None => String::new(),
        };
        let advice = match f.top_data_stall.as_ref().map(|(ty, _)| ty.as_str()) {
            Some("LOAD" | "ATOMIC") => "Memory latency dominates: better hit rates, or more threads per TP to hide it.",
            Some("TRACERAY") => "TPs mostly wait for the RT core: traversal latency and its memory traffic dominate. A faster RT core, better hit rates for it, or more threads per TP to hide it.",
            Some("SAMPLE2D") => "Texture fetch latency dominates: better texture hit rates, or more threads per TP to hide it.",
            Some("FCHTHRD") => "Fetching new threads is slow: the shared thread counter is contended.",
            _ => "More threads per TP would hide more of it.",
        };
        hints.push(Hint::limit(
            "Latency bound: TPs wait on operands".into(),
            format!("TPs stall waiting on operands in {:.0}% of issue slots{waited_on}, and issue in {:.0}%. {advice}", f.data_stall, f.issue),
        ));
    }
    if f.resource_stall >= RESOURCE_STALLED {
        let busy = match &f.top_resource_stall {
            Some((ty, share)) => format!(", {share:.0}% of them {ty}"),
            None => String::new(),
        };
        hints.push(Hint::limit(
            "Functional units busy".into(),
            format!("TPs stall on busy units in {:.0}% of issue slots{busy}. More or faster units of that kind would help.", f.resource_stall),
        ));
    }

    for level in 0..3 {
        let c = &f.caches[level];
        if let Some(miss) = c.miss.filter(|&m| m >= MOSTLY_MISSES)
            && c.accesses as f64 / f.cycles.max(1) as f64 >= BUSY_ENOUGH
        {
            let name = CACHE_LEVELS[level];
            hints.push(Hint::note(
                format!("Most {name} accesses miss"),
                format!("{miss:.0}% of {} {name} accesses miss: the working set does not fit in the {name} ({}).", crate::app::si(c.accesses as f64), size(configs[level])),
            ));
        }
    }

    if let Some(spread) = f.tp_spread.filter(|&s| s >= UNEVEN) {
        hints.push(Hint::note(
            "Uneven load across TPs".into(),
            format!("Instructions issued per TP vary by {:.0}% of the mean. The Units tab marks the TPs that stand out.", spread * 100.0),
        ));
    }

    hints.sort_by_key(|h| h.severity);
    hints
}

fn more_mshrs(config: &CacheConfig) -> String {
    format!("More MSHRs (now {} per bank) would let more misses overlap.", config.mshrs)
}

/// e.g. "512 KB each" for 16 units, "4 MB" for one.
fn size(config: &CacheConfig) -> String {
    let bytes = config.size as f64;
    let each = match bytes {
        b if b >= (1 << 20) as f64 => format!("{} MB", trim(b / (1 << 20) as f64)),
        b if b >= 1024.0 => format!("{} KB", trim(b / 1024.0)),
        b => format!("{b} B"),
    };
    if config.units > 1 { format!("{each} each") } else { each }
}

fn trim(value: f64) -> String {
    format!("{value:.1}").trim_end_matches(".0").to_owned()
}

/// Units whose value is far from the chip's: `(index, robust z-score)`, most extreme first.
/// The scale is the median absolute deviation, so a few outliers cannot hide each other.
/// `min_gap`: how far from the median a value must also be, so tiny spreads do not flag units.
pub fn outliers(values: &[Option<f32>], min_gap: f32) -> Vec<(usize, f32)> {
    let known: Vec<f32> = values.iter().flatten().copied().collect();
    if known.len() < 8 {
        return Vec::new();
    }
    let median = median_of(known.clone());
    let mad = median_of(known.iter().map(|v| (v - median).abs()).collect());
    // MAD is 0 when most units agree exactly; fall back to the mean absolute deviation
    let scale = if mad > 0.0 { mad * 1.4826 } else { known.iter().map(|v| (v - median).abs()).sum::<f32>() / known.len() as f32 * 1.2533 };
    if scale <= f32::EPSILON * median.abs().max(1.0) {
        return Vec::new();
    }
    let mut found: Vec<(usize, f32)> = values
        .iter()
        .enumerate()
        .filter_map(|(i, v)| v.map(|v| (i, v - median)))
        .filter(|&(_, gap)| gap.abs() >= min_gap)
        .map(|(i, gap)| (i, gap / scale))
        .filter(|&(_, z)| z.abs() >= OUTLIER_Z)
        .collect();
    found.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
    found
}

fn median_of(mut values: Vec<f32>) -> f32 {
    values.sort_by(f32::total_cmp);
    let n = values.len();
    if n % 2 == 1 { values[n / 2] } else { (values[n / 2 - 1] + values[n / 2]) / 2.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello() -> Hello {
        let cache = |mshrs| CacheConfig { units: 1, size: 65536, slices: 1, banks: 4, mshrs, peak_bytes_per_cycle: 64.0, ..Default::default() };
        Hello { core_clock_hz: 1e9, num_tms: 1, num_tps: 4, l1d: cache(8), l2: cache(16), l3: cache(32), instr_types: vec!["LOAD".into(), "FADD".into()], ..Default::default() }
    }

    fn figures() -> Figures {
        Figures { cycles: 1000, issue: 60.0, dram: Some(10.0), caches: std::array::from_fn(|_| Cache { bandwidth: Some(10.0), mshr_stall: Some(0.0), ..Default::default() }), ..Default::default() }
    }

    fn titles(f: &Figures) -> Vec<String> {
        hints(f, &hello()).into_iter().map(|h| h.title).collect()
    }

    #[test]
    fn quiet_run_has_no_hints() {
        assert!(titles(&figures()).is_empty());
    }

    #[test]
    fn mshr_stalls_with_idle_level_below_are_the_limit() {
        let mut f = figures();
        f.caches[1].mshr_stall = Some(35.0);
        let h = hints(&f, &hello());
        assert_eq!(h[0].title, "L2$ MSHRs limit outstanding misses");
        assert_eq!(h[0].severity, Severity::Limit);
        assert!(h[0].detail.contains("now 16 per bank"), "{}", h[0].detail);
    }

    #[test]
    fn saturated_dram_explains_l3_stalls() {
        let mut f = figures();
        f.dram = Some(85.0);
        f.caches[2].mshr_stall = Some(40.0);
        assert_eq!(titles(&f), ["DRAM bandwidth bound"]);
    }

    #[test]
    fn data_stalls_name_what_is_waited_on() {
        let mut f = figures();
        f.data_stall = 45.0;
        f.top_data_stall = Some(("LOAD".into(), 80.0));
        let h = hints(&f, &hello());
        assert!(h[0].detail.contains("80% of them on LOAD results"), "{}", h[0].detail);
        assert!(h[0].detail.contains("Memory latency"), "{}", h[0].detail);
    }

    #[test]
    fn sizes_in_binary_units() {
        let config = |units, size| CacheConfig { units, size, ..Default::default() };
        assert_eq!(size(&config(16, 524_288)), "512 KB each");
        assert_eq!(size(&config(1, 4 << 20)), "4 MB");
        assert_eq!(size(&config(1, 1536 << 10)), "1.5 MB");
    }

    #[test]
    fn limits_come_before_notes() {
        let mut f = figures();
        f.tp_spread = Some(0.8);
        f.caches[0].bandwidth = Some(90.0);
        assert_eq!(titles(&f), ["L1d$ bandwidth bound", "Uneven load across TPs"]);
    }

    #[test]
    fn computes_figures_from_a_sample() {
        use crate::protocol::{UnitCacheLogs, UnitLogs};
        use crate::units::{ChipLog, Tp};
        let mut logs = UnitLogs {
            l1d: UnitCacheLogs { hits: vec![60, 30], half_misses: vec![0, 0], misses: vec![10, 0], mshr_stalls: vec![200, 0], bytes_read: vec![6400, 0], ..Default::default() },
            ..Default::default()
        };
        logs.dram.bytes_read = vec![3200];
        let chip = ChipLog { issued: vec![1000, 1000], data_stalls: vec![800, 0], resource_stalls: vec![0, 0], ..Default::default() };
        let tp = [500u64, 500, 500, 500];
        let s = Sample { cycles: 1000, logs: &logs, tp: Tp::Wide(&tp), chip: &chip };
        let mut h = hello();
        h.dram.peak_bytes_per_cycle = 32.0;
        let f = super::figures(&s, &h);
        assert_eq!(f.ipc, 2.0);
        assert_eq!(f.issue, 50.0);
        assert_eq!(f.caches[0].hit, Some(90.0));
        assert_eq!(f.caches[0].mshr_stall, Some(5.0)); // 200 of 4 banks × 1000 cycles
        assert_eq!(f.caches[0].bandwidth, Some(10.0)); // 6.4 of 64 B/clk
        assert_eq!(f.dram, Some(10.0));
        assert_eq!(f.data_stall, 20.0);
        assert_eq!(f.top_data_stall, Some(("LOAD".into(), 100.0)));
        assert_eq!(f.tp_spread, Some(0.0));
        assert_eq!(f.caches[1].hit, None, "no L2 counters");
    }

    #[test]
    fn finds_outliers_robustly() {
        let mut values: Vec<Option<f32>> = (0..32).map(|i| Some(1.0 + (i % 4) as f32 * 0.01)).collect();
        values[5] = Some(0.2);
        values[9] = Some(3.0);
        values[12] = None;
        let found: Vec<usize> = outliers(&values, 0.0).into_iter().map(|(i, _)| i).collect();
        assert_eq!(found, [9, 5]);
        // far in MADs but close in value
        let found: Vec<usize> = outliers(&values, 1.0).into_iter().map(|(i, _)| i).collect();
        assert_eq!(found, [9]);
        // all equal: nothing stands out
        assert!(outliers(&[Some(1.0); 16], 0.0).is_empty());
    }
}
