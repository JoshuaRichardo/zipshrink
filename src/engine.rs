//! Resumable extraction that releases the zip's already-extracted prefix.
//!
//! Per entry, in this order and never reordered:
//! extract to `<final>.zipshrink-part` → `sync_all` + CRC32 check → durable
//! rename into place → atomic write of the small journal state
//! (`next_index = i+1`, `punched_to = upto`; see [`crate::journal`]) → only
//! then `punch_aligned(upto)`.
//! Entries are processed in local-header order, so finished entries are always
//! a prefix and `upto` (the next entry's header, or the central directory for
//! the last entry) never reaches bytes an unfinished entry still needs.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use zip::result::ZipError;
use zip::{ZipArchive, SUPPORTED_COMPRESSION_METHODS};

use crate::engine_validate::{check_name_length, check_dest_name, NameSet, MAX_NAME, check_destinations, dest_key, part_path, same_dest, PART_SUFFIX};
use crate::extract::{create_dirs, extract_entry, remove_if_exists, Produced};
use crate::journal::{journal_path, load_state, table_path, EntryMeta, Journal, JournalError};
use crate::safe_path::dest_path;
use crate::storage::{punch_aligned, Storage};

pub struct Options {
    pub zip: PathBuf,
    pub dest: PathBuf,
    pub overwrite: bool,
}

/// Progress points reported to the hook, each right after the stage completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Extracted(usize),
    Verified(usize),
    Renamed(usize),
    Journaled(usize),
    Punched(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Total number of entries in the zip.
    pub entries: usize,
    /// Bytes released by `punch_aligned` during this run.
    pub reclaimed_bytes: u64,
    /// Whether this run continued from an existing journal.
    pub resumed: bool,
}

#[derive(Debug)]
pub enum EngineError {
    Io(io::Error),
    Zip(ZipError),
    Journal(JournalError),
    BadPath { name: String, reason: String },
    DuplicateName(String),
    DestExists(PathBuf),
    /// A `*.zipshrink-part` file not left by this extraction blocks a temp name.
    LeftoverTemp(PathBuf),
    /// The entry's data in the zip cannot be read or decompressed.
    EntryDamaged { name: String, reason: String },
    /// Extracted data does not match the entry's CRC32 (or declared size).
    CrcMismatch { name: String, expected: u32, actual: u32 },
    /// The zip differs from the one the journal was written for.
    ZipChanged,
    /// Encrypted, symlink or unsupported-compression entry.
    Unsupported(String),
    /// Resuming with a destination other than the one the journal was started with.
    DestMismatch { journal: String, given: String },
    /// The destination cannot be used as given (e.g. a component ending in
    /// `.` or a space, which Windows silently strips).
    BadDest { path: PathBuf, reason: String },
    /// The zip's volume refused to mark it sparse (e.g. exFAT/FAT32).
    SparseUnsupported(io::Error),
    /// A file or temp name the run would create is too long for the filesystem.
    NameTooLong(PathBuf),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Io(e) => write!(f, "I/O error: {e}"),
            EngineError::Zip(e) => write!(f, "zip error: {e}"),
            EngineError::Journal(JournalError::Corrupt) => write!(f, "progress file is corrupt"),
            EngineError::Journal(JournalError::OldFormat) => {
                write!(f, "progress file is from an older zipshrink version")
            }
            EngineError::Journal(JournalError::Io(e)) => write!(f, "progress file I/O error: {e}"),
            EngineError::BadPath { name, reason } => write!(f, "unsafe entry name {name:?}: {reason}"),
            EngineError::DuplicateName(n) => write!(f, "duplicate entry name {n:?}"),
            EngineError::DestExists(p) => write!(f, "destination already exists: {}", p.display()),
            EngineError::LeftoverTemp(p) => write!(
                f,
                "leftover temporary file {} is in the way; it is not from this extraction, delete it and run again",
                p.display()
            ),
            EngineError::EntryDamaged { name, reason } => write!(f, "entry {name:?} is damaged: {reason}"),
            EngineError::CrcMismatch { name, expected, actual } => {
                write!(f, "CRC mismatch in {name:?}: expected {expected:08x}, got {actual:08x}")
            }
            EngineError::ZipChanged => write!(f, "zip file changed since the progress file was written"),
            EngineError::Unsupported(m) => write!(f, "unsupported entry: {m}"),
            EngineError::DestMismatch { journal, given } => write!(
                f,
                "progress file belongs to destination {journal}, not {given}; run again with that destination"
            ),
            EngineError::SparseUnsupported(e) => {
                write!(f, "the zip's volume cannot release parts of a file (sparse files): {e}")
            }
            EngineError::NameTooLong(p) => write!(
                f,
                "name too long for the filesystem (max {MAX_NAME} per file or folder name, \
                 including the {PART_SUFFIX} temp suffix): {}",
                p.display()
            ),
            EngineError::BadDest { path, reason } => {
                write!(f, "unusable destination {}: {reason}", path.display())
            }
        }
    }
}

impl std::error::Error for EngineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EngineError::Io(e)
            | EngineError::Journal(JournalError::Io(e))
            | EngineError::SparseUnsupported(e) => Some(e),
            EngineError::Zip(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for EngineError {
    fn from(e: io::Error) -> Self {
        EngineError::Io(e)
    }
}

impl From<ZipError> for EngineError {
    fn from(e: ZipError) -> Self {
        EngineError::Zip(e)
    }
}

impl From<JournalError> for EngineError {
    fn from(e: JournalError) -> Self {
        EngineError::Journal(e)
    }
}

pub(crate) struct Entry {
    /// Index in the zip's central directory.
    pub(crate) idx: usize,
    pub(crate) meta: EntryMeta,
    pub(crate) size: u64,
    pub(crate) is_dir: bool,
    pub(crate) path: PathBuf,
}

pub fn run(
    opts: &Options,
    st: &dyn Storage,
    hook: &mut dyn FnMut(Step) -> io::Result<()>,
) -> Result<Report, EngineError> {
    let jpath = journal_path(&opts.zip);
    let tpath = table_path(&opts.zip);
    // Died during cleanup (zip deleted, then table, then state): only the
    // state is needed to see that every entry was finished.
    if let Some(s) = load_state(&jpath)? {
        if s.next_index == s.entry_count && !opts.zip.exists() {
            remove_if_exists(&tpath)?;
            fs::remove_file(&jpath)?;
            return Ok(Report { entries: s.entry_count, reclaimed_bytes: 0, resumed: true });
        }
    }
    let existing = Journal::load(&jpath)?;

    // ---- Validation: nothing on disk is modified until it all passes. ----
    check_dest_name(&opts.dest)?;
    let zip_len = fs::metadata(&opts.zip)?.len();
    if existing.as_ref().is_some_and(|j| j.zip_len != zip_len) {
        return Err(EngineError::ZipChanged);
    }
    let dest_abs = dest_key(&opts.dest)?;
    if let Some(j) = existing.as_ref().filter(|j| !j.dest.is_empty() && !same_dest(&j.dest, &dest_abs)) {
        return Err(EngineError::DestMismatch { journal: j.dest.clone(), given: dest_abs });
    }
    // Reads only the end-of-central-directory record and the central directory.
    let mut archive = ZipArchive::new(File::open(&opts.zip)?)?;
    let cd_start = archive.central_directory_start();
    let entries = read_table(&archive, &opts.dest)?;
    if cd_start > zip_len || entries.iter().any(|e| e.meta.header_start >= cd_start) {
        return Err(ZipError::InvalidArchive("local header at or past central directory".into()).into());
    }
    let upto_after = |i: usize| entries.get(i + 1).map_or(cd_start, |n| n.meta.header_start);
    let metas: Vec<EntryMeta> = entries.iter().map(|e| e.meta.clone()).collect();

    let resumed = existing.is_some();
    let mut journal = match existing {
        Some(j) => {
            let expected_punch = if j.next_index == 0 { 0 } else { upto_after(j.next_index - 1) };
            if j.entries != metas || j.next_index > entries.len() || j.punched_to != expected_punch {
                return Err(EngineError::ZipChanged);
            }
            j
        }
        None => Journal::new(zip_len, metas, dest_abs),
    };
    let start = journal.next_index;
    check_destinations(&entries, start, resumed, opts, &jpath)?;

    // ---- Modifications start here. ----
    // Opening read+write and marking the zip sparse come first, so a read-only
    // zip or a volume without sparse support (exFAT/FAT32) fails before any
    // journal exists. A failed prepare changes nothing.
    let rw = OpenOptions::new().read(true).write(true).open(&opts.zip)?;
    st.prepare(&rw).map_err(EngineError::SparseUnsupported)?;
    if !resumed {
        journal.save_atomic(&jpath)?;
    }
    let mut last_aligned = 0;
    if resumed {
        if let Some(e) = entries.get(start).filter(|e| !e.is_dir) {
            remove_if_exists(&part_path(&e.path))?;
        }
        // The previous run may have died between the journal write and the punch.
        last_aligned = punch_aligned(st, &rw, journal.punched_to)?;
    }
    create_dirs(&opts.dest)?;
    let mut produced = Produced::default();
    for p in [&opts.zip, &jpath, &tpath] {
        produced.add(p)?;
    }
    for e in entries[..start].iter().filter(|e| !e.is_dir) {
        produced.add(&e.path)?;
    }

    let mut reclaimed = 0u64;
    for (i, e) in entries.iter().enumerate().skip(start) {
        extract_entry(&mut archive, e, i, opts.overwrite, resumed && i == start, &mut produced, hook)?;

        let upto = upto_after(i);
        journal.next_index = i + 1;
        journal.punched_to = upto;
        journal.save_state(&jpath)?;
        hook(Step::Journaled(i))?;

        let aligned = punch_aligned(st, &rw, upto)?;
        reclaimed += aligned.saturating_sub(last_aligned);
        last_aligned = last_aligned.max(aligned);
        hook(Step::Punched(i))?;
    }

    drop(archive);
    drop(rw);
    // Order matters for the cleanup shortcut at the top of `run`.
    fs::remove_file(&opts.zip)?;
    fs::remove_file(&tpath)?;
    fs::remove_file(&jpath)?;
    Ok(Report { entries: entries.len(), reclaimed_bytes: reclaimed, resumed })
}

/// Reads the central directory, validates every entry and returns the entries
/// sorted by local-header offset.
fn read_table(archive: &ZipArchive<File>, dest: &Path) -> Result<Vec<Entry>, EngineError> {
    if archive.has_duplicate_names() {
        return Err(EngineError::DuplicateName("(identical names in central directory)".into()));
    }
    let mut entries = Vec::with_capacity(archive.len());
    let mut names = NameSet::default();
    for idx in 0..archive.len() {
        let z = archive.by_index_data(idx)?;
        let name = z.name()?.into_owned();
        let bad = |reason: String| EngineError::BadPath { name: name.clone(), reason };
        let path = dest_path(dest, &name).map_err(|r| bad(format!("{r:?}")))?;
        // Before `enclosed_name`: on Windows it also rejects over-long names,
        // and the user should get the precise reason.
        check_name_length(&path)?;
        if z.enclosed_name().is_none() {
            return Err(bad("not enclosed in the destination".into()));
        }
        if name.to_lowercase().trim_end_matches(['/', '\\']).ends_with(PART_SUFFIX) {
            return Err(bad(format!("names ending in {PART_SUFFIX} are reserved")));
        }
        if z.encrypted() {
            return Err(EngineError::Unsupported(format!("{name:?} is encrypted")));
        }
        if z.is_symlink() {
            return Err(EngineError::Unsupported(format!("{name:?} is a symbolic link")));
        }
        if !SUPPORTED_COMPRESSION_METHODS.contains(&z.compression()) {
            return Err(EngineError::Unsupported(format!("{name:?} uses {:?}", z.compression())));
        }
        // Windows paths are case-insensitive; compare normalised components.
        let rel: Vec<String> = path
            .strip_prefix(dest)
            .map_err(|_| bad("outside destination".into()))?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if let Err(prev) = names.insert(&rel, &name, z.is_dir()) {
            return Err(EngineError::DuplicateName(format!("{prev} / {name}")));
        }
        entries.push(Entry {
            idx,
            meta: EntryMeta {
                name: name.clone(),
                header_start: z.header_start(),
                compressed_size: z.compressed_size(),
                crc32: z.crc32(),
            },
            size: z.size(),
            is_dir: z.is_dir(),
            path,
        });
    }
    // A file entry cannot also be the parent directory of another entry.
    if let Some((name, parent)) = names.file_parent() {
        return Err(EngineError::BadPath { name, reason: format!("parent {parent:?} is a file entry") });
    }
    entries.sort_by_key(|e| (e.meta.header_start, e.idx));
    Ok(entries)
}
