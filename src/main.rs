use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use davefs::{
    create_new_file, diagnose_probe, hexdump, human_bytes, parse_bytes, path_looks_like_raw_device,
    read_lead_sector, CarveOptions, DaveImage, ImageKind, Mbr, ScanProgress, StreamKind,
    Superblock, LARGE_IMAGE_PREFIX_SCAN, SECTOR_SIZE,
};

const AFTER_HELP: &str = "\
Examples:
  dave fixture --out sample.dave
  dave info sample.dave
  dave substores sample.dave
  dave partitions disk.img
  dave hexdump disk.img --offset 0 --length 256
  dave hexdump disk.img --relative --offset 64M --length 128
  dave carve disk.img --dry-run
  dave carve disk.img --scan --out-dir recovered/

Safety:
  Work from a ddrescue / raw .img / .dd copy. This CLI never writes the
  source, but Windows Disk Management can still destroy a USB-attached DVR
  if you click Initialize / Format. Raw devices require --allow-device
  (still opened read-only). Full walkthrough: docs/carving.md
";

#[derive(Parser, Debug)]
#[command(
    name = "dave",
    version,
    about = "Read-only CLI for Echostar/Dish DaveSystemDisk (E*FS) images",
    long_about = "Userspace, read-only parser and MPEG carver for DaveSystemDisk \
partitions dumped from a decommissioned Dish / Echostar DVR.\n\n\
This is not a kernel driver, not a mountable filesystem, and must not be used \
to write anything a live set-top box would execute. Prefer a raw disk image \
over the original drive.",
    after_help = AFTER_HELP,
    propagate_version = true
)]
struct Cli {
    /// Allow opening a raw disk device (still read-only). Prefer a .img copy.
    #[arg(long, global = true)]
    allow_device: bool,

    /// Suppress scan/carve progress on stderr
    #[arg(short, long, global = true)]
    quiet: bool,

    /// Force scan/carve progress on stderr even when it is not a TTY
    #[arg(long, global = true)]
    progress: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Print the Dave superblock and how the partition was located
    Info {
        /// Partition image, whole-disk image, or (with --allow-device) raw disk
        path: PathBuf,
        /// Byte offset of the Dave partition inside the file (decimal, 0x…, or K/M/G)
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES")]
        partition_offset: Option<u64>,
    },
    /// List inner substores (`Long Live Dave!` + name)
    Substores {
        path: PathBuf,
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES")]
        partition_offset: Option<u64>,
        /// Scan the entire readable partition instead of hints + first 128 MiB
        #[arg(long)]
        scan: bool,
    },
    /// List MBR partitions (works even when Dave auto-detect fails)
    Partitions { path: PathBuf },
    /// Hex + ASCII dump
    Hexdump {
        path: PathBuf,
        /// Byte offset (file-absolute unless --relative)
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES")]
        offset: u64,
        /// Bytes to read (default 256)
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES", default_value = "256")]
        length: u64,
        /// Treat --offset as relative to the Dave partition start (auto-detect)
        #[arg(long)]
        relative: bool,
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES")]
        partition_offset: Option<u64>,
    },
    /// Carve MPEG PES/PS/TS byte runs out of the image (never writes the source)
    Carve {
        path: PathBuf,
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES")]
        partition_offset: Option<u64>,
        /// Directory for recovered files (created if needed)
        #[arg(long)]
        out_dir: Option<PathBuf>,
        /// List hits only; do not create files
        #[arg(long)]
        dry_run: bool,
        /// Scan the entire readable partition (slow on a ~460 GiB dump)
        #[arg(long)]
        scan: bool,
        /// Partition-relative start offset (default 0)
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES")]
        from: Option<u64>,
        /// Bytes to scan from --from (default 128 MiB, or whole partition with --scan)
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES")]
        length: Option<u64>,
        /// Restrict to pes, mpg/ps, or ts (default: auto)
        #[arg(long, value_name = "KIND")]
        kind: Option<String>,
        /// Drop regions smaller than this (default 64KiB)
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES")]
        min_size: Option<u64>,
        /// PES/PS: end a run after this many bytes without a start code (default 1MiB)
        #[arg(long, value_parser = clap_bytes, value_name = "BYTES")]
        max_gap: Option<u64>,
    },
    /// Write a tiny synthetic Dave image for trying the CLI (not a real DVR dump)
    Fixture {
        /// Output path (.dave / .img)
        #[arg(long)]
        out: PathBuf,
        /// Whole-disk fixture: MBR + Dave partition at LBA 8
        #[arg(long)]
        whole_disk: bool,
        /// Overwrite an existing file
        #[arg(long)]
        force: bool,
    },
}

fn clap_bytes(s: &str) -> Result<u64, String> {
    parse_bytes(s).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dave: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> davefs::Result<()> {
    let progress = want_progress(cli.quiet, cli.progress);
    match cli.command {
        Command::Info {
            path,
            partition_offset,
        } => cmd_info(&path, partition_offset, cli.allow_device),
        Command::Substores {
            path,
            partition_offset,
            scan,
        } => cmd_substores(&path, partition_offset, scan, cli.allow_device, progress),
        Command::Partitions { path } => cmd_partitions(&path, cli.allow_device),
        Command::Hexdump {
            path,
            offset,
            length,
            relative,
            partition_offset,
        } => cmd_hexdump(
            &path,
            offset,
            length,
            relative,
            partition_offset,
            cli.allow_device,
        ),
        Command::Carve {
            path,
            partition_offset,
            out_dir,
            dry_run,
            scan,
            from,
            length,
            kind,
            min_size,
            max_gap,
        } => cmd_carve(CarveCmd {
            path,
            partition_offset,
            out_dir,
            dry_run,
            scan,
            from: from.unwrap_or(0),
            length,
            kind,
            min_size,
            max_gap,
            allow_device: cli.allow_device,
            progress,
        }),
        Command::Fixture {
            out,
            whole_disk,
            force,
        } => cmd_fixture(&out, whole_disk, force),
    }
}

fn want_progress(quiet: bool, force: bool) -> bool {
    if quiet {
        false
    } else if force {
        true
    } else {
        std::io::stderr().is_terminal()
    }
}

fn open_image(
    path: &Path,
    partition_offset: Option<u64>,
    allow_device: bool,
) -> davefs::Result<DaveImage> {
    DaveImage::open_with(path, partition_offset, allow_device)
}

fn cmd_info(path: &Path, partition_offset: Option<u64>, allow_device: bool) -> davefs::Result<()> {
    let img = open_image(path, partition_offset, allow_device)?;
    let sb = img.superblock();
    let declared = sb.declared_size_bytes();
    let readable = img.readable_partition_len();

    println!("source:              {}", img.path().display());
    println!("kind:                {}", kind_label(img.kind()));
    println!(
        "partition_offset:    {} ({:#x}, {})",
        img.partition_offset(),
        img.partition_offset(),
        human_bytes(img.partition_offset())
    );
    println!(
        "file_size:           {} ({})",
        img.file_len(),
        human_bytes(img.file_len())
    );
    println!();
    println!("Dave superblock");
    println!("  vendor:            {}", sb.vendor);
    println!("  magic:             {}", sb.magic);
    println!(
        "  sector_count @ +{:#x}: {} (0x{:08x} little-endian, {}-byte sectors)",
        davefs::SUPERBLOCK_SECTOR_COUNT_OFFSET,
        sb.sector_count,
        sb.sector_count,
        SECTOR_SIZE
    );
    println!(
        "  declared_size:     {} ({})",
        declared,
        human_bytes(declared)
    );
    println!(
        "  readable_in_file:  {} ({})",
        readable,
        human_bytes(readable)
    );
    if readable < declared {
        println!(
            "  note:              image is shorter than the declared partition size \
             (truncated dump or synthetic fixture). Distant substores will not be visible."
        );
    }
    println!();
    println!("safety:              read-only open; this tool never writes the source image.");
    if path_looks_like_raw_device(path) {
        println!(
            "warning:             source looks like a raw device. Prefer a ddrescue .img copy."
        );
    }
    println!("next:                dave substores <path>   then   dave carve <path> --dry-run");
    Ok(())
}

fn cmd_substores(
    path: &Path,
    partition_offset: Option<u64>,
    scan: bool,
    allow_device: bool,
    show_progress: bool,
) -> davefs::Result<()> {
    let mut img = open_image(path, partition_offset, allow_device)?;
    let readable = img.readable_partition_len();
    let scan_span = if scan || readable <= davefs::SMALL_IMAGE_FULL_SCAN {
        readable
    } else {
        LARGE_IMAGE_PREFIX_SCAN.min(readable)
    };

    if scan {
        println!(
            "scan:              entire readable partition ({})",
            human_bytes(readable)
        );
    } else {
        println!(
            "scan:              ViP hint offsets + first {} (pass --scan for the whole partition)",
            human_bytes(scan_span)
        );
    }

    let mut bar = ProgressBar::new("substores", show_progress);
    let stores = img.substores_with_progress(scan, |p| bar.update(p))?;
    bar.finish();

    println!("source:           {}", img.path().display());
    println!(
        "partition_offset: {} ({:#x})",
        img.partition_offset(),
        img.partition_offset()
    );
    if stores.is_empty() {
        println!();
        println!(
            "no substores found (magic `Long Live Dave!`).\n\
             Try:\n\
               - `dave substores <path> --scan` on a full dump (slow)\n\
               - `dave partitions <path>` then `--partition-offset`\n\
               - confirm the image is little-endian 512-byte sectors, not a Windows-formatted NTFS volume"
        );
        return Ok(());
    }

    println!("substores:        {}", stores.len());
    println!();
    println!(
        "{:<4} {:<18} {:<14} {:<12} notes",
        "#", "offset", "name", "role"
    );
    for (i, ss) in stores.iter().enumerate() {
        let mut notes = Vec::new();
        if let (Some(v), Some(at)) = (ss.block_size_candidate, ss.block_size_candidate_at) {
            notes.push(format!(
                "block_size_candidate={v} (0x{v:x}) at header+{at:#x} [hypothesis]"
            ));
        }
        if ss.mpeg_pes_e0_after_header {
            notes.push(
                "MPEG PES 0xE0 after header (clear start codes; may still be CA-scrambled later)"
                    .into(),
            );
        }
        if let Some(n) = &ss.note {
            notes.push(n.clone());
        }
        println!(
            "{:<4} {:#018x} {:<14} {:<12} {}",
            i,
            ss.offset,
            ss.name,
            ss.role.as_str(),
            notes.join("; ")
        );
    }
    println!();
    println!(
        "offsets are relative to the Dave partition start. \
         Allocation tables / object index: not decoded (TODO). \
         Use `dave carve --from <offset> --dry-run` to hunt MPEG in a store."
    );
    Ok(())
}

fn cmd_partitions(path: &Path, allow_device: bool) -> davefs::Result<()> {
    let (file_len, probe) = read_lead_sector(path, allow_device)?;
    println!("source:    {}", path.display());
    println!("file_size: {} ({})", file_len, human_bytes(file_len));

    if Superblock::looks_like(&probe) {
        println!("kind:      Dave partition image (superblock at byte 0; no MBR to list)");
        println!("next:      dave info {}", path.display());
        return Ok(());
    }

    let Some(mbr) = Mbr::parse(&probe) else {
        println!("kind:      not an MBR disk (missing 55 AA signature at end of sector 0)");
        if let Some(note) = diagnose_probe(&probe).into_iter().next() {
            println!("note:      {note}");
        }
        println!(
            "hint:      If this is a Dave *partition* dump, `dave info` should work. \
             If it is GPT, pass --partition-offset from fdisk/testdisk."
        );
        return Ok(());
    };

    println!("kind:      MBR (four primary slots)");
    println!();
    println!(
        "{:<4} {:<8} {:<18} {:<14} {:<14} dave?",
        "#", "type", "label", "start", "size"
    );

    let mut any_dave = false;
    for p in &mbr.partitions {
        let start = p.start_bytes();
        let mut looks = false;
        if start < file_len && DaveImage::open_with(path, Some(start), allow_device).is_ok() {
            looks = true;
            any_dave = true;
        }
        let dave = if looks {
            "yes — DaveSystemDisk"
        } else {
            "no"
        };
        println!(
            "{:<4} {:<8} {:<18} {:<14} {:<14} {}",
            p.index,
            format!("{:#04x}", p.partition_type),
            p.type_label(),
            format!("{:#x}", start),
            human_bytes(p.size_bytes()),
            dave
        );
    }

    if mbr.partitions.is_empty() {
        println!("(no non-empty partition slots)");
    }
    println!();
    if any_dave {
        println!(
            "next: `dave info <path>` (auto-detect) or `--partition-offset` from the start column."
        );
    } else {
        println!(
            "no slot started with DaveSystemDisk. If Windows initialized the disk, see docs/carving.md. \
             Otherwise try testdisk / a hex editor for `Echostar Technologies Corp.`"
        );
    }
    for note in diagnose_probe(&probe) {
        println!("note: {note}");
    }
    Ok(())
}

fn cmd_hexdump(
    path: &Path,
    offset: u64,
    length: u64,
    relative: bool,
    partition_offset: Option<u64>,
    allow_device: bool,
) -> davefs::Result<()> {
    if length == 0 {
        return Ok(());
    }

    let (file_offset, note) = if relative || partition_offset.is_some() {
        let img = open_image(path, partition_offset, allow_device)?;
        let abs = img.abs_offset(offset)?;
        (
            abs,
            format!(
                "relative offset {} ({:#x}) + partition_offset {} = file offset {} ({:#x})",
                offset,
                offset,
                img.partition_offset(),
                abs,
                abs
            ),
        )
    } else {
        (
            offset,
            format!(
                "absolute file offset {} ({:#x}); pass --relative to measure from the Dave partition",
                offset, offset
            ),
        )
    };

    let mut file = davefs::open_read_only(path, allow_device)?;
    let file_len = file
        .metadata()
        .map_err(|e| davefs::Error::io(Some(path.to_path_buf()), e))?
        .len();
    if file_offset >= file_len {
        return Err(davefs::Error::OffsetOutOfRange {
            offset: file_offset,
            length: file_len,
        });
    }
    let want = (length as usize).min((file_len - file_offset) as usize);
    let mut buf = vec![0u8; want];
    use std::io::{Read, Seek};
    file.seek(std::io::SeekFrom::Start(file_offset))?;
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    eprintln!("dave hexdump: {note}");
    print!("{}", hexdump(&buf, file_offset));
    Ok(())
}

struct CarveCmd {
    path: PathBuf,
    partition_offset: Option<u64>,
    out_dir: Option<PathBuf>,
    dry_run: bool,
    scan: bool,
    from: u64,
    length: Option<u64>,
    kind: Option<String>,
    min_size: Option<u64>,
    max_gap: Option<u64>,
    allow_device: bool,
    progress: bool,
}

fn cmd_carve(c: CarveCmd) -> davefs::Result<()> {
    if !c.dry_run && c.out_dir.is_none() {
        return Err(davefs::Error::parse(
            "carve needs --dry-run (list hits) or --out-dir DIR (extract to files). \
             The source image is never written.",
        ));
    }
    if let Some(dir) = &c.out_dir {
        if path_looks_like_raw_device(dir) {
            return Err(davefs::Error::parse(format!(
                "refusing --out-dir {} (looks like a raw device)",
                dir.display()
            )));
        }
    }

    let kind = match c.kind {
        Some(s) => Some(StreamKind::parse_cli(&s).map_err(davefs::Error::parse)?),
        None => None,
    };

    let mut img = open_image(&c.path, c.partition_offset, c.allow_device)?;
    let opts = CarveOptions {
        from: c.from,
        length: c.length,
        full_scan: c.scan,
        min_size: c.min_size.unwrap_or(davefs::DEFAULT_MIN_SIZE),
        max_gap: c.max_gap.unwrap_or(davefs::DEFAULT_MAX_GAP),
        min_ts_packets: 16,
        kind,
    };

    let readable = img.readable_partition_len();
    let default_len = if opts.full_scan {
        readable.saturating_sub(opts.from)
    } else {
        LARGE_IMAGE_PREFIX_SCAN.min(readable.saturating_sub(opts.from))
    };
    let span = opts.length.unwrap_or(default_len);

    println!("source:            {}", img.path().display());
    println!(
        "partition_offset:  {} ({:#x})",
        img.partition_offset(),
        img.partition_offset()
    );
    println!(
        "scan_range:        partition +{} for {} ({})",
        opts.from,
        span,
        human_bytes(span)
    );
    println!(
        "kind:              {}",
        kind.map(|k| k.as_str())
            .unwrap_or("auto (ts preferred on overlap)")
    );
    println!("min_size:          {}", human_bytes(opts.min_size));
    if !opts.full_scan && c.length.is_none() {
        println!(
            "note:              default scan is first {}. Pass --scan for the whole partition \
             (hours on a ~460 GiB dump) or --from/--length to target AV_REQ_HD.",
            human_bytes(LARGE_IMAGE_PREFIX_SCAN)
        );
    }
    println!();

    let mut bar = ProgressBar::new("carve-scan", c.progress);
    let hits = img.carve(&opts, |p| bar.update(p))?;
    bar.finish();

    if hits.is_empty() {
        println!(
            "no MPEG PES/PS/TS runs above min_size.\n\
             Try --scan, a lower --min-size, --kind ts (encrypted Dish recordings often keep TS sync), \
             or `dave hexdump --relative --offset <AV_REQ_HD>` to see whether start codes are present.\n\
             Encrypted/CA content will not become playable; this tool does not decrypt."
        );
        return Ok(());
    }

    if let Some(dir) = &c.out_dir {
        if !c.dry_run {
            std::fs::create_dir_all(dir).map_err(|e| davefs::Error::io(Some(dir.clone()), e))?;
        }
    }

    println!(
        "{:<4} {:<6} {:<18} {:<14} output",
        "#", "kind", "offset", "length"
    );

    for (i, hit) in hits.iter().enumerate() {
        let name = format!(
            "{:04}-{kind}-{offset:#x}-{len}.{ext}",
            i,
            kind = hit.kind.as_str(),
            offset = hit.offset,
            len = hit.length,
            ext = hit.kind.extension()
        );
        let dest = c.out_dir.as_ref().map(|d| d.join(&name));
        let shown = if c.dry_run {
            format!("(dry-run) {name}")
        } else if let Some(p) = &dest {
            p.display().to_string()
        } else {
            name.clone()
        };

        println!(
            "{:<4} {:<6} {:#018x} {:<14} {}",
            i,
            hit.kind.as_str(),
            hit.offset,
            human_bytes(hit.length),
            shown
        );
        println!("      {}", hit.note);
        let _ = std::io::stdout().flush();

        if !c.dry_run {
            if let Some(path) = dest {
                let mut out = create_new_file(&path, false)?;
                let mut bar = ProgressBar::new(&name, c.progress);
                let copied =
                    img.copy_partition_range(hit.offset, hit.length, &mut out, |p| bar.update(p))?;
                bar.finish();
                out.flush()?;
                if copied != hit.length {
                    eprintln!(
                        "dave: wrote {} of {} for {}",
                        human_bytes(copied),
                        human_bytes(hit.length),
                        path.display()
                    );
                }
            }
        }
    }

    println!();
    println!(
        "offsets are relative to the Dave partition start. \
         Verify with:  ffprobe <file>   and/or   vlc <file>\n\
         If ffprobe sees a codec but VLC is mosaic/green, the stream is likely Dish CA-encrypted. \
         dave will not decrypt it."
    );
    Ok(())
}

fn cmd_fixture(out: &Path, whole_disk: bool, force: bool) -> davefs::Result<()> {
    if path_looks_like_raw_device(out) {
        return Err(davefs::Error::parse(format!(
            "refusing to write fixture to {} (looks like a raw device)",
            out.display()
        )));
    }
    let mut file = create_new_file(out, force)?;
    let len = if whole_disk {
        davefs::fixture::write_whole_disk_fixture(&mut file)?
    } else {
        davefs::fixture::write_partition_fixture(&mut file)?
    };
    println!(
        "wrote {} ({}) {}",
        out.display(),
        human_bytes(len),
        if whole_disk {
            "whole-disk fixture (MBR + Dave)"
        } else {
            "partition fixture"
        }
    );
    println!("try:  dave info {}", out.display());
    println!("      dave substores {}", out.display());
    println!("      dave carve {} --dry-run --min-size 16", out.display());
    Ok(())
}

fn kind_label(kind: ImageKind) -> &'static str {
    match kind {
        ImageKind::PartitionImage => "dave-partition",
        ImageKind::WholeDisk => "whole-disk (MBR)",
        ImageKind::ExplicitOffset => "explicit --partition-offset",
    }
}

struct ProgressBar {
    label: String,
    enabled: bool,
    last_pct: Option<u8>,
}

impl ProgressBar {
    fn new(label: &str, enabled: bool) -> Self {
        Self {
            label: label.to_string(),
            enabled,
            last_pct: None,
        }
    }

    fn update(&mut self, p: ScanProgress) {
        if !self.enabled || p.bytes_total == 0 {
            return;
        }
        let pct = ((p.bytes_done.saturating_mul(100)) / p.bytes_total).min(100) as u8;
        if self.last_pct == Some(pct) && pct != 100 {
            return;
        }
        self.last_pct = Some(pct);
        eprint!(
            "\r{label}: {done} / {total} ({pct}%)  hits={hits}   ",
            label = self.label,
            done = human_bytes(p.bytes_done),
            total = human_bytes(p.bytes_total),
            hits = p.hits
        );
        let _ = std::io::stderr().flush();
    }

    fn finish(&mut self) {
        if self.enabled && self.last_pct.is_some() {
            eprintln!();
        }
    }
}
