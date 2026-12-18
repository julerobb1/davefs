use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// Recoverable davefs errors. All source-image I/O is read-only; none of these
/// imply a write back to the DVR disk.
#[derive(Debug)]
pub enum Error {
    Io {
        path: Option<PathBuf>,
        source: io::Error,
        hint: Option<String>,
    },
    NotDave {
        reason: String,
    },
    OffsetOutOfRange {
        offset: u64,
        length: u64,
    },
    DeviceRefused {
        path: PathBuf,
    },
    Parse(String),
}

impl Error {
    pub fn io(path: impl Into<Option<PathBuf>>, source: io::Error) -> Self {
        let path = path.into();
        let hint = io_hint(path.as_deref(), &source);
        Self::Io { path, source, hint }
    }

    pub fn not_dave(reason: impl Into<String>) -> Self {
        Self::NotDave {
            reason: reason.into(),
        }
    }

    pub fn parse(msg: impl Into<String>) -> Self {
        Self::Parse(msg.into())
    }
}

fn io_hint(path: Option<&Path>, source: &io::Error) -> Option<String> {
    match source.kind() {
        io::ErrorKind::PermissionDenied => Some(permission_hint(path)),
        io::ErrorKind::NotFound => Some(
            "Check the path. On Windows, quote paths with spaces. \
             Raw disks are \\\\.\\PhysicalDriveN and need --allow-device plus an elevated prompt. \
             Prefer a ddrescue .img/.dd file."
                .into(),
        ),
        io::ErrorKind::IsADirectory => Some(
            "Path is a directory; pass a disk image file (.img/.dd) or a raw device node.".into(),
        ),
        io::ErrorKind::AlreadyExists => Some(
            "Output file already exists. Pass --force to overwrite a fixture, or pick a new --out-dir for carved files.".into(),
        ),
        _ => None,
    }
}

fn permission_hint(path: Option<&Path>) -> String {
    let target = path
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "the path".into());
    format!(
        "Permission denied reading {target}. \
         Linux: raw disks usually need root or the `disk` group \
         (`ls -l /dev/sdX`; `sudo usermod -aG disk $USER` then re-login). \
         Easier: `sudo ddrescue` the drive to an .img and run dave on the image as your user. \
         Windows: run an elevated prompt for \\\\.\\PhysicalDriveN, and never click \
         'Initialize disk' / Format in Disk Management."
    )
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                path: Some(p),
                source,
                hint,
            } => {
                write!(f, "I/O error on {}: {source}", p.display())?;
                if let Some(h) = hint {
                    write!(f, "\nhint: {h}")?;
                }
                Ok(())
            }
            Self::Io {
                path: None,
                source,
                hint,
            } => {
                write!(f, "I/O error: {source}")?;
                if let Some(h) = hint {
                    write!(f, "\nhint: {h}")?;
                }
                Ok(())
            }
            Self::NotDave { reason } => {
                write!(
                    f,
                    "not a DaveSystemDisk image: {reason}\n\
                     hint: If this is a whole-disk dump, try `dave partitions <path>` \
                     and pass --partition-offset. If Windows just popped a Format dialog, \
                     Cancel — the DVR is not NTFS. See docs/carving.md."
                )
            }
            Self::OffsetOutOfRange { offset, length } => {
                write!(
                    f,
                    "offset {offset} ({offset:#x}) is past end of file ({length} bytes / {})\n\
                     hint: hexdump --offset is from the start of the file unless you pass --relative \
                     (then it is from the Dave partition start). Offsets accept 0x hex and K/M/G suffixes.",
                    crate::util::human_bytes(*length)
                )
            }
            Self::DeviceRefused { path } => {
                write!(
                    f,
                    "refusing to open block device {} without --allow-device\n\
                     hint: Image the drive first (`ddrescue -d -r3 <dev> dvr.img dvr.map`) \
                     and point dave at the .img so the original DVR is never the working copy. \
                     This tool still opens devices read-only, but a slip in Disk Management / diskpart \
                     can wipe the disk. If you understand the risk: --allow-device.",
                    path.display()
                )
            }
            Self::Parse(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Self::io(None, source)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
