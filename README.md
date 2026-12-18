# davefs

Read-only userspace **library** (`davefs`) and **CLI** (`dave`) for
**Echostar / Dish DaveSystemDisk** (E\*FS) partitions.

Open a raw partition file, a whole-disk image, or (explicitly) a read-only
device; parse the Dave headers; list inner substores; hexdump bytes; and
**carve MPEG PES / program-stream / transport-stream runs** to ordinary files.

This is a forensic / research tool for disks the **owner already removed**
from a **decommissioned DVR**. It does not write the source image.

**Using it to recover recordings?** Start with **[docs/carving.md](docs/carving.md)**
(safety, `ddrescue`, Windows “format this disk” warning, carve + `ffprobe` / VLC).

## Safety

Work on a **read-only raw disk image** (for example `ddrescue` → `dvr.img` /
`dvr.dd`). Do not treat the USB-attached original as scratch space.

- **Read-only I/O on the source.** Images and devices are opened with write
  disabled. There is no format, repair, or inject command. Carve output goes
  to a **different** directory you pass with `--out-dir`.
- **Block devices are refused by default.** Pass `--allow-device` to read
  `/dev/sdX` or `\\.\PhysicalDriveN` (still read-only). Prefer an image.
- **Not a Windows kernel driver.** Nothing here mounts E\*FS, installs a
  filesystem filter, or runs in kernel mode. Windows will not “see” the DVR
  as a volume — and **must not** initialize it as NTFS/exFAT.
- **Not for a live set-top box.** Do not write a disk the STB will boot or
  record onto. Do not flash firmware, dump a running box, or poke the boot
  chain.

If Windows says the disk needs to be formatted or initialized: **Cancel.**
That is the usual way a DVR drive is destroyed. Details in
[docs/carving.md](docs/carving.md).

## What this is (and is not)

ViP-class Dish / Echostar DVRs (forum notes for **622 / 722**, and the same
family on later HD boxes) put Linux on some partitions and a proprietary
object store on one large **0x83** partition. People nicknamed that store
**Dave’s filesystem** after the on-disk strings `DaveSystemDisk` and
`Long Live Dave!`. Forum lore: E\*FS holds **Misc / VOD / Recordings**, which
maps to the inner names `EFSMisc` / `ES_RESERVED` / `AV_REQ_HD`.

| Supported as input | Notes |
| --- | --- |
| Dave **partition** dump (file starts with `Echostar Technologies Corp.` + `DaveSystemDisk`) | `kind: dave-partition` |
| **Whole-disk** raw image with classic **MBR** | Auto-detects a Linux `0x83` slot whose start is a Dave superblock |
| Raw `.img` / `.dd` / `ddrescue` images | Same as the two rows above; this is the recommended workflow |
| `/dev/sdX` or `\\.\PhysicalDriveN` | Read-only, and only with `--allow-device` |
| Explicit `--partition-offset` | When auto-detect cannot find Dave (GPT, odd alignment, truncated dump) |

**Not supported (yet or by design):**

- Walking allocation tables / listing recordings by DVR title (object index
  is a research TODO). `dave carve` is naive MPEG carving, not a catalog export.
- GPT partition-table auto-detect (protective MBR type `0xEE` is diagnosed;
  pass `--partition-offset`).
- Decrypting Dish CA / box-bound streams.
- Mounting E\*FS on Windows or Linux.
- Writing anything back onto the DVR.

## Build and run

Rust 1.70+ (tested on 1.83). No extra system libraries.

### Linux

```bash
# toolchain: https://rustup.rs
sudo apt install build-essential pkg-config   # Debian/Ubuntu, if rustc is missing a linker
git clone https://github.com/julerobb1/davefs.git
cd davefs
cargo test
cargo build --release
./target/release/dave --help
```

### Windows

```powershell
# toolchain: https://rustup.rs  (MSVC or GNU toolchain)
git clone https://github.com/julerobb1/davefs.git
cd davefs
cargo test
cargo build --release
.\target\release\dave.exe --help
```

Run the CLI from **cmd** or **PowerShell**. Raw `\\.\PhysicalDriveN` access
needs an elevated prompt **and** `--allow-device`. Imaging on Linux/WSL is
usually easier than fighting Disk Management.

### Try the synthetic fixture first

```bash
./target/release/dave fixture --out sample.dave
./target/release/dave info sample.dave
./target/release/dave substores sample.dave
./target/release/dave carve sample.dave --dry-run --min-size 16
```

This is **not** a DVR dump. It embeds the real magic bytes so you can confirm
the binary runs before you touch a 460 GiB image.

## CLI overview

Offsets accept decimal, `0x` hex, and `K` / `KiB` / `M` / `MiB` / `G` / `GiB`.

Global flags: `--allow-device`, `--quiet`, `--progress`.

| Command | Purpose |
| --- | --- |
| `dave info <path>` | Superblock: vendor, magic, sector count at +0x48, declared vs readable size |
| `dave partitions <path>` | MBR slots and which one (if any) starts with Dave — even when `info` fails |
| `dave substores <path>` | Inner stores via ViP hints + a `Long Live Dave!` scan |
| `dave substores <path> --scan` | Scan the whole readable partition (slow on a 460 GiB dump) |
| `dave hexdump <path> --offset N` | Hex+ASCII from an **absolute file** offset (default 256 bytes) |
| `dave hexdump <path> --relative --offset N` | Same, but `N` is from the **Dave partition** start |
| `dave carve <path> --dry-run` | List MPEG PES/PS/TS runs; writes nothing |
| `dave carve <path> --out-dir DIR` | Copy those runs to `DIR` (never onto the source) |
| `dave fixture --out sample.dave` | Tiny synthetic image for practicing the CLI |

`hexdump --offset` without `--relative` is from the start of the file,
matching a hex editor. `info` / `substores` / `carve --from` offsets are from
the **Dave partition** start. On a whole-disk image those differ by the MBR
gap; `--relative` exists so you do not add the partition offset twice.

### Concrete examples

```bash
# Inspect
./target/release/dave info /path/to/dvr.img
./target/release/dave partitions /path/to/dvr.img
./target/release/dave substores /path/to/dvr.img

# Whole-disk dump: override auto-detect if needed
./target/release/dave info disk.img --partition-offset 64M

# Peek at AV_REQ_HD on the reference ViP layout (64 MiB into the Dave partition)
./target/release/dave hexdump disk.img --relative --offset 64M --length 256

# Carve (see docs/carving.md)
./target/release/dave carve dvr.img --dry-run
./target/release/dave carve dvr.img --from 64M --length 4G --out-dir recovered/
./target/release/dave carve dvr.img --scan --out-dir recovered/

# Verify
ffprobe recovered/*.ts recovered/*.pes recovered/*.mpg
vlc recovered/0000-….pes
```

Default `substores` / `carve` behaviour on a large dump:

1. Probe the three ViP hint offsets (if they fall inside the file).
2. Scan the whole image if it is ≤ 16 MiB (covers the synthetic fixture).
3. Otherwise scan only the first **128 MiB** unless you pass `--scan`.

Progress for those long scans prints on stderr when stderr is a TTY
(`--progress` to force, `--quiet` to hide).

## Troubleshooting (short)

| Symptom | What to try |
| --- | --- |
| Permission denied | Image with `sudo ddrescue`, run `dave` on the `.img` as your user. Linux raw disks: `disk` group or sudo. Windows PhysicalDrive: elevated prompt. |
| `refusing to open block device … without --allow-device` | Good — image the drive, or pass `--allow-device` if you mean it. |
| `not a DaveSystemDisk image` | `dave partitions`; `--partition-offset`; check you did not open an NTFS/exFAT volume Windows just created. |
| GPT / type `0xEE` | Auto-detect is classic MBR `0x83` only. Supply `--partition-offset`. |
| Empty `substores` on a real dump | `--scan`; confirm partition offset; distant stores sit at hundreds of GiB. |
| Carve finds nothing | `--kind ts`, lower `--min-size`, `--from` at `AV_REQ_HD`, hexdump for `00 00 01 E0` vs encrypted payload. |
| VLC mosaic / green | Likely Dish CA. This repo will not decrypt it. |
| Hexdump “wrong” magic | `--relative` vs file-absolute offset; MPEG `00 00 01 E0` is a byte string, Dave u32s are little-endian; 512-byte sectors. |

Longer forms, `ddrescue` command lines, and `ffprobe` notes:
[docs/carving.md](docs/carving.md).

## On-disk layout (observed)

Reference: one **ViP-class Hitachi** drive. Values below are from that image
plus 622/722 forum notes. Anything marked **hypothesis** is unverified.

### Outer disk

Classic **MBR**. Partition type **0x83** (Linux). One large 0x83 partition is
Dave; other 0x83 slots may be ext (data / `MISC_HD`) plus swap. This tool
does not mount ext.

### Dave partition superblock (offset 0 of the Dave partition)

```
+0x00  ASCII  "Echostar Technologies Corp.\0"
+0x1C  ASCII  "DaveSystemDisk\0"
+0x2B  unknown (padding / fields not decoded)
+0x48  u32le  partition size in 512-byte sectors
             observed 966866850  ≈  461.04 GiB  (966866850 × 512)
```

The two C-strings and the +0x48 sector count are treated as **high confidence**
on this family. Everything between `DaveSystemDisk\0` and +0x48, and
everything after +0x4C, is still unknown.

### Inner substores

Each store begins with:

```
+0x00  ASCII  "Long Live Dave!\0"
+0x10  ASCII  name C-string  (AV_REQ_HD / ES_RESERVED / EFSMisc / …)
then   numeric fields, layout unknown
```

Published locations on the **reference ViP Hitachi** drive, measured from the
Dave partition start:

| Name | Offset | Role (622/722 lore) | Notes |
| --- | --- | --- | --- |
| `AV_REQ_HD` | +64 MiB | Recordings | MPEG PES start code `00 00 01 E0` seen after the header on the reference drive |
| `ES_RESERVED` | +307264 MiB | VOD | |
| `EFSMisc` | +471104 MiB | Misc | May relate to ext `MISC_HD` / `catalog.cat` |

**Hypothesis:** a little-endian `u32` of `0x2000` (8192) appears in the
`AV_REQ_HD` header and *may* be a block size. The parser reports it as
`block_size_candidate` when present. Do not build an allocator on this yet.

### Synthetic fixture

Tests embed the **real magic bytes** and the **reference sector count**, not
a 460 GiB dump. Substores sit at compact offsets (64 / 96 / 128 KiB) so
`cargo test` stays small. Generate the same image from Rust with
`davefs::fixture::write_partition_fixture`, or `dave fixture --out sample.dave`.

## Library

```rust
use davefs::{CarveOptions, DaveImage};

let mut img = DaveImage::open("partition.img", None)?;
let sb = img.superblock();
let stores = img.substores(false)?;
let hits = img.carve(&CarveOptions::default(), |_| {})?;
```

`DaveImage::open` takes an optional partition byte offset. `None` means
auto-detect (Dave at 0, or MBR 0x83). Raw devices need
`DaveImage::open_with(path, offset, true)`.

Carve copies are done with `DaveImage::copy_partition_range` into a caller
writer — never back into the image.

## Next research steps

Leave these as follow-on work. The CLI already prints that the index is not
decoded.

1. **Allocation / free maps** — dump the first few KiB after each
   `Long Live Dave!` header on a real image (`dave hexdump --relative --offset …`)
   and look for repeating `u32`/`u64` runs, bitmaps, or 8192-byte structure
   if the block-size hypothesis holds.
2. **Object index** — find the table that maps recording / object IDs to
   block runs inside `AV_REQ_HD`. Until that exists, PES start codes and
   `dave carve` are only hints that video lives in that store.
3. **ext `MISC_HD` / `catalog.cat`** — mount the Linux partitions read-only
   (`mount -o ro,noload`) and correlate catalog entries with Dave object IDs.
   Do not write those ext volumes either.
4. **MPEG extract from extents** — once extents are known, copy PES/TS out
   by object rather than by start-code run. Expect CA / box-bound encryption
   on some content; this repo will not try to break that.
5. **Cross-box survey** — confirm +0x48 and the three MiB offsets on 622,
   722, and later ViP / Hopper-class disks. Record differences instead of
   assuming the Hitachi layout is universal.

## TODOs in code

- Decode allocation tables.
- Decode the object index / listing.
- Link Dave objects to `catalog.cat`.
- Extract MPEG from decoded extents (carve is a start-code fallback).

## License

MIT. Use on images you are allowed to read.
