# Carving a Dish / Echostar DVR drive with `davefs`

This is the friend-facing walkthrough: take a decommissioned Dish / Echostar
hard drive (the large `DaveSystemDisk` / **E\*FS** partition), **image it
read-only**, inspect it with `dave`, carve MPEG byte runs, and check what
actually plays.

`dave` is a **userspace, read-only** tool. It does **not** mount E\*FS, does
**not** write the DVR disk, and does **not** decrypt Dish CA / box-bound
recordings. Work from a raw image so a slip in Windows Disk Management cannot
wipe the original.

## 0. What you should have

- The DVR drive **already removed** from the set-top box (ViP-class 622/722
  and later HD boxes are the family this layout was observed on).
- A second disk (or network share) with **more free space than the DVR** —
  a 500 GB DVR needs ~500 GB for a raw `.img` plus room for carved files.
- A Linux machine or Windows with Rust installed (see the README). Linux is
  the less painful place to image a raw disk.

If Windows pops **“You need to format the disk before you can use it”** or
**Initialize disk**: **Cancel / Don’t initialize.** That dialog is how people
destroy E\*FS.

## 1. Safety-first: image the drive, then put it aside

Never let the original DVR be the working copy. `dave` opens files
read-only, but:

- Windows will happily **initialize / format** an unrecognized USB disk.
- `dd`, `diskpart`, and a wrong `/dev/sdX` letter can still wipe a drive.
- A raw image (`.img` / `.dd`) is cheap to retry and can be copied.

### Identify the disk

**Linux**

```bash
lsblk -o NAME,SIZE,MODEL,TRAN,TYPE
# or
sudo fdisk -l
```

Confirm size/model. Dish ViP recordings partitions are often **hundreds of
GiB** of type `0x83` (Linux), not NTFS.

**Windows** (elevated PowerShell)

```powershell
Get-Disk | Format-Table Number, FriendlyName, Size, PartitionStyle, OperationalStatus
Get-PhysicalDisk | Format-Table DeviceId, FriendlyName, Size
```

Use the **PhysicalDrive number**, not a drive letter. If Windows assigned a
letter and wants to format it, take the disk **Offline** in Disk Management
after cancelling the format dialog, or image from Linux.

Optional extra caution:

```bash
# Linux: mark the block device read-only at the kernel (until reboot / re-plug)
sudo blockdev --setro /dev/sdX
sudo blockdev --rereadpt /dev/sdX
```

```text
Windows diskpart (elevated), after you know the disk number:
  diskpart
  list disk
  select disk N
  attributes disk set readonly
```

### Image with `ddrescue` (preferred)

`ddrescue` retries bad sectors and keeps a mapfile so you can resume.

**Linux**

```bash
sudo apt install gddrescue   # Debian/Ubuntu; or: dnf install ddrescue
sudo ddrescue -d -r3 /dev/sdX dvr.img dvr.map
```

- `-d` uses direct disk access.
- `-r3` retries bad areas three times.
- `dvr.map` lets you resume: run the **same** command again.

**Windows**

Use one of:

- `ddrescue` inside **WSL2** (attach the disk to WSL, or image from a Linux
  live USB — usually simpler).
- A forensic imager (FTK Imager, OSFClone, Guymager) writing **raw / dd**.
- Do **not** image to NTFS files on the DVR itself.

Raw `.img` and `.dd` are the same idea: a byte-for-byte copy, no filesystem
wrapper. `dave` also accepts a **partition dump** (the Dave partition only)
or a **whole-disk dump** (MBR + partitions).

When the image is done, **unplug the original DVR** and work only on `dvr.img`.

## 2. Build `dave`

Rust 1.70+ (CI/dev image used 1.83). No extra C libraries.

```bash
cargo test
cargo build --release
```

Binary:

- Linux: `./target/release/dave`
- Windows: `.\target\release\dave.exe`

Sanity-check without a DVR image:

```bash
./target/release/dave fixture --out sample.dave
./target/release/dave info sample.dave
./target/release/dave substores sample.dave
./target/release/dave carve sample.dave --dry-run --min-size 16
```

The fixture embeds real magics (`Echostar Technologies Corp.`,
`DaveSystemDisk`, `Long Live Dave!`) but is **not** playable video.

## 3. Inspect the image

```bash
# Superblock: vendor, DaveSystemDisk magic, sector count at +0x48
./target/release/dave info dvr.img

# MBR slots (works even when auto-detect fails)
./target/release/dave partitions dvr.img

# Inner stores: AV_REQ_HD (recordings), ES_RESERVED (VOD), EFSMisc
./target/release/dave substores dvr.img
./target/release/dave substores dvr.img --scan   # whole partition; slow
```

Whole-disk dumps: `dave` looks for a **0x83** partition whose first bytes are
the Dave superblock. Override:

```bash
./target/release/dave info dvr.img --partition-offset 64M
```

Offsets accept decimal, `0x` hex, and `K`/`KiB`/`M`/`MiB`/`G`/`GiB`.

**hexdump** is **file-absolute** unless you pass `--relative` (then it is
from the Dave partition start — same coordinate system as `substores` /
`carve`):

```bash
./target/release/dave hexdump dvr.img --offset 0 --length 256
./target/release/dave hexdump dvr.img --relative --offset 64M --length 128
```

On the reference ViP Hitachi layout, recordings live in `AV_REQ_HD` at
**+64 MiB** from the Dave partition start. A clear-stream hint is MPEG PES
`00 00 01 E0` just after that header.

### Raw device (discouraged)

```bash
# Linux — still read-only, but the original disk is one bad command away
sudo ./target/release/dave info /dev/sdX --allow-device

# Windows (elevated)
.\target\release\dave.exe info \\.\PhysicalDrive2 --allow-device
```

Without `--allow-device`, `dave` **refuses** block devices and tells you to
image first.

## 4. Carve media

The object index / allocation tables are **not decoded yet**. `dave carve`
is a **forensic carver**: it copies contiguous MPEG PES, program-stream
(`00 00 01 BA`), or 188-byte transport-stream (`0x47`) runs. That is good
enough to recover playable chunks when start codes are still in the clear;
it is **not** “export this recording as the DVR named it.”

```bash
# See hits without writing files (default scan = first 128 MiB of the partition)
./target/release/dave carve dvr.img --dry-run

# Extract into a directory on another disk (never the DVR)
./target/release/dave carve dvr.img --out-dir recovered/

# Target the recordings store (reference layout) for 4 GiB
./target/release/dave carve dvr.img --from 64M --length 4G --out-dir recovered/

# Whole partition (hours on ~460 GiB; progress prints on a TTY)
./target/release/dave carve dvr.img --scan --out-dir recovered/
```

Useful knobs:

| Flag | Meaning |
| --- | --- |
| `--kind pes` / `--kind ts` / `--kind mpg` | Restrict detection |
| `--min-size 1M` | Ignore tiny noise hits (default 64 KiB) |
| `--max-gap 1M` | PES/PS: close a run after this much silence |
| `--quiet` / `--progress` | stderr progress bar |

Files look like `0000-pes-0x4000000-12345678.pes` (kind, partition offset,
length). `--dry-run` is the same table with no files created.

## 5. Verify recovered streams

```bash
# Container / codec probe (does not need a GUI)
ffprobe -hide_banner recovered/*.pes recovered/*.ts recovered/*.mpg

# Play (or at least see whether it syncs)
vlc recovered/0000-pes-….pes
# PES without a program stream pack often needs:
vlc --demux=ps recovered/0000-pes-….pes
```

Interpretation:

| What you see | Likely meaning |
| --- | --- |
| `ffprobe` shows mpeg2video / ac3 / mp2 and VLC plays | Clear stream; keep the file |
| `ffprobe` shows a codec but VLC is mosaic / green / frozen | **CA / box-bound encryption**. `dave` will not decrypt it |
| `ffprobe` “Invalid data” on `.pes` | Try `--demux=ps`, rename to `.mpg`, or re-carve `--kind ts` |
| No hits at all in `AV_REQ_HD` | Encrypted payload, unknown container, or wrong `--from` / partition offset |

Spot-check a header yourself:

```bash
./target/release/dave hexdump dvr.img --relative --offset 64M --length 256
# Expect “Long Live Dave!” then “AV_REQ_HD”
# A few bytes later, `00 00 01 E0` is a clear PES video start code
```

## 6. Troubleshooting

**Permission denied**

- Linux: raw disks are often `root:disk`. Either `sudo ddrescue` then run
  `dave` on the `.img` as your user, or `sudo usermod -aG disk $USER` and
  re-login. `sudo dave … --allow-device` also works; the image path is safer.
- Windows: `\\.\PhysicalDriveN` needs an **elevated** prompt.

**`not a DaveSystemDisk image`**

- Whole-disk vs partition dump: run `dave partitions`. If a 0x83 slot is
  Dave, `dave info` should auto-detect; otherwise pass `--partition-offset`.
- GPT protective MBR (type `0xEE`): auto-detect does not walk GPT. Use
  `fdisk` / testdisk for the start LBA, then `--partition-offset $((LBA*512))`.
- NTFS / exFAT OEM ID or MBR type `0x07`: Windows may already have
  initialized the disk. Stop. Use an earlier image if you have one.

**Endianness and sectors**

- Dave numeric fields observed so far are **little-endian** (the u32 sector
  count at superblock `+0x48` is `u32le`). `dave info` prints that value in
  decimal and hex.
- MPEG start codes (`00 00 01 E0`) are a **byte sequence**, not a little-
  endian integer. Seeing `E0 01 00 00` in a 32-bit hex-editor “dword” view
  usually means the viewer swapped endianness — the bytes on disk are still
  `00 00 01 E0`.
- MBR LBA math uses **512-byte** sectors (including 512e Advanced Format).
  4Kn-only disks need an explicit `--partition-offset`.

**`--scan` is slow / seems stuck**

- Default scans are **128 MiB** plus the three ViP hint probes so a 460 GiB
  dump does not get read by accident. `--scan` really does walk the whole
  readable partition; leave `--progress` on (default on a TTY).
- `ES_RESERVED` / `EFSMisc` on the reference drive sit at **hundreds of
  GiB**. They will not appear unless the image is that large and you
  `--scan` or the hint probe hits (hints are always tried, even without
  `--scan`, if the offset falls inside the file).

**Carved files are huge or overlap**

- Raise `--min-size`, set `--from`/`--length` around `AV_REQ_HD`, or use
  `--kind ts` vs `--kind pes`. Auto mode prefers TS when a PES run sits
  inside it (PES is often TS payload).

**I need named recordings (`catalog.cat`)**

- Not implemented. ViP disks also have Linux ext partitions; you can
  `mount -o ro,noload` those **from the image** and look at `MISC_HD` /
  `catalog.cat`. Do not mount the original DVR read-write. Linking catalog
  IDs to Dave extents is still research.

## 7. What this will not do

- Decrypt Dish conditional access / box-paired recordings.
- Write, repair, or “initialize” E\*FS.
- Act as a Windows filesystem driver or mount the DVR in Explorer.
- Guarantee every carved `.pes`/`.ts` is a complete, seekable movie.

If something plays in VLC, copy it off and keep the raw image until you are
sure you are done.
