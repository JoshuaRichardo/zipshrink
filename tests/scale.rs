//! Many tiny entries: the per-entry journal write must be O(1) in size, so
//! the run is linear (not quadratic) in the number of entries. The duration
//! is printed, not asserted: fsync and antivirus costs vary too much by machine.

mod common;

use std::fs;
use std::io;
use std::time::Instant;

use common::*;
use zip::CompressionMethod;
use zipshrink::engine::{run, Options, Step};
use zipshrink::journal::{journal_path, table_path};
use zipshrink::storage::platform;

#[cfg(unix)]
fn identity(m: &fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(m)
}

#[cfg(not(unix))]
fn identity(m: &fs::Metadata) -> u64 {
    // A replaced table brings the newer write time of its temp file. (Not the
    // creation time: NTFS name tunneling can carry that over to the new file.)
    m.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64
}

#[test]
fn many_entries_keep_per_entry_journal_write_small() {
    const N: usize = 5000;
    let dir = tempfile::tempdir().unwrap();
    if !sparse_ok(dir.path(), "many_entries_keep_per_entry_journal_write_small") {
        return;
    }
    let zip = dir.path().join("in.zip");
    let items: Vec<Item> = (0..N)
        .map(|i| file(&format!("d{}/f{i}.txt", i / 500), format!("entry {i}").into_bytes(), CompressionMethod::Stored))
        .collect();
    write_zip(&zip, &items);
    let state = journal_path(&zip);
    let table = table_path(&zip);
    let opts = Options { zip: zip.clone(), dest: dir.path().join("out"), overwrite: false };

    let st = platform();
    let mut table_id = None;
    let mut max_state = 0u64;
    let t = Instant::now();
    let rep = run(&opts, st.as_ref(), &mut |s| {
        if let Step::Journaled(_) = s {
            let len = fs::metadata(&state)?.len();
            max_state = max_state.max(len);
            if len >= 1024 {
                return Err(io::Error::other(format!("{s:?}: per-entry journal file is {len} bytes")));
            }
            let id = identity(&fs::metadata(&table)?);
            if *table_id.get_or_insert(id) != id {
                return Err(io::Error::other(format!("{s:?}: entry table was rewritten")));
            }
        }
        Ok(())
    });
    let took = t.elapsed();
    let rep = rep.unwrap();
    eprintln!("many_entries: N={N}, took {took:.2?}, largest per-entry state file {max_state} B");
    assert_eq!(rep.entries, N);
    assert!(table_id.is_some());
    assert_eq!(read_tree(&opts.dest), expected_tree(&items));
    assert!(!zip.exists() && !state.exists() && !table.exists());
}
