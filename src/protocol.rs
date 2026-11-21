//! Wire protocol spoken by Arches' `LiveStream` (src/arches-v2/util/live-stream.hpp).
//!
//! Every message is `[u32 length][u8 type][payload]`, little-endian, where `length`
//! counts the type byte plus the payload.

use std::io::{self, Read};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

use crate::bvh;

pub const HELLO: u8 = 1;
pub const STATS: u8 = 2;
pub const FRAME: u8 = 3;
pub const DONE: u8 = 4;
/// Written by RusticArches, not Arches: the run's bookmarks, appended to its recording whenever they
/// change. The last one in a file is the current list.
pub const BOOKMARKS: u8 = 5;
/// BVH topology for the treemap, sent once after a HELLO with `has_bvh`.
pub const BVH: u8 = 6;
/// Per-node, per-pixel and trace data for the interval of the STATS just before it.
pub const BVH_STATS: u8 = 7;
/// Camera and triangles for the 3D view, sent once right after BVH.
pub const MESH: u8 = 8;

/// Guards against a corrupt length prefix allocating gigabytes.
const MAX_MESSAGE_LEN: u32 = 512 << 20;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Hello {
    pub version: u32,
    pub arch: String,
    pub scene: String,
    pub core_clock_hz: f64,
    pub dram_clock_hz: f64,
    pub logging_interval: u64,
    pub num_tms: u32,
    pub num_tps: u32,
    pub num_threads: u32,
    pub num_partitions: u32,
    pub framebuffer_width: u32,
    pub framebuffer_height: u32,
    pub has_rt_core: u32,
    /// BVH and BVH_STATS messages follow (Arches' `--bvh-stream`, needs an RT core).
    pub has_bvh: u32,
    /// How many TMs (and so L1d caches) share one L2.
    pub tms_per_l2: u32,
    /// The simulated architecture, as recorded where Arches constructs its units.
    pub topology: Topology,
    pub dram: DramConfig,
    pub l3: CacheConfig,
    pub l2: CacheConfig,
    pub l1d: CacheConfig,
    pub instr_types: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Topology {
    pub groups: Vec<UnitGroup>,
    pub links: Vec<Link>,
}

/// `count` identical units. With a `parent`, they are split evenly among the parent's units.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct UnitGroup {
    pub id: String,
    pub label: String,
    pub count: u32,
    pub parent: String,
    /// Key of this group's per-unit counters in STATS (`l1d`, `tp`, ...), or empty.
    pub stats: String,
    pub props: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Link {
    pub from: String,
    pub to: String,
    /// `one`, `group`, `all` or `local`; see `Topology::link` in Arches' live-stream.hpp.
    pub map: String,
    /// Per-unit counters whose `bytes_read` measure the data crossing this link, or empty.
    pub traffic: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DramConfig {
    pub units: u32,
    pub peak_bytes_per_cycle: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    pub units: u32,
    pub size: u64,
    pub associativity: u32,
    pub slices: u32,
    pub banks: u32,
    pub mshrs: u32,
    pub latency: u32,
    pub peak_bytes_per_cycle: f64,
}

/// Raw counters for one logging interval of `cycles` cycles ending at `cycle`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Stats {
    pub cycle: u64,
    pub cycles: u64,
    pub wall_time_s: f64,
    pub threads_launched: u64,
    pub dram: DramLog,
    pub l3: CacheLog,
    pub l2: CacheLog,
    pub l1d: CacheLog,
    pub tu: TextureLog,
    pub rtc: RtCoreLog,
    pub tp: TpLog,
    pub units: UnitLogs,
}

/// Per-unit counters for one interval, indexed by unit (TM for L1d/RT core, L2 index, partition for L3/DRAM).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct UnitLogs {
    pub l1d: UnitCacheLogs,
    pub l2: UnitCacheLogs,
    pub l3: UnitCacheLogs,
    pub dram: UnitDramLogs,
    pub rtc: UnitRtCoreLogs,
}

impl UnitLogs {
    pub fn is_empty(&self) -> bool {
        self.l1d.hits.is_empty() && self.dram.bytes_read.is_empty()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct UnitCacheLogs {
    pub hits: Vec<u64>,
    pub half_misses: Vec<u64>,
    pub misses: Vec<u64>,
    pub mshr_stalls: Vec<u64>,
    pub bytes_read: Vec<u64>,
    /// Store bytes passed on toward DRAM; stores bypass the caches. Newer Arches builds only.
    pub bytes_written: Vec<u64>,
    /// L1d$ only, newer Arches builds: requests accepted, by the unit that sent them.
    pub load_requests: Vec<u64>,
    pub store_requests: Vec<u64>,
    pub texture_requests: Vec<u64>,
    pub rt_requests: Vec<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct UnitDramLogs {
    pub bytes_read: Vec<u64>,
    pub loads: Vec<u64>,
    pub stores: Vec<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct UnitRtCoreLogs {
    pub rays: Vec<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DramLog {
    pub loads: u64,
    pub stores: u64,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub unique_loads: u64,
    pub unique_rows: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CacheLog {
    pub hits: u64,
    pub misses: u64,
    pub half_misses: u64,
    pub uncached_requests: u64,
    pub mshr_stalls: u64,
    pub bytes_read: u64,
    pub tag_array_access: u64,
    pub data_array_reads: u64,
    pub data_array_writes: u64,
}

impl CacheLog {
    pub fn accesses(&self) -> u64 {
        self.hits + self.half_misses + self.misses
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct TextureLog {
    pub texels: u64,
    pub loads: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RtCoreLog {
    pub rays: u64,
    pub nodes: u64,
    pub strips: u64,
    pub tris: u64,
    pub restarts: u64,
    pub hits_returned: u64,
}

/// Per instruction type counters, indexed like `Hello::instr_types`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct TpLog {
    pub issued: Vec<u64>,
    pub resource_stalls: Vec<u64>,
    pub data_stalls: Vec<u64>,
    /// Instructions issued per TP, TM-major: `tm * num_tps + tp`.
    pub issued_per_tp: Vec<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Done {
    pub cycles: u64,
    pub frame_time_s: f64,
    pub wall_time_s: f64,
    pub power_w: Option<f64>,
    pub energy_j: Option<f64>,
    pub rays: u64,
}

/// Framebuffer snapshot. Rows are bottom-up, as Arches stores them.
#[derive(Debug, Clone)]
pub struct Frame {
    pub cycle: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Hello(Box<Hello>),
    Stats(Box<Stats>),
    Frame(Frame),
    Done(Done),
    Bookmarks(Vec<Bookmark>),
    Bvh(Box<bvh::Topology>),
    BvhStats(Box<bvh::Interval>),
    Mesh(Box<bvh::Mesh>),
}

/// A note pinned to a cycle of the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub cycle: u64,
    pub note: String,
}

/// Reads one raw `(type, payload)` pair. Returns `Ok(None)` on a clean end of stream.
pub fn read_raw(reader: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 5];
    match reader.read_exact(&mut header[..1]) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    reader.read_exact(&mut header[1..])?;

    let len = u32::from_le_bytes(header[..4].try_into().unwrap());
    if len == 0 || len > MAX_MESSAGE_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("bad message length {len}")));
    }

    let mut payload = vec![0u8; len as usize - 1];
    reader.read_exact(&mut payload)?;
    Ok(Some((header[4], payload)))
}

/// Encodes a raw message in wire format, for recordings.
pub fn encode_raw(ty: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.extend_from_slice(&(payload.len() as u32 + 1).to_le_bytes());
    out.push(ty);
    out.extend_from_slice(payload);
    out
}

/// Decodes a raw message. Unknown types yield `Ok(None)` so newer Arches builds stay compatible.
pub fn decode(ty: u8, payload: &[u8]) -> anyhow::Result<Option<Message>> {
    Ok(Some(match ty {
        HELLO => Message::Hello(Box::new(serde_json::from_slice(payload).context("HELLO")?)),
        STATS => Message::Stats(Box::new(serde_json::from_slice(payload).context("STATS")?)),
        DONE => Message::Done(serde_json::from_slice(payload).context("DONE")?),
        BOOKMARKS => Message::Bookmarks(serde_json::from_slice(payload).context("BOOKMARKS")?),
        BVH => Message::Bvh(Box::new(bvh::Topology::decode(payload).context("BVH")?)),
        BVH_STATS => Message::BvhStats(Box::new(bvh::Interval::decode(payload).context("BVH_STATS")?)),
        MESH => Message::Mesh(Box::new(bvh::Mesh::decode(payload).context("MESH")?)),
        FRAME => {
            if payload.len() < 16 {
                bail!("FRAME too short");
            }
            let cycle = u64::from_le_bytes(payload[0..8].try_into().unwrap());
            let width = u32::from_le_bytes(payload[8..12].try_into().unwrap());
            let height = u32::from_le_bytes(payload[12..16].try_into().unwrap());
            let rgba = payload[16..].to_vec();
            if rgba.len() != width as usize * height as usize * 4 {
                bail!("FRAME is {} bytes, expected {width}x{height}x4", rgba.len());
            }
            Message::Frame(Frame { cycle, width, height, rgba })
        }
        _ => return Ok(None),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_a_frame() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&42u64.to_le_bytes());
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

        let wire = encode_raw(FRAME, &payload);
        let (ty, raw) = read_raw(&mut wire.as_slice()).unwrap().unwrap();
        let Some(Message::Frame(frame)) = decode(ty, &raw).unwrap() else { panic!("not a frame") };
        assert_eq!((frame.cycle, frame.width, frame.height), (42, 2, 1));
        assert_eq!(frame.rgba, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn parses_stats_json_from_arches() {
        let json = br#"{"cycle":20000,"cycles":10000,"wall_time_s":1.5,"threads_launched":7,
            "dram":{"loads":1,"stores":2,"bytes_read":3,"bytes_written":4,"unique_loads":5,"unique_rows":6},
            "l3":{"hits":1,"misses":2,"half_misses":3,"uncached_requests":0,"mshr_stalls":0,"bytes_read":0,"tag_array_access":0,"data_array_reads":0,"data_array_writes":0},
            "tu":{"texels":0,"loads":0},"rtc":{"rays":9},"tp":{"issued":[1,2],"resource_stalls":[0,0],"data_stalls":[0,1]}}"#;
        let Some(Message::Stats(stats)) = decode(STATS, json).unwrap() else { panic!("not stats") };
        assert_eq!(stats.cycle, 20000);
        assert_eq!(stats.l3.accesses(), 6);
        assert_eq!(stats.rtc.rays, 9);
        assert_eq!(stats.tp.issued, [1, 2]);
    }

    #[test]
    fn round_trips_bookmarks() {
        let bookmarks = vec![Bookmark { cycle: 1200, note: "L2 stalls start".into() }];
        let wire = encode_raw(BOOKMARKS, &serde_json::to_vec(&bookmarks).unwrap());
        let (ty, raw) = read_raw(&mut wire.as_slice()).unwrap().unwrap();
        let Some(Message::Bookmarks(read)) = decode(ty, &raw).unwrap() else { panic!("not bookmarks") };
        assert_eq!(read, bookmarks);
    }

    #[test]
    fn clean_eof_is_none() {
        assert!(read_raw(&mut [].as_slice()).unwrap().is_none());
    }
}
