//! Read-only open helpers and “did Windows initialize this disk?” diagnostics.

use std::fs::{File, OpenOptions};
use std::path::Path;

use crate::constants::{
    DISK_MAGIC_CSTR, MBR_TYPE_GPT_PROTECTIVE, MBR_TYPE_NTFS_EXFAT, VENDOR_CSTR,
};
use crate::error::{Error, Result};
use crate::mbr::Mbr;
use crate::superblock::Superblock;

/// True when `path` is (or looks like) a raw disk node, not a regular image file.
///
/// Unix: `stat` reports a block or character device. Windows: `\\.\PhysicalDriveN`
/// / `\\?\` device paths. Regular files under `/dev/shm` are *not* treated as
/// devices (they are tmpfs files).
pub fn path_looks_like_raw_device(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let ft = meta.file_type();
            if ft.is_block_device() || ft.is_char_device() {
                return true;
            }
        }
    }

    let s = path.to_string_lossy();
    let u = s.to_ascii_uppercase();
    if u.contains("PHYSICALDRIVE") {
        return true;
    }
    if s.starts_with(r"\\.\") || s.starts_with(r"\\?\") {
        return true;
    }
    false
}

/// Open `path` for reading only. Never creates the file, never requests write.
///
/// Raw devices require `allow_device` (the CLI flag `--allow-device`). Image
/// files always open. This does not make a USB disk read-only at the OS level —
/// image with ddrescue when you can.
pub fn open_read_only(path: &Path, allow_device: bool) -> Result<File> {
    if path_looks_like_raw_device(path) && !allow_device {
        return Err(Error::DeviceRefused {
            path: path.to_path_buf(),
        });
    }

    OpenOptions::new()
        .read(true)
        .write(false)
        .create(false)
        .open(path)
        .map_err(|e| Error::io(Some(path.to_path_buf()), e))
}

/// Refuse to create/truncate a raw device. Used for fixture images and carve
/// output, never for the DVR source.
pub fn create_new_file(path: &Path, overwrite: bool) -> Result<File> {
    if path_looks_like_raw_device(path) {
        return Err(Error::parse(format!(
            "refusing to write {} — it looks like a raw disk device. \
             Pick a regular file path for output (for example a .img on another disk).",
            path.display()
        )));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::io(Some(parent.to_path_buf()), e))?;
        }
    }
    let mut opts = OpenOptions::new();
    opts.write(true);
    if overwrite {
        opts.create(true).truncate(true);
    } else {
        opts.create_new(true);
    }
    opts.open(path)
        .map_err(|e| Error::io(Some(path.to_path_buf()), e))
}

/// Notes about bytes at the start of a file that is not (or may not be) Dave.
///
/// Used to catch the common disaster of Windows Disk Management initializing
/// the DVR as NTFS/exFAT, and to explain GPT vs classic MBR.
pub fn diagnose_probe(probe: &[u8]) -> Vec<String> {
    let mut notes = Vec::new();

    if Superblock::looks_like(probe) {
        notes.push("starts with Echostar/DaveSystemDisk (this *is* a Dave partition image)".into());
        return notes;
    }

    if probe.len() >= VENDOR_CSTR.len() && probe.starts_with(&VENDOR_CSTR[..VENDOR_CSTR.len() - 1])
    {
        notes.push(
            "Echostar vendor string is present but DaveSystemDisk magic is missing or truncated"
                .into(),
        );
    }

    if probe.len() >= 11 && &probe[3..11] == b"NTFS    " {
        notes.push(
            "OEM ID is NTFS — Windows may have initialized this disk. \
             Do not format it again. If you have an earlier ddrescue image, use that."
                .into(),
        );
    }
    if probe.len() >= 11 && &probe[3..11] == b"EXFAT   " {
        notes.push(
            "OEM ID is exFAT — Windows may have initialized this disk. \
             Do not format it again."
                .into(),
        );
    }
    if probe.len() >= 0x5A && &probe[0x52..0x5A] == b"FAT32   " {
        notes.push("FAT32 signature at +0x52 — not a DaveSystemDisk superblock".into());
    }
    if probe.len() >= 8 && &probe[0..8] == b"EFI PART" {
        notes.push("GPT header at LBA 0 (unusual; GPT usually sits at LBA 1)".into());
    }

    if let Some(mbr) = Mbr::parse(probe) {
        if mbr
            .partitions
            .iter()
            .any(|p| p.partition_type == MBR_TYPE_GPT_PROTECTIVE)
        {
            notes.push(
                "GPT protective MBR (type 0xEE). Auto-detect only walks classic MBR 0x83 slots; \
                 pass --partition-offset if you know where the Dave partition starts"
                    .into(),
            );
        }
        if mbr
            .partitions
            .iter()
            .any(|p| p.partition_type == MBR_TYPE_NTFS_EXFAT)
        {
            notes.push(
                "MBR type 0x07 (NTFS/exFAT/HPFS) present — typical of a Windows-initialized disk, \
                 not a stock ViP DVR layout"
                    .into(),
            );
        }
        if mbr.partitions.is_empty() {
            notes.push("MBR signature 55 AA is present but every partition slot is empty".into());
        }
    }

    if probe.len() >= DISK_MAGIC_CSTR.len()
        && probe
            .windows(DISK_MAGIC_CSTR.len())
            .any(|w| w == DISK_MAGIC_CSTR)
    {
        notes.push(
            "DaveSystemDisk magic appears somewhere in the first sector-sized probe — \
             try --partition-offset if auto-detect missed it"
                .into(),
        );
    }

    notes
}

/// Format diagnostic notes as a single hint string, or None if empty.
pub fn diagnose_probe_hint(probe: &[u8]) -> Option<String> {
    let notes = diagnose_probe(probe);
    if notes.is_empty() {
        None
    } else {
        Some(notes.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn windows_physical_drive_is_a_device() {
        assert!(path_looks_like_raw_device(Path::new(r"\\.\PhysicalDrive2")));
        assert!(path_looks_like_raw_device(Path::new(r"\\.\physicaldrive0")));
    }

    #[test]
    fn regular_image_name_is_not_a_device() {
        assert!(!path_looks_like_raw_device(Path::new("dvr.img")));
        assert!(!path_looks_like_raw_device(Path::new("/tmp/dvr.dd")));
        assert!(!path_looks_like_raw_device(&PathBuf::from("disk.bin")));
    }

    #[test]
    fn ntfs_boot_sector_is_diagnosed() {
        let mut buf = vec![0u8; 512];
        buf[0] = 0xEB;
        buf[1] = 0x52;
        buf[2] = 0x90;
        buf[3..11].copy_from_slice(b"NTFS    ");
        let notes = diagnose_probe(&buf);
        assert!(notes.iter().any(|n| n.contains("NTFS")), "{notes:?}");
    }

    #[test]
    fn gpt_protective_mbr_is_diagnosed() {
        let mut buf = vec![0u8; 512];
        buf[0x1BE + 4] = MBR_TYPE_GPT_PROTECTIVE;
        buf[0x1BE + 8..0x1BE + 12].copy_from_slice(&1u32.to_le_bytes());
        buf[0x1BE + 12..0x1BE + 16].copy_from_slice(&100u32.to_le_bytes());
        buf[0x1FE] = 0x55;
        buf[0x1FF] = 0xAA;
        let notes = diagnose_probe(&buf);
        assert!(notes.iter().any(|n| n.contains("GPT")), "{notes:?}");
    }
}
