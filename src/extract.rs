//! Per-entry extraction: decompress to a temp name, flush, verify, then
//! durably rename into place.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use zip::{ZipArchive, ZipReadOptions};

use crate::engine::{EngineError, Entry, Step};
use crate::engine_validate::{check_dest_free, part_path};
use crate::journal::replace_file;

/// Canonical paths of everything this extraction must never replace: the zip,
/// its journal files, and the output of every finished entry (this run's and
/// earlier runs'). `fs::canonicalize` returns the on-disk long name, so another
/// spelling of a name (case, NTFS upcase folding, an 8.3 short name) or a link
/// that appeared during the run resolves to the same key. Replacing such a file
/// would lose data whose zip bytes are already released.
#[derive(Default)]
pub(crate) struct Produced(HashSet<PathBuf>);

impl Produced {
    /// Records `p` if it exists.
    pub(crate) fn add(&mut self, p: &Path) -> io::Result<()> {
        match fs::canonicalize(p) {
            Ok(c) => {
                self.0.insert(c);
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Whether an existing file at `p` resolves to a recorded path.
    fn contains(&self, p: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(p).and_then(|_| fs::canonicalize(p)) {
            Ok(c) => Ok(self.0.contains(&c)),
            // Nothing there, or a dangling link (renaming over it replaces only the link).
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// Extract, verify and rename entry `i`, emitting `Extracted`, `Verified`, `Renamed`.
pub(crate) fn extract_entry(
    archive: &mut ZipArchive<File>,
    e: &Entry,
    i: usize,
    overwrite: bool,
    allow_own: bool,
    produced: &mut Produced,
    hook: &mut dyn FnMut(Step) -> io::Result<()>,
) -> Result<(), EngineError> {
    if e.is_dir {
        create_dirs(&e.path)?;
        hook(Step::Extracted(i))?;
        hook(Step::Verified(i))?;
        hook(Step::Renamed(i))?;
        return Ok(());
    }
    if let Some(parent) = e.path.parent() {
        create_dirs(parent)?;
    }
    let tmp = part_path(&e.path);
    let (crc, len) = match write_temp(archive, e, &tmp) {
        Ok(v) => v,
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
    };
    hook(Step::Extracted(i))?;

    if crc != e.meta.crc32 || len != e.size {
        let _ = fs::remove_file(&tmp);
        return Err(EngineError::CrcMismatch { name: e.meta.name.clone(), expected: e.meta.crc32, actual: crc });
    }
    hook(Step::Verified(i))?;

    // Replace only with `overwrite`, or our own unjournaled output when resuming,
    // and never a finished output, the zip or its journal under another name.
    let free = if overwrite { Ok(()) } else { check_dest_free(e, allow_own) };
    let free = free.and_then(|()| match produced.contains(&e.path) {
        Ok(false) => Ok(()),
        Ok(true) => Err(EngineError::DestExists(e.path.clone())),
        Err(err) => Err(err.into()),
    });
    // Durable: fsyncs the parent directory (unix) / WRITE_THROUGH (Windows).
    let renamed = free.and_then(|()| replace_file(&tmp, &e.path).map_err(EngineError::from));
    if let Err(err) = renamed {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    produced.add(&e.path)?;
    hook(Step::Renamed(i))?;
    Ok(())
}

/// Decompresses entry `e` into `tmp`, flushes it to disk and returns its CRC32 and length.
fn write_temp(archive: &mut ZipArchive<File>, e: &Entry, tmp: &Path) -> Result<(u32, u64), EngineError> {
    // CRC is checked here (not by the zip crate) so a mismatch is a distinct error.
    let damaged = |reason: String| EngineError::EntryDamaged { name: e.meta.name.clone(), reason };
    let mut zf = archive
        .by_index_with_options(e.idx, ZipReadOptions::new().ignore_crc32(true))
        .map_err(|err| match err {
            zip::result::ZipError::Io(io) => EngineError::Io(io),
            other => damaged(other.to_string()),
        })?;
    let mut out = OpenOptions::new().write(true).create(true).truncate(true).open(tmp)?;
    let mut hasher = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut len = 0u64;
    loop {
        let n = match zf.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            // Corrupt compressed data or a truncated entry (flate2 reports
            // InvalidInput); other read errors may be transient.
            Err(err) if is_damage(&err) => return Err(damaged(err.to_string())),
            Err(err) => return Err(err.into()),
        };
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        len += n as u64;
    }
    out.flush()?;
    out.sync_all()?; // FlushFileBuffers on Windows
    Ok((hasher.finalize(), len))
}

fn is_damage(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::UnexpectedEof
    )
}

pub(crate) fn remove_if_exists(p: &Path) -> io::Result<()> {
    match fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `create_dir_all` that makes each newly created directory durable.
pub(crate) fn create_dirs(p: &Path) -> io::Result<()> {
    if p.as_os_str().is_empty() || p.is_dir() {
        return Ok(());
    }
    if let Some(parent) = p.parent() {
        create_dirs(parent)?;
    }
    match fs::create_dir(p) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && p.is_dir() => return Ok(()),
        Err(e) => return Err(e),
    }
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => sync_dir(parent),
        _ => sync_dir(Path::new(".")),
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// NTFS journals directory creation; std cannot open a directory handle here.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}
