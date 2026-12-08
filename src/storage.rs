//! Releasing disk space of already-consumed bytes of a file (hole punching).
//!
//! The engine punches the prefix `[0, aligned)` of the zip it has already
//! extracted, where `aligned` is rounded down to the filesystem allocation unit,
//! because filesystems (NTFS in particular) only free whole aligned units.
//! The logical file length never changes.

use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(unix)]
#[path = "storage_unix.rs"]
mod imp;

#[cfg(windows)]
#[path = "storage_windows.rs"]
mod imp;

/// Platform space-release operations.
///
/// `prepare` and `punch` need a handle opened with write access
/// (`File::open` is read-only; use `OpenOptions::new().read(true).write(true)`).
pub trait Storage {
    /// Whether the volume/filesystem holding `path` can release ranges of a file.
    fn supports_sparse(&self, path: &Path) -> io::Result<bool>;
    /// One-time preparation of `f` before punching (Windows: mark sparse).
    fn prepare(&self, f: &File) -> io::Result<()>;
    /// Allocation unit in bytes; only ranges aligned to it are reliably freed.
    fn alloc_unit(&self, f: &File) -> io::Result<u64>;
    /// Deallocate `[start, end)` of `f`; the range then reads as zeros and the
    /// file length is unchanged. A no-op when `end <= start`.
    fn punch(&self, f: &File, start: u64, end: u64) -> io::Result<()>;
    /// Bytes currently allocated on disk for `f`.
    fn allocated(&self, f: &File) -> io::Result<u64>;
}

/// The `Storage` implementation for the current platform.
pub fn platform() -> Box<dyn Storage> {
    Box::new(imp::PlatformStorage)
}

/// Round `upto` down to a multiple of `s.alloc_unit(f)`, punch `[0, aligned)`
/// and return `aligned`.
pub fn punch_aligned(s: &dyn Storage, f: &File, upto: u64) -> io::Result<u64> {
    let unit = s.alloc_unit(f)?;
    if unit == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "allocation unit is 0"));
    }
    let aligned = upto - upto % unit;
    s.punch(f, 0, aligned)?;
    Ok(aligned)
}
