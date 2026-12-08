//! Up-front refusals made by the CLI before anything is modified.
//!
//! A fresh run checks the file, write access, sparse support, split archives
//! and encrypted entries. A resume (a `<zip>.progress` journal exists) only
//! checks the file, write access and sparse support: the zip's head may already
//! be punched to zeros, so its entries are left to the engine, which reads only
//! the central directory and trusts the journal.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use zip::ZipArchive;

use crate::journal::journal_path;
use crate::storage::Storage;

#[derive(Debug)]
pub enum Refusal {
    NotFound(PathBuf),
    NotAFile(PathBuf),
    Unreadable(PathBuf, io::Error),
    /// Read-only attribute set, or the file cannot be opened for writing.
    ReadOnly(PathBuf, Option<io::Error>),
    /// The volume cannot release parts of a file (e.g. FAT32/exFAT).
    NoSparse(PathBuf),
    SparseUnknown(PathBuf, io::Error),
    /// Split / multi-disk archive.
    Split,
    /// Name of the first encrypted entry.
    Encrypted(String),
    NotAZip(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::NotFound(p) => write!(f, "file zip tidak ditemukan: {}.", p.display()),
            Refusal::NotAFile(p) => write!(f, "{} bukan file biasa.", p.display()),
            Refusal::Unreadable(p, e) => write!(f, "file zip {} tidak bisa dibaca: {e}.", p.display()),
            Refusal::ReadOnly(p, None) => write!(
                f,
                "file zip {} bersifat read-only; zipshrink harus bisa menulisnya untuk melepas ruang. \
                 Hapus atribut read-only lalu jalankan lagi.",
                p.display()
            ),
            Refusal::ReadOnly(p, Some(e)) => write!(
                f,
                "file zip {} tidak bisa dibuka untuk ditulis (read-only atau sedang dipakai program lain): {e}.",
                p.display()
            ),
            Refusal::NoSparse(p) => write!(
                f,
                "volume tempat {} tidak mendukung sparse file (misalnya FAT32/exFAT), \
                 jadi ruang zip tidak mungkin dilepas di sana. Pindahkan zip ke volume NTFS.",
                p.display()
            ),
            Refusal::SparseUnknown(p, e) => write!(
                f,
                "tidak bisa memeriksa dukungan sparse file untuk volume tempat {}: {e}.",
                p.display()
            ),
            Refusal::Split => write!(f, "zip terpecah (split/multi-disk) tidak didukung."),
            Refusal::Encrypted(name) => write!(f, "zip terenkripsi tidak didukung (entri {name:?} terenkripsi)."),
            Refusal::NotAZip(why) => write!(f, "bukan file zip yang valid: {why}."),
        }?;
        write!(f, " Tidak ada yang diubah.")
    }
}

impl std::error::Error for Refusal {}

/// Checks `zip` without modifying anything. See the module docs.
pub fn preflight(zip: &Path, st: &dyn Storage) -> Result<(), Refusal> {
    let resume = fs::symlink_metadata(journal_path(zip)).is_ok();
    let meta = match fs::metadata(zip) {
        Ok(m) => m,
        // The engine finishes a run that died after deleting the zip.
        Err(e) if e.kind() == io::ErrorKind::NotFound && resume => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Refusal::NotFound(zip.into())),
        Err(e) => return Err(Refusal::Unreadable(zip.into(), e)),
    };
    if !meta.is_file() {
        return Err(Refusal::NotAFile(zip.into()));
    }
    let mut file = File::open(zip).map_err(|e| Refusal::Unreadable(zip.into(), e))?;
    if meta.permissions().readonly() {
        return Err(Refusal::ReadOnly(zip.into(), None));
    }
    // The attribute alone is not enough (ACLs, sharing, read-only mounts).
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(zip)
        .map_err(|e| Refusal::ReadOnly(zip.into(), Some(e)))?;
    match st.supports_sparse(zip) {
        Ok(true) => {}
        Ok(false) => return Err(Refusal::NoSparse(zip.into())),
        Err(e) => return Err(Refusal::SparseUnknown(zip.into(), e)),
    }
    if resume {
        return Ok(());
    }

    if is_split(&mut file, meta.len()).map_err(|e| Refusal::Unreadable(zip.into(), e))? {
        return Err(Refusal::Split);
    }
    let archive = ZipArchive::new(file).map_err(|e| Refusal::NotAZip(e.to_string()))?;
    for idx in 0..archive.len() {
        let entry = archive.by_index_data(idx).map_err(|e| Refusal::NotAZip(e.to_string()))?;
        if entry.encrypted() {
            return Err(Refusal::Encrypted(entry.name().map_or_else(|_| format!("#{idx}"), |n| n.into_owned())));
        }
    }
    Ok(())
}

const EOCD_SIG: &[u8; 4] = b"PK\x05\x06";
const EOCD_LEN: usize = 22;
const ZIP64_LOCATOR_SIG: &[u8; 4] = b"PK\x06\x07";
const ZIP64_LOCATOR_LEN: usize = 20;

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Whether the end-of-central-directory record (or the zip64 locator) names
/// a disk other than 0. Returns `false` when no record is found; the zip crate
/// then reports the archive as invalid.
fn is_split(file: &mut File, len: u64) -> io::Result<bool> {
    // EOCD (22 bytes) + comment (< 64 KiB) + room for the zip64 locator before it.
    let tail_len = len.min((EOCD_LEN + u16::MAX as usize + ZIP64_LOCATOR_LEN) as u64);
    let base = len - tail_len;
    file.seek(SeekFrom::Start(base))?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail)?;

    let candidates: Vec<usize> = (0..tail.len().saturating_sub(EOCD_LEN - 1))
        .rev()
        .filter(|&p| &tail[p..p + 4] == EOCD_SIG)
        .collect();
    // Prefer the record whose comment ends exactly at the end of the file.
    let Some(pos) = candidates
        .iter()
        .copied()
        .find(|&p| p + EOCD_LEN + u16_at(&tail, p + 20) as usize == tail.len())
        .or_else(|| candidates.first().copied())
    else {
        return Ok(false);
    };
    let (disk, cd_disk) = (u16_at(&tail, pos + 4), u16_at(&tail, pos + 6));
    let (on_disk, total) = (u16_at(&tail, pos + 8), u16_at(&tail, pos + 10));
    if (disk != 0 && disk != u16::MAX) || (cd_disk != 0 && cd_disk != u16::MAX) || on_disk != total {
        return Ok(true);
    }
    if let Some(loc) = pos.checked_sub(ZIP64_LOCATOR_LEN).filter(|&l| &tail[l..l + 4] == ZIP64_LOCATOR_SIG) {
        let (cd_disk64, disks) = (u32_at(&tail, loc + 4), u32_at(&tail, loc + 16));
        if cd_disk64 != 0 || disks > 1 {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_sparse_message_says_nothing_changed() {
        let m = Refusal::NoSparse(PathBuf::from("E:/a.zip")).to_string();
        assert!(m.contains("FAT32/exFAT"), "{m}");
        assert!(m.contains("tidak mungkin dilepas"), "{m}");
        assert!(m.ends_with("Tidak ada yang diubah."), "{m}");
    }

    #[test]
    fn encrypted_message_names_entry() {
        let m = Refusal::Encrypted("x/y.txt".into()).to_string();
        assert!(m.contains("terenkripsi") && m.contains("x/y.txt"), "{m}");
    }
}
