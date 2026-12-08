//! Unix storage: `fallocate(PUNCH_HOLE | KEEP_SIZE)` (Linux/Android only).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::Storage;

pub struct PlatformStorage;

impl Storage for PlatformStorage {
    /// Probes the filesystem: creates a small temp file in the directory of
    /// `path` (or in `path` itself if it is a directory), punches its first
    /// block, and removes it. Returns `Ok(false)` when punching is unsupported.
    fn supports_sparse(&self, path: &Path) -> io::Result<bool> {
        let dir = if path.is_dir() {
            path.to_path_buf()
        } else {
            match path.parent() {
                Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
                _ => Path::new(".").to_path_buf(),
            }
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let probe = dir.join(format!(".zipshrink-probe-{}-{}", std::process::id(), nanos));
        let mut f = OpenOptions::new().read(true).write(true).create_new(true).open(&probe)?;
        let result = (|| {
            let unit = self.alloc_unit(&f)?;
            f.write_all(&vec![1u8; (unit * 2) as usize])?;
            match self.punch(&f, 0, unit) {
                Ok(()) => Ok(true),
                Err(e) if is_unsupported(&e) => Ok(false),
                Err(e) => Err(e),
            }
        })();
        drop(f);
        let _ = fs::remove_file(&probe);
        result
    }

    fn prepare(&self, _f: &File) -> io::Result<()> {
        Ok(())
    }

    /// The file's preferred I/O block size (`st_blksize`).
    fn alloc_unit(&self, f: &File) -> io::Result<u64> {
        Ok(f.metadata()?.blksize())
    }

    fn punch(&self, f: &File, start: u64, end: u64) -> io::Result<()> {
        if end <= start {
            return Ok(());
        }
        punch_hole(f, start, end - start)
    }

    /// `st_blocks * 512`.
    fn allocated(&self, f: &File) -> io::Result<u64> {
        Ok(f.metadata()?.blocks() * 512)
    }
}

fn is_unsupported(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::Unsupported
        || e.raw_os_error() == Some(libc::EOPNOTSUPP)
        || e.raw_os_error() == Some(libc::ENOSYS)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn punch_hole(f: &File, offset: u64, len: u64) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let too_big = || io::Error::new(io::ErrorKind::InvalidInput, "punch range exceeds off_t");
    let offset = libc::off_t::try_from(offset).map_err(|_| too_big())?;
    let len = libc::off_t::try_from(len).map_err(|_| too_big())?;
    // SAFETY: plain syscall on a valid, open file descriptor owned by `f`.
    let rc = unsafe {
        libc::fallocate(
            f.as_raw_fd(),
            libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
            offset,
            len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn punch_hole(_f: &File, _offset: u64, _len: u64) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "hole punching is only implemented on Linux"))
}
