//! Up-front destination checks for the engine. They modify nothing. They keep
//! extraction from overwriting the zip, its journal or user files, and from
//! being redirected outside `dest` through links.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use crate::engine::{EngineError, Entry, Options};
use crate::journal::journal_files;

pub(crate) const PART_SUFFIX: &str = ".zipshrink-part";

/// Longest file or folder name: 255 UTF-16 units on NTFS, 255 bytes on
/// common unix filesystems.
pub(crate) const MAX_NAME: usize = 255;

pub(crate) fn part_path(final_path: &Path) -> PathBuf {
    let mut s = final_path.as_os_str().to_owned();
    s.push(PART_SUFFIX);
    PathBuf::from(s)
}

/// All destination checks for entries `start..` (`start` is the resuming entry
/// when `resumed`, the only one that may already have our own files on disk).
pub(crate) fn check_destinations(
    entries: &[Entry],
    start: usize,
    resumed: bool,
    opts: &Options,
    jpath: &Path,
) -> Result<(), EngineError> {
    let pending = entries.get(start..).unwrap_or(&[]);
    for p in journal_files(&opts.zip) {
        check_name_length(&p)?;
    }
    for e in pending {
        check_name_length(&e.path)?;
        if !e.is_dir {
            check_name_length(&part_path(&e.path))?;
        }
    }
    check_no_links(pending, &opts.dest)?;
    check_protected(pending, &opts.zip, jpath)?;
    for (i, e) in pending.iter().enumerate() {
        let ours = resumed && i == 0;
        let part = part_path(&e.path);
        if !e.is_dir && !ours && fs::symlink_metadata(&part).is_ok() {
            return Err(EngineError::LeftoverTemp(part));
        }
        if !opts.overwrite {
            check_dest_free(e, ours)?;
        }
    }
    Ok(())
}

/// Entry paths as NTFS compares them. NTFS maps every character through its
/// upcase table, which `to_lowercase` alone does not match (σ/ς and ſ/s are
/// one name on NTFS but differ in lowercase). Each path is therefore kept in
/// its lowercase and its uppercase fold, and two paths collide if either fold
/// matches. This may refuse a few pairs NTFS keeps apart (ß/ss), which only
/// errs towards refusing.
#[derive(Default)]
pub(crate) struct NameSet {
    /// `[lowercase, uppercase]` fold of the `/`-joined path -> entry name.
    seen: [HashMap<String, String>; 2],
    /// Folds of file (not directory) entries.
    files: [HashSet<String>; 2],
}

impl NameSet {
    /// Adds an entry given by its path components below the destination.
    /// Returns the colliding earlier entry's name if a fold is already taken.
    pub(crate) fn insert(&mut self, rel: &[String], name: &str, is_dir: bool) -> Result<(), String> {
        let join = |f: fn(&str) -> String| rel.iter().map(|c| f(c)).collect::<Vec<_>>().join("/");
        let folds = [join(str::to_lowercase), join(str::to_uppercase)];
        for (key, seen) in folds.iter().zip(&self.seen) {
            if let Some(prev) = seen.get(key) {
                return Err(prev.clone());
            }
        }
        for (i, key) in folds.into_iter().enumerate() {
            if !is_dir {
                self.files[i].insert(key.clone());
            }
            self.seen[i].insert(key, name.to_string());
        }
        Ok(())
    }

    /// An entry one of whose parent folders is a file entry, as
    /// `(entry name, file entry name)`.
    pub(crate) fn file_parent(&self) -> Option<(String, String)> {
        for (seen, files) in self.seen.iter().zip(&self.files) {
            for (key, name) in seen {
                let mut prefix = key.as_str();
                while let Some(cut) = prefix.rfind('/') {
                    prefix = &prefix[..cut];
                    if files.contains(prefix) {
                        return Some((name.clone(), seen[prefix].clone()));
                    }
                }
            }
        }
        None
    }
}

/// Name length as the filesystem counts it: UTF-16 units on Windows, bytes
/// elsewhere.
fn name_len(name: &OsStr) -> usize {
    if cfg!(windows) {
        name.to_string_lossy().encode_utf16().count()
    } else {
        name.len()
    }
}

/// Rejects a path the run would create whose file or folder names are too long
/// (or, on unix, whose whole path exceeds `PATH_MAX`). Checked up front, so a
/// zip that cannot be finished is refused before any of it is released.
pub(crate) fn check_name_length(p: &Path) -> Result<(), EngineError> {
    let long_name = p.components().any(|c| matches!(c, Component::Normal(n) if name_len(n) > MAX_NAME));
    let long_path = cfg!(unix) && p.as_os_str().len() >= 4096;
    if long_name || long_path {
        return Err(EngineError::NameTooLong(p.to_path_buf()));
    }
    Ok(())
}

/// Rejects entries whose path passes through an existing link below `dest`
/// (a symlink, or on Windows a junction or other name-surrogate reparse
/// point). Such a link could redirect writes outside `dest`.
fn check_no_links(entries: &[Entry], dest: &Path) -> Result<(), EngineError> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for e in entries {
        let rel = e.path.strip_prefix(dest).unwrap_or(&e.path);
        let comps: Vec<Component> = rel.components().collect();
        let mut cur = dest.to_path_buf();
        // Parents only: replacing a link at the final name does not write through it.
        for c in &comps[..comps.len().saturating_sub(1)] {
            cur.push(c);
            if !seen.insert(cur.clone()) {
                continue;
            }
            match fs::symlink_metadata(&cur) {
                Ok(m) if is_link(&m) => {
                    return Err(EngineError::BadPath {
                        name: e.meta.name.clone(),
                        reason: format!("{} is a symbolic link or junction", cur.display()),
                    })
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                Err(err) => return Err(err.into()),
            }
        }
    }
    Ok(())
}

/// Only links that redirect a path count. `FileType::is_symlink` is true for
/// symlinks and, on Windows, for reparse points whose tag has the
/// name-surrogate bit (symlinks, junctions/mount points). Other reparse
/// points, such as OneDrive/cloud-file placeholders, are ordinary folders
/// here: refusing them would block every resume inside a synced folder.
fn is_link(m: &fs::Metadata) -> bool {
    m.file_type().is_symlink()
}

/// Rejects entries whose final or temp path is the zip, the journal or the
/// journal's temp file. Both sides are compared case-insensitively, in resolved
/// form and in unresolved form (canonical parent + name as given).
fn check_protected(entries: &[Entry], zip: &Path, jpath: &Path) -> Result<(), EngineError> {
    let mut protected = HashSet::new();
    protected.extend(keys(zip)?);
    protected.extend(keys(jpath)?);
    for p in journal_files(zip) {
        protected.extend(keys(&p)?);
    }
    for e in entries {
        let (fin, part) = (keys(&e.path)?, keys(&part_path(&e.path))?);
        if fin.iter().chain(&part).any(|k| protected.contains(k)) {
            return Err(EngineError::BadPath {
                name: e.meta.name.clone(),
                reason: "would overwrite the zip or its progress file".into(),
            });
        }
    }
    Ok(())
}

/// `[resolved, unresolved]` comparison keys for `p`.
fn keys(p: &Path) -> io::Result<[String; 2]> {
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    let resolved = absolute(p)?;
    let parent = match p.parent() {
        Some(x) if !x.as_os_str().is_empty() => x,
        _ => Path::new("."),
    };
    let unresolved = match p.file_name() {
        Some(name) => absolute(parent)?.join(name),
        None => resolved.clone(),
    };
    Ok([key(&resolved), key(&unresolved)])
}

/// Canonical form of `p`'s deepest existing ancestor, with the rest appended lexically.
pub(crate) fn absolute(p: &Path) -> io::Result<PathBuf> {
    let mut rest = Vec::new();
    let mut cur = p;
    loop {
        let probe = if cur.as_os_str().is_empty() { Path::new(".") } else { cur };
        if probe.exists() {
            let mut out = fs::canonicalize(probe)?;
            for c in rest.iter().rev() {
                match c {
                    Component::ParentDir => {
                        out.pop();
                    }
                    Component::CurDir => {}
                    c => out.push(c),
                }
            }
            return Ok(out);
        }
        match (cur.parent(), cur.components().next_back()) {
            (Some(parent), Some(last)) => {
                rest.push(last);
                cur = parent;
            }
            _ => return Err(io::Error::new(io::ErrorKind::NotFound, "no existing ancestor")),
        }
    }
}

/// Whether the existing final path is plausibly our own output for `e`
/// (a regular file with the entry's size and CRC32).
fn is_own_output(e: &Entry) -> io::Result<bool> {
    let m = fs::symlink_metadata(&e.path)?;
    if !m.is_file() || m.len() != e.size {
        return Ok(false);
    }
    let mut f = File::open(&e.path)?;
    let mut hasher = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(hasher.finalize() == e.meta.crc32)
}

/// Rejects a destination with a component ending in `.` or a space (the
/// special `.` and `..` components excepted). Windows strips such endings when
/// it creates the folder, so the recorded destination would not match the
/// folder on disk and a resume could never find it again.
pub(crate) fn check_dest_name(dest: &Path) -> Result<(), EngineError> {
    for c in dest.components() {
        if let Component::Normal(name) = c {
            let name = name.to_string_lossy();
            if name.ends_with(['.', ' ']) {
                return Err(EngineError::BadDest {
                    path: dest.to_path_buf(),
                    reason: format!("the folder name {name:?} ends in a dot or a space"),
                });
            }
        }
    }
    Ok(())
}

/// Comparison form of the destination recorded in the journal.
pub(crate) fn dest_key(dest: &Path) -> io::Result<String> {
    Ok(absolute(dest)?.to_string_lossy().into_owned())
}

/// Whether two [`dest_key`]s name the same destination (case-insensitive on Windows).
pub(crate) fn same_dest(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// `allow_own`: an existing file that is our own output for `e` may be replaced.
pub(crate) fn check_dest_free(e: &Entry, allow_own: bool) -> Result<(), EngineError> {
    match fs::symlink_metadata(&e.path) {
        Ok(m) if e.is_dir && m.is_dir() => Ok(()),
        Ok(_) if allow_own && !e.is_dir && is_own_output(e)? => Ok(()),
        Ok(_) => Err(EngineError::DestExists(e.path.clone())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::NameSet;

    fn rel(p: &str) -> Vec<String> {
        p.split('/').map(String::from).collect()
    }

    #[test]
    fn names_collide_in_either_case_fold() {
        for (a, b) in [("a.txt", "A.TXT"), ("σ.txt", "ς.txt"), ("ſ", "S"), ("d/ς/x", "D/Σ/x")] {
            let mut n = NameSet::default();
            n.insert(&rel(a), a, false).unwrap();
            assert_eq!(n.insert(&rel(b), b, false), Err(a.to_string()), "{a} / {b}");
        }
        let mut n = NameSet::default();
        n.insert(&rel("a/b"), "a/b", false).unwrap();
        n.insert(&rel("a/c"), "a/c", false).unwrap();
    }

    #[test]
    fn file_entry_as_parent_is_found_in_either_fold() {
        for (file, child) in [("x", "x/y"), ("X", "x/y"), ("ς", "σ/y")] {
            let mut n = NameSet::default();
            n.insert(&rel(file), file, false).unwrap();
            n.insert(&rel(child), child, false).unwrap();
            assert_eq!(n.file_parent(), Some((child.to_string(), file.to_string())), "{file} / {child}");
        }
        let mut n = NameSet::default();
        n.insert(&rel("x"), "x/", true).unwrap();
        n.insert(&rel("x/y"), "x/y", false).unwrap();
        assert_eq!(n.file_parent(), None);
    }
}
