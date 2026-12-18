use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::constants::{
    LARGE_IMAGE_PREFIX_SCAN, MBR_TYPE_GPT_PROTECTIVE, SCAN_CHUNK, SMALL_IMAGE_FULL_SCAN,
    SUBSTORE_HEADER_LEN, SUBSTORE_MAGIC_CSTR, SUPERBLOCK_READ_LEN, VIP_SUBSTORE_HINTS,
};
use crate::error::{Error, Result};
use crate::mbr::Mbr;
use crate::safety::{diagnose_probe_hint, open_read_only};
use crate::substore::Substore;
use crate::superblock::Superblock;

/// How the Dave partition was located inside the opened file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    /// File begins with the Dave superblock (a partition dump).
    PartitionImage,
    /// Whole-disk image; Dave lives at [`DaveImage::partition_offset`].
    WholeDisk,
    /// Caller supplied `--partition-offset`.
    ExplicitOffset,
}

/// Progress for a sequential scan (`substores --scan`, `carve`).
#[derive(Debug, Clone, Copy)]
pub struct ScanProgress {
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub hits: usize,
}

/// Read-only handle to a DaveSystemDisk partition inside a file.
///
/// The underlying file is opened with write disabled. There is no API that
/// writes to the *source* image. Carved bytes are copied to a caller-supplied
/// writer (a different file).
#[derive(Debug)]
pub struct DaveImage {
    path: PathBuf,
    file: std::fs::File,
    file_len: u64,
    partition_offset: u64,
    kind: ImageKind,
    superblock: Superblock,
}

impl DaveImage {
    /// Open `path` read-only. If `partition_offset` is `None`, auto-detect a
    /// Dave superblock at byte 0 or inside an MBR 0x83 partition.
    ///
    /// Raw block devices are refused; use [`DaveImage::open_with`] with
    /// `allow_device = true` (CLI: `--allow-device`).
    pub fn open(path: impl AsRef<Path>, partition_offset: Option<u64>) -> Result<Self> {
        Self::open_with(path, partition_offset, false)
    }

    /// Like [`DaveImage::open`], but `allow_device` permits `\\.\PhysicalDriveN`
    /// / `/dev/sdX`. The open is still read-only.
    pub fn open_with(
        path: impl AsRef<Path>,
        partition_offset: Option<u64>,
        allow_device: bool,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut file = open_read_only(&path, allow_device)?;
        let file_len = file
            .metadata()
            .map_err(|e| Error::io(Some(path.clone()), e))?
            .len();

        let (partition_offset, kind) = match partition_offset {
            Some(off) => (off, ImageKind::ExplicitOffset),
            None => detect_partition_offset(&mut file, file_len, &path)?,
        };

        if partition_offset >= file_len {
            return Err(Error::OffsetOutOfRange {
                offset: partition_offset,
                length: file_len,
            });
        }

        let mut header = vec![0u8; SUPERBLOCK_READ_LEN];
        let n = read_at(&mut file, partition_offset, &mut header)?;
        header.truncate(n);
        let superblock = Superblock::parse(&header).map_err(|e| {
            if let Some(hint) = diagnose_probe_hint(&header) {
                Error::not_dave(format!("{e}; {hint}"))
            } else {
                e
            }
        })?;

        Ok(Self {
            path,
            file,
            file_len,
            partition_offset,
            kind,
            superblock,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file_len(&self) -> u64 {
        self.file_len
    }

    /// Byte offset of the Dave partition inside the opened file.
    pub fn partition_offset(&self) -> u64 {
        self.partition_offset
    }

    pub fn kind(&self) -> ImageKind {
        self.kind
    }

    pub fn superblock(&self) -> &Superblock {
        &self.superblock
    }

    /// Bytes readable from the Dave partition start to EOF.
    pub fn readable_partition_len(&self) -> u64 {
        self.file_len.saturating_sub(self.partition_offset)
    }

    /// Absolute file offset of a partition-relative offset.
    pub fn abs_offset(&self, partition_relative: u64) -> Result<u64> {
        self.partition_offset
            .checked_add(partition_relative)
            .ok_or_else(|| Error::parse("offset overflow"))
    }

    /// Read `buf.len()` bytes at `offset` relative to the Dave partition start.
    pub fn read_partition(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let abs = self.abs_offset(offset)?;
        if abs >= self.file_len {
            return Err(Error::OffsetOutOfRange {
                offset: abs,
                length: self.file_len,
            });
        }
        read_at(&mut self.file, abs, buf)
    }

    /// Read `buf.len()` bytes at an absolute file offset.
    pub fn read_file(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if offset >= self.file_len {
            return Err(Error::OffsetOutOfRange {
                offset,
                length: self.file_len,
            });
        }
        read_at(&mut self.file, offset, buf)
    }

    /// Copy `length` bytes from a partition-relative offset into `writer`.
    ///
    /// The writer is the *destination* (a recovered file). The source image
    /// is only read.
    pub fn copy_partition_range<W, F>(
        &mut self,
        offset: u64,
        length: u64,
        writer: &mut W,
        mut progress: F,
    ) -> Result<u64>
    where
        W: Write,
        F: FnMut(ScanProgress),
    {
        let readable = self.readable_partition_len();
        if offset >= readable {
            return Err(Error::OffsetOutOfRange {
                offset: self.abs_offset(offset)?,
                length: self.file_len,
            });
        }
        let want = length.min(readable - offset);
        let mut copied = 0u64;
        let mut buf = vec![0u8; SCAN_CHUNK];
        while copied < want {
            let n = ((want - copied) as usize).min(buf.len());
            let got = self.read_partition(offset + copied, &mut buf[..n])?;
            if got == 0 {
                break;
            }
            writer.write_all(&buf[..got])?;
            copied += got as u64;
            progress(ScanProgress {
                bytes_done: copied,
                bytes_total: want,
                hits: 0,
            });
        }
        Ok(copied)
    }

    /// Locate inner substores (ViP hints + prefix scan; see [`DaveImage::substores_with_progress`]).
    pub fn substores(&mut self, full_scan: bool) -> Result<Vec<Substore>> {
        self.substores_with_progress(full_scan, |_| {})
    }

    /// Locate inner substores, reporting sequential-scan progress.
    ///
    /// Always checks the published ViP hint offsets (when they fall inside the
    /// file). Then scans either the whole readable partition (small images, or
    /// `full_scan`) or the first [`LARGE_IMAGE_PREFIX_SCAN`] bytes (large dumps).
    pub fn substores_with_progress<F>(
        &mut self,
        full_scan: bool,
        mut progress: F,
    ) -> Result<Vec<Substore>>
    where
        F: FnMut(ScanProgress),
    {
        let mut found: Vec<Substore> = Vec::new();

        for hint in VIP_SUBSTORE_HINTS {
            let off = hint.offset_bytes();
            if off >= self.readable_partition_len() {
                continue;
            }
            if let Some(ss) = self.try_substore(off)? {
                push_unique(&mut found, ss);
            }
        }

        let scan_end = if full_scan || self.readable_partition_len() <= SMALL_IMAGE_FULL_SCAN {
            self.readable_partition_len()
        } else {
            LARGE_IMAGE_PREFIX_SCAN.min(self.readable_partition_len())
        };
        self.scan_range(0, scan_end, &mut found, &mut progress)?;
        found.sort_by_key(|s| s.offset);
        Ok(found)
    }

    fn try_substore(&mut self, offset: u64) -> Result<Option<Substore>> {
        let mut header = vec![0u8; SUBSTORE_HEADER_LEN];
        let n = match self.read_partition(offset, &mut header) {
            Ok(n) => n,
            Err(Error::OffsetOutOfRange { .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        header.truncate(n);
        if !Substore::looks_like(&header) {
            return Ok(None);
        }
        let mut peek = vec![0u8; 256];
        let pn = self
            .read_partition(offset + header.len() as u64, &mut peek)
            .unwrap_or(0);
        peek.truncate(pn);
        match Substore::parse(offset, &header, &peek) {
            Ok(ss) => Ok(Some(ss)),
            Err(_) => Ok(None),
        }
    }

    fn scan_range<F>(
        &mut self,
        start: u64,
        end: u64,
        found: &mut Vec<Substore>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(ScanProgress),
    {
        if start >= end {
            return Ok(());
        }
        let magic = SUBSTORE_MAGIC_CSTR;
        let mut pos = start;
        let mut overlap = vec![0u8; 0];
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

            let mut search_from = 0;
            while let Some(rel) = find_bytes(&haystack[search_from..], magic) {
                let abs = hay_base + (search_from + rel) as u64;
                if let Some(ss) = self.try_substore(abs)? {
                    push_unique(found, ss);
                }
                search_from += rel + 1;
            }

            overlap = if chunk.len() >= magic.len() {
                chunk[chunk.len() - (magic.len() - 1)..].to_vec()
            } else {
                chunk
            };
            pos += n as u64;
            progress(ScanProgress {
                bytes_done: pos.saturating_sub(start),
                bytes_total: total,
                hits: found.len(),
            });
        }
        Ok(())
    }
}

fn detect_partition_offset(
    file: &mut std::fs::File,
    file_len: u64,
    path: &Path,
) -> Result<(u64, ImageKind)> {
    let mut probe = vec![0u8; SUPERBLOCK_READ_LEN.max(512)];
    let n = read_at(file, 0, &mut probe).map_err(|e| match e {
        Error::Io { source, .. } => Error::io(Some(path.to_path_buf()), source),
        other => other,
    })?;
    probe.truncate(n);

    if Superblock::looks_like(&probe) {
        return Ok((0, ImageKind::PartitionImage));
    }

    let extra = diagnose_probe_hint(&probe);

    if let Some(mbr) = Mbr::parse(&probe) {
        if mbr
            .partitions
            .iter()
            .any(|p| p.partition_type == MBR_TYPE_GPT_PROTECTIVE)
        {
            let mut msg = String::from(
                "GPT protective MBR (type 0xEE) — auto-detect only walks classic MBR 0x83 \
                 partitions. Pass --partition-offset with the Dave partition byte offset \
                 (from `fdisk -l` / testdisk, or `dave partitions` if a 0x83 slot still exists)",
            );
            if let Some(h) = extra {
                msg.push_str("; ");
                msg.push_str(&h);
            }
            return Err(Error::not_dave(msg));
        }

        let mut candidates: Vec<&crate::mbr::MbrPartition> =
            mbr.partitions.iter().filter(|p| p.is_linux()).collect();
        if candidates.is_empty() {
            candidates = mbr.partitions.iter().collect();
        }
        for part in candidates {
            let off = part.start_bytes();
            if off >= file_len {
                continue;
            }
            let mut hdr = vec![0u8; SUPERBLOCK_READ_LEN];
            if read_at(file, off, &mut hdr).is_err() {
                continue;
            }
            if Superblock::looks_like(&hdr) {
                return Ok((off, ImageKind::WholeDisk));
            }
        }
        let mut msg = String::from(
            "MBR present but no Linux 0x83 (or other) partition starts with DaveSystemDisk. \
             Try `dave partitions` and --partition-offset",
        );
        if let Some(h) = extra {
            msg.push_str("; ");
            msg.push_str(&h);
        }
        return Err(Error::not_dave(msg));
    }

    let mut msg = String::from(
        "file does not start with Echostar/DaveSystemDisk and is not an MBR disk image",
    );
    if let Some(h) = extra {
        msg.push_str("; ");
        msg.push_str(&h);
    }
    Err(Error::not_dave(msg))
}

fn read_at(file: &mut std::fs::File, offset: u64, buf: &mut [u8]) -> Result<usize> {
    file.seek(SeekFrom::Start(offset))?;
    let n = file.read(buf)?;
    Ok(n)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn push_unique(found: &mut Vec<Substore>, ss: Substore) {
    if !found.iter().any(|e| e.offset == ss.offset) {
        found.push(ss);
    }
}

/// Read the first 512 bytes of a file (read-only) for MBR listing without
/// requiring a Dave superblock.
pub fn read_lead_sector(path: &Path, allow_device: bool) -> Result<(u64, Vec<u8>)> {
    let mut file = open_read_only(path, allow_device)?;
    let file_len = file
        .metadata()
        .map_err(|e| Error::io(Some(path.to_path_buf()), e))?
        .len();
    let mut probe = vec![0u8; 512];
    let n = read_at(&mut file, 0, &mut probe)?;
    probe.truncate(n);
    Ok((file_len, probe))
}
