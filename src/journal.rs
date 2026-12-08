//! Progress journal, kept in two files next to the zip:
//!
//! - `<zip>.progress.table`: the copy of the contents list (entries in
//!   processing order, zip length, destination). Written once, at a fresh start.
//! - `<zip>.progress`: a small state record (next entry, released prefix,
//!   entry count, zip length and the table's CRC32). Atomically rewritten after
//!   every entry, before that entry's zip bytes are released. Its size does not
//!   depend on the number of entries, so a run stays linear in their number.
//!
//! Each file is `{"crc": crc32(body), "body": "<json>"}`, written to `<file>.tmp`,
//! fsynced, then durably renamed over the old one. The state names its table by
//! CRC32 and entry count, so a table from another run is rejected as corrupt.
//!
//! Order on disk: a fresh start writes the table, then the state; the state's
//! existence means "a run is in progress". Cleanup deletes the zip, then the
//! table, then the state, so a state with neither table nor zip left is a
//! finished run (see [`load_state`] and the engine).
//!
//! The single-file journal of earlier development builds (no `"v"`) is refused
//! with [`JournalError::OldFormat`]; it was never released.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// On-disk format version of both files.
const FORMAT: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryMeta {
    pub name: String,
    pub header_start: u64,
    pub compressed_size: u64,
    pub crc32: u32,
}

/// The whole journal in memory: the table plus the current state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Journal {
    pub zip_len: u64,
    pub entries: Vec<EntryMeta>,
    pub next_index: usize,
    pub punched_to: u64,
    /// Canonical absolute destination recorded at a fresh start, so a resume
    /// cannot extract the remaining entries elsewhere.
    pub dest: String,
    /// CRC32 of the table body on disk; set by [`Journal::save_atomic`] and
    /// [`Journal::load`].
    pub(crate) table_crc: u32,
}

/// The small per-entry record stored in `<zip>.progress`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    v: u32,
    pub next_index: usize,
    pub punched_to: u64,
    pub entry_count: usize,
    pub zip_len: u64,
    pub table_crc: u32,
}

/// Body of `<zip>.progress.table`.
#[derive(Serialize, Deserialize)]
struct Table {
    v: u32,
    zip_len: u64,
    dest: String,
    entries: Vec<EntryMeta>,
}

#[derive(Debug)]
pub enum JournalError {
    Corrupt,
    /// A single-file journal written by an earlier development build.
    OldFormat,
    Io(io::Error),
}

impl From<io::Error> for JournalError {
    fn from(e: io::Error) -> Self {
        JournalError::Io(e)
    }
}

/// On-disk form of both files: `crc` is crc32 over the bytes of `body`.
#[derive(Serialize, Deserialize)]
struct Envelope {
    crc: u32,
    body: String,
}

/// The state file, `<zip>.progress`; its existence means a run is in progress.
pub fn journal_path(zip: &Path) -> PathBuf {
    let mut s = zip.as_os_str().to_owned();
    s.push(".progress");
    PathBuf::from(s)
}

/// The entry table, `<zip>.progress.table`.
pub fn table_path(zip: &Path) -> PathBuf {
    table_of(&journal_path(zip))
}

fn table_of(jpath: &Path) -> PathBuf {
    let mut s = jpath.as_os_str().to_owned();
    s.push(".table");
    PathBuf::from(s)
}

/// Temp name used while `path` is atomically replaced.
pub(crate) fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".tmp");
    PathBuf::from(s)
}

/// Every file the journal of `zip` may create (for name checks and protection).
pub(crate) fn journal_files(zip: &Path) -> Vec<PathBuf> {
    let (j, t) = (journal_path(zip), table_path(zip));
    vec![tmp_path(&j), j, tmp_path(&t), t]
}

/// Atomically replaces `path` with an envelope around `body`; returns its CRC.
fn write_envelope(path: &Path, body: String) -> io::Result<u32> {
    let crc = crc32fast::hash(body.as_bytes());
    let data = serde_json::to_vec(&Envelope { crc, body }).map_err(io::Error::other)?;
    let tmp = tmp_path(path);
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        io::Write::write_all(&mut f, &data)?;
        io::Write::flush(&mut f)?;
        f.sync_all()?;
        drop(f);
        replace_file(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|()| crc)
}

/// The CRC-checked body of `path` and its CRC, or `None` if `path` does not exist.
fn read_envelope(path: &Path) -> Result<Option<(String, u32)>, JournalError> {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let env: Envelope = serde_json::from_slice(&data).map_err(|_| JournalError::Corrupt)?;
    if crc32fast::hash(env.body.as_bytes()) != env.crc {
        return Err(JournalError::Corrupt);
    }
    Ok(Some((env.body, env.crc)))
}

/// Loads only the state file at `jpath` (`None` if absent). Unlike
/// [`Journal::load`] this does not need the table, so it can recognise a run
/// that died during cleanup, after the table was deleted.
pub fn load_state(jpath: &Path) -> Result<Option<State>, JournalError> {
    let Some((body, _)) = read_envelope(jpath)? else {
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_str(&body).map_err(|_| JournalError::Corrupt)?;
    if value.get("v").is_none() && value.get("entries").is_some() {
        return Err(JournalError::OldFormat);
    }
    let state: State = serde_json::from_value(value).map_err(|_| JournalError::Corrupt)?;
    if state.v != FORMAT || state.next_index > state.entry_count {
        return Err(JournalError::Corrupt);
    }
    Ok(Some(state))
}

impl Journal {
    /// A journal for a fresh start (nothing extracted or released yet).
    pub fn new(zip_len: u64, entries: Vec<EntryMeta>, dest: String) -> Journal {
        Journal { zip_len, entries, next_index: 0, punched_to: 0, dest, table_crc: 0 }
    }

    /// Writes the table, then the state (fresh start). Each write is atomic.
    pub fn save_atomic(&mut self, jpath: &Path) -> io::Result<()> {
        let table = Table { v: FORMAT, zip_len: self.zip_len, dest: self.dest.clone(), entries: self.entries.clone() };
        let body = serde_json::to_string(&table).map_err(io::Error::other)?;
        self.table_crc = write_envelope(&table_of(jpath), body)?;
        self.save_state(jpath)
    }

    /// Atomically rewrites only the small state file (after every entry).
    pub fn save_state(&self, jpath: &Path) -> io::Result<()> {
        let state = State {
            v: FORMAT,
            next_index: self.next_index,
            punched_to: self.punched_to,
            entry_count: self.entries.len(),
            zip_len: self.zip_len,
            table_crc: self.table_crc,
        };
        let body = serde_json::to_string(&state).map_err(io::Error::other)?;
        write_envelope(jpath, body).map(|_| ())
    }

    /// Loads state and table; `None` if there is no state file. A missing,
    /// damaged or foreign table is [`JournalError::Corrupt`].
    pub fn load(jpath: &Path) -> Result<Option<Journal>, JournalError> {
        let Some(state) = load_state(jpath)? else {
            return Ok(None);
        };
        let (body, crc) = read_envelope(&table_of(jpath))?.ok_or(JournalError::Corrupt)?;
        let table: Table = serde_json::from_str(&body).map_err(|_| JournalError::Corrupt)?;
        if table.v != FORMAT
            || crc != state.table_crc
            || table.zip_len != state.zip_len
            || table.entries.len() != state.entry_count
        {
            return Err(JournalError::Corrupt);
        }
        Ok(Some(Journal {
            zip_len: table.zip_len,
            entries: table.entries,
            next_index: state.next_index,
            punched_to: state.punched_to,
            dest: table.dest,
            table_crc: crc,
        }))
    }
}

/// Verbatim (`\\?\`) form of an absolute Windows path given as UTF-16, so
/// Win32 calls accept it beyond `MAX_PATH` without long-path opt-in:
/// `\\?\…` and `\\.\…` stay as they are, `\\server\share\…` becomes
/// `\\?\UNC\server\share\…`, and `C:\…` becomes `\\?\C:\…`.
/// Verbatim paths skip normalisation, so `abs` must already be normalised
/// (`std::path::absolute`: backslashes, no `.`/`..`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn verbatim(abs: &[u16]) -> Vec<u16> {
    let w = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
    if abs.starts_with(&w(r"\\?\")) || abs.starts_with(&w(r"\\.\")) {
        abs.to_vec()
    } else if let Some(rest) = abs.strip_prefix(&w(r"\\")[..]) {
        [w(r"\\?\UNC\"), rest.to_vec()].concat()
    } else {
        [w(r"\\?\"), abs.to_vec()].concat()
    }
}

/// `MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)` on verbatim absolute paths,
/// so names past `MAX_PATH` work (std adds `\\?\` itself, MoveFileExW does not).
#[cfg(windows)]
pub(crate) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let wide = |p: &Path| -> io::Result<Vec<u16>> {
        let abs: Vec<u16> = std::path::absolute(p)?.as_os_str().encode_wide().collect();
        let mut v = verbatim(&abs);
        v.push(0);
        Ok(v)
    };
    let (f, t) = (wide(from)?, wide(to)?);
    // SAFETY: both buffers are valid NUL-terminated UTF-16 strings that outlive the call.
    let ok = unsafe {
        MoveFileExW(f.as_ptr(), t.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)?;
    let dir = match to.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Journal {
        let mut j = Journal::new(
            12345,
            vec![
                EntryMeta { name: "a.txt".into(), header_start: 0, compressed_size: 10, crc32: 0xdead_beef },
                EntryMeta { name: "dir/b.bin".into(), header_start: 50, compressed_size: 99, crc32: 7 },
            ],
            "/abs/out".into(),
        );
        j.next_index = 1;
        j.punched_to = 40;
        j
    }

    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// Replaces the first occurrence of `from` in `p` with `to` (same length).
    fn patch(p: &Path, from: &[u8], to: &[u8]) {
        let mut bytes = std::fs::read(p).unwrap();
        let pos = bytes.windows(from.len()).position(|w| w == from).unwrap();
        bytes[pos..pos + to.len()].copy_from_slice(to);
        std::fs::write(p, bytes).unwrap();
    }

    #[test]
    fn roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip.progress");
        let mut j = sample();
        j.save_atomic(&p).unwrap();
        assert_eq!(Journal::load(&p).unwrap(), Some(j));
    }

    #[test]
    fn save_state_updates_progress_only() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip.progress");
        let mut j = sample();
        j.save_atomic(&p).unwrap();
        let table_before = std::fs::read(table_of(&p)).unwrap();
        j.next_index = 2;
        j.punched_to = 99;
        j.save_state(&p).unwrap();
        let got = Journal::load(&p).unwrap().unwrap();
        assert_eq!((got.next_index, got.punched_to), (2, 99));
        assert_eq!(got, j);
        assert_eq!(std::fs::read(table_of(&p)).unwrap(), table_before, "table must not be rewritten");
    }

    #[test]
    fn state_size_does_not_grow_with_entries() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip.progress");
        let entries = (0..10_000)
            .map(|i| EntryMeta { name: format!("dir/file-{i}.bin"), header_start: i, compressed_size: 1, crc32: 1 })
            .collect();
        let mut j = Journal::new(u64::MAX, entries, "/abs/out".into());
        j.save_atomic(&p).unwrap();
        j.next_index = 9_999;
        j.punched_to = u64::MAX - 1;
        j.save_state(&p).unwrap();
        let len = std::fs::metadata(&p).unwrap().len();
        assert!(len < 256, "state file is {len} bytes");
        assert!(std::fs::metadata(table_of(&p)).unwrap().len() > 100_000);
    }

    #[test]
    fn missing_is_none() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(Journal::load(&d.path().join("nope")).unwrap(), None);
        assert_eq!(load_state(&d.path().join("nope")).unwrap(), None);
    }

    #[test]
    fn flipped_byte_in_table_is_corrupt() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip.progress");
        sample().save_atomic(&p).unwrap();
        patch(&table_of(&p), b"a.txt", b"b");
        assert!(matches!(Journal::load(&p), Err(JournalError::Corrupt)));
    }

    #[test]
    fn flipped_byte_in_state_is_corrupt() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip.progress");
        sample().save_atomic(&p).unwrap();
        patch(&p, b"next_index", b"N");
        assert!(matches!(Journal::load(&p), Err(JournalError::Corrupt)));
        assert!(matches!(load_state(&p), Err(JournalError::Corrupt)));
    }

    #[test]
    fn garbage_is_corrupt() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip.progress");
        std::fs::write(&p, b"not json").unwrap();
        assert!(matches!(Journal::load(&p), Err(JournalError::Corrupt)));

        sample().save_atomic(&p).unwrap();
        std::fs::write(table_of(&p), b"not json").unwrap();
        assert!(matches!(Journal::load(&p), Err(JournalError::Corrupt)));
    }

    #[test]
    fn missing_table_is_corrupt_but_state_still_loads() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip.progress");
        sample().save_atomic(&p).unwrap();
        std::fs::remove_file(table_of(&p)).unwrap();
        assert!(matches!(Journal::load(&p), Err(JournalError::Corrupt)));
        let s = load_state(&p).unwrap().unwrap();
        assert_eq!((s.next_index, s.entry_count, s.punched_to), (1, 2, 40));
    }

    #[test]
    fn table_of_another_run_is_corrupt() {
        let d = tempfile::tempdir().unwrap();
        let (p, q) = (d.path().join("a.zip.progress"), d.path().join("b.zip.progress"));
        sample().save_atomic(&p).unwrap();
        let mut other = sample();
        other.entries[1].crc32 = 8; // same length and entry count, different table
        other.save_atomic(&q).unwrap();
        std::fs::copy(table_of(&q), table_of(&p)).unwrap();
        assert!(matches!(Journal::load(&p), Err(JournalError::Corrupt)));
    }

    #[test]
    fn no_tmp_left_behind() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip.progress");
        let mut j = sample();
        j.save_atomic(&p).unwrap();
        j.save_state(&p).unwrap();
        j.save_atomic(&p).unwrap();
        assert_eq!(names(d.path()), vec!["a.zip.progress".to_string(), "a.zip.progress.table".to_string()]);
    }

    #[test]
    fn old_single_file_journal_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip.progress");
        let body = r#"{"zip_len":7,"entries":[],"next_index":0,"punched_to":0,"dest":"/x"}"#.to_string();
        let env = Envelope { crc: crc32fast::hash(body.as_bytes()), body };
        std::fs::write(&p, serde_json::to_vec(&env).unwrap()).unwrap();
        assert!(matches!(load_state(&p), Err(JournalError::OldFormat)));
        assert!(matches!(Journal::load(&p), Err(JournalError::OldFormat)));
    }

    #[test]
    fn verbatim_paths() {
        let v = |s: &str| String::from_utf16(&verbatim(&s.encode_utf16().collect::<Vec<_>>())).unwrap();
        assert_eq!(v(r"C:\Users\a\x.bin"), r"\\?\C:\Users\a\x.bin");
        assert_eq!(v(r"\\server\share\d\x"), r"\\?\UNC\server\share\d\x");
        assert_eq!(v(r"\\?\C:\x"), r"\\?\C:\x");
        assert_eq!(v(r"\\?\UNC\s\h\x"), r"\\?\UNC\s\h\x");
        assert_eq!(v(r"\\.\C:\x"), r"\\.\C:\x");
    }

    #[test]
    fn path_naming() {
        assert_eq!(journal_path(Path::new("x/a.zip")), PathBuf::from("x/a.zip.progress"));
        assert_eq!(table_path(Path::new("x/a.zip")), PathBuf::from("x/a.zip.progress.table"));
        let all = journal_files(Path::new("a.zip"));
        let want = ["a.zip.progress.tmp", "a.zip.progress", "a.zip.progress.table.tmp", "a.zip.progress.table"];
        assert_eq!(all, want.map(PathBuf::from));
    }
}
