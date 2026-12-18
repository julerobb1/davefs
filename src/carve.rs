//! Naive MPEG PES / program-stream / transport-stream carving.
//!
//! This does **not** walk Dave allocation tables (those are still unknown).
//! It scans a byte range for MPEG start codes and 188-byte TS sync runs, then
//! reports contiguous regions a caller can copy out of the image. Encrypted
//! Dish recordings may carve as TS with unreadable payloads — this module
//! will not decrypt them.

use crate::constants::{
    LARGE_IMAGE_PREFIX_SCAN, MPEG_PACK_START, MPEG_START_CODE_PREFIX, MPEG_TS_PACKET_LEN,
    MPEG_TS_SYNC, SCAN_CHUNK,
};
use crate::error::Result;
use crate::image::{DaveImage, ScanProgress};

/// Default minimum carved-region size. Smaller hits are usually noise.
pub const DEFAULT_MIN_SIZE: u64 = 64 * 1024;

/// Default gap (bytes without a start code) that ends a PES/PS run.
pub const DEFAULT_MAX_GAP: u64 = 1024 * 1024;

/// Default number of consecutive 188-byte `0x47` packets to call a TS run.
pub const DEFAULT_MIN_TS_PACKETS: u32 = 16;

/// Kind of MPEG byte stream a [`CarvedRegion`] looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    /// PES packets (`00 00 01 E0` / audio / private) without pack headers.
    Pes,
    /// MPEG-2 program stream (saw `00 00 01 BA`).
    MpegPs,
    /// MPEG transport stream (188-byte packets starting with `0x47`).
    Ts,
}

impl StreamKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pes => "pes",
            Self::MpegPs => "mpg",
            Self::Ts => "ts",
        }
    }

    pub fn extension(self) -> &'static str {
        self.as_str()
    }

    pub fn parse_cli(s: &str) -> std::result::Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "pes" => Ok(Self::Pes),
            "mpg" | "ps" | "mpegps" => Ok(Self::MpegPs),
            "ts" | "m2ts" | "mpegts" => Ok(Self::Ts),
            other => Err(format!(
                "unknown stream kind {other:?}; expected pes, mpg/ps, or ts"
            )),
        }
    }
}

/// A contiguous byte range that looks like MPEG media.
#[derive(Debug, Clone)]
pub struct CarvedRegion {
    /// Offset from the Dave partition start.
    pub offset: u64,
    pub length: u64,
    pub kind: StreamKind,
    /// Start codes (PES/PS) or TS packets counted in this region.
    pub hits: u64,
    pub note: String,
}

impl CarvedRegion {
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.length)
    }
}

/// Options for [`DaveImage::carve`].
#[derive(Debug, Clone)]
pub struct CarveOptions {
    /// Partition-relative start offset.
    pub from: u64,
    /// Max bytes to scan from `from`. `None` means “until end of readable
    /// partition”, subject to [`Self::full_scan`].
    pub length: Option<u64>,
    /// Scan the whole readable range instead of the default 128 MiB prefix.
    pub full_scan: bool,
    /// Drop regions shorter than this.
    pub min_size: u64,
    /// PES/PS: close a run after this many bytes without a start code.
    pub max_gap: u64,
    /// TS: require at least this many consecutive sync packets.
    pub min_ts_packets: u32,
    /// Restrict to one kind. `None` means auto (TS preferred on overlap).
    pub kind: Option<StreamKind>,
}

impl Default for CarveOptions {
    fn default() -> Self {
        Self {
            from: 0,
            length: None,
            full_scan: false,
            min_size: DEFAULT_MIN_SIZE,
            max_gap: DEFAULT_MAX_GAP,
            min_ts_packets: DEFAULT_MIN_TS_PACKETS,
            kind: None,
        }
    }
}

impl DaveImage {
    /// Scan `[from, from+len)` (partition-relative) for MPEG PES/PS/TS runs.
    ///
    /// Does not write anything. The CLI copies hits to `--out-dir` afterwards.
    pub fn carve<F>(&mut self, opts: &CarveOptions, mut progress: F) -> Result<Vec<CarvedRegion>>
    where
        F: FnMut(ScanProgress),
    {
        let readable = self.readable_partition_len();
        let start = opts.from.min(readable);
        let default_len = if opts.full_scan {
            readable.saturating_sub(start)
        } else {
            LARGE_IMAGE_PREFIX_SCAN.min(readable.saturating_sub(start))
        };
        let len = opts.length.unwrap_or(default_len);
        let end = start.saturating_add(len).min(readable);
        if start >= end {
            return Ok(Vec::new());
        }

        let want_pes = matches!(
            opts.kind,
            None | Some(StreamKind::Pes) | Some(StreamKind::MpegPs)
        );
        let want_ts = matches!(opts.kind, None | Some(StreamKind::Ts));

        // Overlap so a TS run of min_ts_packets is never split invisibly, and
        // a 4-byte start code never straddles a chunk unseen.
        let overlap_len = (MPEG_TS_PACKET_LEN * opts.min_ts_packets.max(2) as usize)
            .max(MPEG_START_CODE_PREFIX.len() + 1);

        let mut pes_hits: Vec<CarvedRegion> = Vec::new();
        let mut ts_hits: Vec<CarvedRegion> = Vec::new();
        let mut pos = start;
        let mut overlap: Vec<u8> = Vec::new();
        let total = end.saturating_sub(start);

        while pos < end {
            let want = SCAN_CHUNK.min((end - pos) as usize);
            let mut chunk = vec![0u8; want];
            let n = self.read_partition(pos, &mut chunk)?;
            chunk.truncate(n);
            if chunk.is_empty() {
                break;
            }

            let mut haystack = overlap.clone();
            haystack.extend_from_slice(&chunk);
            let hay_base = pos.saturating_sub(overlap.len() as u64);

            if want_pes {
                pes_hits.extend(find_pes_runs(&haystack, hay_base, opts.max_gap, start, end));
            }
            if want_ts {
                ts_hits.extend(find_ts_runs(
                    &haystack,
                    hay_base,
                    opts.min_ts_packets,
                    start,
                    end,
                ));
            }

            overlap = if chunk.len() >= overlap_len {
                chunk[chunk.len() - overlap_len..].to_vec()
            } else {
                chunk.clone()
            };
            pos += n as u64;
            progress(ScanProgress {
                bytes_done: pos.saturating_sub(start),
                bytes_total: total,
                hits: pes_hits.len() + ts_hits.len(),
            });
        }

        merge_runs(&mut pes_hits, opts.max_gap);
        merge_runs(&mut ts_hits, 0);

        let mut out = match opts.kind {
            Some(StreamKind::Ts) => ts_hits,
            Some(StreamKind::Pes) | Some(StreamKind::MpegPs) => pes_hits
                .into_iter()
                .filter(|r| opts.kind == Some(r.kind) || opts.kind == Some(StreamKind::Pes))
                .collect(),
            None => {
                // Prefer TS when a PES run sits inside a transport stream
                // (PES is often the payload of TS).
                pes_hits.retain(|p| !ts_hits.iter().any(|t| ranges_overlap(p, t)));
                let mut all = ts_hits;
                all.extend(pes_hits);
                all
            }
        };

        out.retain(|r| r.length >= opts.min_size);
        if let Some(StreamKind::MpegPs) = opts.kind {
            out.retain(|r| r.kind == StreamKind::MpegPs);
        }
        out.sort_by_key(|r| r.offset);
        Ok(out)
    }
}

fn ranges_overlap(a: &CarvedRegion, b: &CarvedRegion) -> bool {
    a.offset < b.end() && b.offset < a.end()
}

fn merge_runs(runs: &mut Vec<CarvedRegion>, max_gap: u64) {
    if runs.len() < 2 {
        return;
    }
    runs.sort_by_key(|r| (kind_rank(r.kind), r.offset));
    let mut merged: Vec<CarvedRegion> = Vec::new();
    for run in runs.drain(..) {
        if let Some(prev) = merged.last_mut() {
            if prev.kind == run.kind && run.offset <= prev.end().saturating_add(max_gap) {
                let new_end = prev.end().max(run.end());
                prev.length = new_end.saturating_sub(prev.offset);
                prev.hits = prev.hits.saturating_add(run.hits);
                if prev.kind == StreamKind::Pes && run.kind == StreamKind::MpegPs {
                    prev.kind = StreamKind::MpegPs;
                    prev.note = "MPEG program stream (pack + PES start codes)".into();
                }
                continue;
            }
        }
        merged.push(run);
    }
    *runs = merged;
}

fn kind_rank(k: StreamKind) -> u8 {
    match k {
        StreamKind::Ts => 0,
        StreamKind::MpegPs => 1,
        StreamKind::Pes => 2,
    }
}

fn is_interesting_start_id(id: u8) -> bool {
    // Pack / system / elementary / PES stream ids commonly seen in DVR dumps.
    matches!(
        id,
        0xB3 | 0xB8 | 0xB9 | 0xBA | 0xBB | 0xBD | 0xBE | 0xBF | 0xC0..=0xEF
    )
}

pub(crate) fn find_pes_runs(
    data: &[u8],
    base: u64,
    max_gap: u64,
    clip_start: u64,
    clip_end: u64,
) -> Vec<CarvedRegion> {
    let mut runs = Vec::new();
    let mut run_start: Option<u64> = None;
    let mut last: u64 = 0;
    let mut hits: u64 = 0;
    let mut saw_pack = false;

    let mut i = 0;
    while i + 4 <= data.len() {
        if data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 1
            && is_interesting_start_id(data[i + 3])
        {
            let abs = base + i as u64;
            if abs < clip_start || abs >= clip_end {
                i += 1;
                continue;
            }
            let is_pack = data[i..i + 4] == *MPEG_PACK_START;
            match run_start {
                None => {
                    run_start = Some(abs);
                    last = abs;
                    hits = 1;
                    saw_pack = is_pack;
                }
                Some(_) if abs.saturating_sub(last) <= max_gap => {
                    last = abs;
                    hits += 1;
                    saw_pack |= is_pack;
                }
                Some(start) => {
                    push_pes(&mut runs, start, last, hits, saw_pack, clip_end);
                    run_start = Some(abs);
                    last = abs;
                    hits = 1;
                    saw_pack = is_pack;
                }
            }
            i += 4;
            continue;
        }
        i += 1;
    }

    if let Some(start) = run_start {
        push_pes(&mut runs, start, last, hits, saw_pack, clip_end);
    }
    runs
}

fn push_pes(
    runs: &mut Vec<CarvedRegion>,
    start: u64,
    last: u64,
    hits: u64,
    saw_pack: bool,
    clip_end: u64,
) {
    // Include a tail past the last start code so a lone packet still has body.
    // Cap at 64 KiB or clip_end; merge_runs will extend when the next chunk
    // continues the stream.
    let tail = 64 * 1024;
    let end = last.saturating_add(tail).min(clip_end);
    let length = end.saturating_sub(start);
    if length == 0 || hits == 0 {
        return;
    }
    let kind = if saw_pack {
        StreamKind::MpegPs
    } else {
        StreamKind::Pes
    };
    let note = if saw_pack {
        "MPEG program stream (00 00 01 BA pack headers)".into()
    } else {
        "MPEG PES start codes (00 00 01 E0/C0/…)".into()
    };
    runs.push(CarvedRegion {
        offset: start,
        length,
        kind,
        hits,
        note,
    });
}

pub(crate) fn find_ts_runs(
    data: &[u8],
    base: u64,
    min_packets: u32,
    clip_start: u64,
    clip_end: u64,
) -> Vec<CarvedRegion> {
    let pkt = MPEG_TS_PACKET_LEN;
    let min_packets = min_packets.max(2) as usize;
    let mut runs = Vec::new();
    let mut i = 0;
    while i + pkt <= data.len() {
        if data[i] != MPEG_TS_SYNC {
            i += 1;
            continue;
        }
        let abs = base + i as u64;
        if abs < clip_start || abs >= clip_end {
            i += 1;
            continue;
        }
        let mut packets = 0usize;
        let mut j = i;
        while j + pkt <= data.len() && data[j] == MPEG_TS_SYNC {
            let at = base + j as u64;
            if at >= clip_end {
                break;
            }
            packets += 1;
            j += pkt;
        }
        if packets >= min_packets {
            let length = (packets * pkt) as u64;
            let end = abs.saturating_add(length).min(clip_end);
            runs.push(CarvedRegion {
                offset: abs,
                length: end.saturating_sub(abs),
                kind: StreamKind::Ts,
                hits: packets as u64,
                note: format!("{packets} consecutive 188-byte MPEG-TS packets (sync 0x47)"),
            });
            i = j;
            continue;
        }
        i += 1;
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pes_run_from_repeated_e0() {
        let mut data = Vec::new();
        for _ in 0..8 {
            data.extend_from_slice(&[0x00, 0x00, 0x01, 0xE0, 0x00, 0x10]);
            data.extend_from_slice(&[0u8; 16]);
        }
        let runs = find_pes_runs(&data, 0, 1024, 0, data.len() as u64);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].kind, StreamKind::Pes);
        assert!(runs[0].hits >= 8);
        assert!(runs[0].length >= 8 * 22);
    }

    #[test]
    fn pack_header_marks_program_stream() {
        let mut data = MPEG_PACK_START.to_vec();
        data.extend_from_slice(&[0u8; 20]);
        data.extend_from_slice(&[0x00, 0x00, 0x01, 0xE0, 0x00, 0x08]);
        data.extend_from_slice(&[0u8; 8]);
        let runs = find_pes_runs(&data, 100, 1024, 100, 100 + data.len() as u64);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].kind, StreamKind::MpegPs);
        assert_eq!(runs[0].offset, 100);
    }

    #[test]
    fn ts_run_requires_consecutive_sync() {
        let mut data = vec![0u8; MPEG_TS_PACKET_LEN * 20];
        for i in 0..20 {
            data[i * MPEG_TS_PACKET_LEN] = MPEG_TS_SYNC;
        }
        let runs = find_ts_runs(&data, 0, 16, 0, data.len() as u64);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].kind, StreamKind::Ts);
        assert_eq!(runs[0].length, (188 * 20) as u64);
    }

    #[test]
    fn ts_ignores_lonely_sync_byte() {
        let mut data = vec![0u8; 1024];
        data[10] = MPEG_TS_SYNC;
        let runs = find_ts_runs(&data, 0, 16, 0, data.len() as u64);
        assert!(runs.is_empty());
    }
}
