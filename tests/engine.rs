mod common;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use common::*;
use zip::CompressionMethod;
use zipshrink::engine::{run, EngineError, Options, Report, Step};
use zipshrink::journal::{journal_path, load_state, table_path, Journal, JournalError};
use zipshrink::storage::{platform, Storage};

struct Fixture {
    _dir: tempfile::TempDir,
    zip: PathBuf,
    dest: PathBuf,
}

fn fixture(items: &[Item]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("in.zip");
    write_zip(&zip, items);
    let dest = dir.path().join("out");
    Fixture { zip, dest, _dir: dir }
}

fn opts(f: &Fixture) -> Options {
    Options { zip: f.zip.clone(), dest: f.dest.clone(), overwrite: false }
}

fn run_rec(o: &Options, log: &mut Vec<Step>) -> Result<Report, EngineError> {
    let st = platform();
    run(o, st.as_ref(), &mut |s| {
        log.push(s);
        Ok(())
    })
}

/// Runs and fails (simulated crash) right after `at` is emitted.
fn run_failing_at(o: &Options, at: Step) -> Result<Report, EngineError> {
    let st = platform();
    run(o, st.as_ref(), &mut |s| {
        if s == at {
            Err(io::Error::other("simulated crash"))
        } else {
            Ok(())
        }
    })
}

fn next_index(zip: &Path) -> usize {
    Journal::load(&journal_path(zip)).unwrap().expect("journal exists").next_index
}

#[test]
fn happy_path_extracts_everything_and_cleans_up() {
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "happy_path_extracts_everything_and_cleans_up") {
        return;
    }
    let mut log = Vec::new();
    let rep = run_rec(&opts(&f), &mut log).unwrap();
    assert_eq!(rep.entries, STANDARD_ENTRIES);
    assert!(!rep.resumed);
    assert!(rep.reclaimed_bytes > 0, "expected some space reclaimed");
    assert_eq!(read_tree(&f.dest), expected_tree(&items));
    assert!(!f.zip.exists(), "zip must be deleted");
    assert!(!journal_path(&f.zip).exists(), "journal must be deleted");
}

#[test]
fn every_entry_is_journaled_before_punched() {
    let f = fixture(&standard_items());
    if !sparse_ok(f._dir.path(), "every_entry_is_journaled_before_punched") {
        return;
    }
    let mut log = Vec::new();
    run_rec(&opts(&f), &mut log).unwrap();
    for i in 0..STANDARD_ENTRIES {
        let pos = |s: Step| log.iter().position(|x| *x == s).unwrap_or_else(|| panic!("{s:?} missing"));
        let seq = [Step::Extracted(i), Step::Verified(i), Step::Renamed(i), Step::Journaled(i), Step::Punched(i)];
        let ps: Vec<usize> = seq.iter().map(|s| pos(*s)).collect();
        assert!(ps.windows(2).all(|w| w[0] < w[1]), "entry {i} steps out of order: {log:?}");
        assert!(pos(Step::Journaled(i)) < pos(Step::Punched(i)));
    }
    assert_eq!(log.len(), 5 * STANDARD_ENTRIES);
}

#[test]
fn crc_mismatch_stops_before_journal_and_punch() {
    let f = fixture(&standard_items());
    if !sparse_ok(f._dir.path(), "crc_mismatch_stops_before_journal_and_punch") {
        return;
    }
    let mut bytes = fs::read(&f.zip).unwrap();
    let pos = bytes.windows(MARKER.len()).position(|w| w == MARKER).expect("marker in STORED data");
    bytes[pos + 3] ^= 0xFF;
    fs::write(&f.zip, &bytes).unwrap();

    let middle = 4; // index of middle.bin in local-header order
    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert!(matches!(r, Err(EngineError::CrcMismatch { .. })), "{r:?}");
    assert_eq!(next_index(&f.zip), middle);
    assert!(!log.contains(&Step::Punched(middle)));
    assert!(!log.contains(&Step::Verified(middle)));
    assert!(!f.dest.join("middle.bin").exists());
    assert!(part_files(&f.dest).is_empty(), "temp must be removed: {:?}", part_files(&f.dest));
}

#[test]
fn empty_zip_completes() {
    let f = fixture(&[]);
    let mut log = Vec::new();
    let rep = run_rec(&opts(&f), &mut log).unwrap();
    assert_eq!(rep.entries, 0);
    assert!(log.is_empty());
    assert!(!f.zip.exists());
    assert!(!journal_path(&f.zip).exists());
}

#[test]
fn existing_destination_is_refused_without_changes() {
    let f = fixture(&standard_items());
    fs::create_dir_all(f.dest.join("docs")).unwrap();
    fs::write(f.dest.join("docs/readme.txt"), b"mine").unwrap();
    let before = fs::read(&f.zip).unwrap();
    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert!(matches!(r, Err(EngineError::DestExists(_))), "{r:?}");
    assert!(log.is_empty(), "nothing may happen: {log:?}");
    assert_eq!(fs::read(&f.zip).unwrap(), before);
    assert!(!journal_path(&f.zip).exists());
    assert_eq!(fs::read(f.dest.join("docs/readme.txt")).unwrap(), b"mine");
    assert!(!f.dest.join("first.bin").exists());
}

#[test]
fn overwrite_replaces_existing_destination() {
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "overwrite_replaces_existing_destination") {
        return;
    }
    fs::create_dir_all(f.dest.join("docs")).unwrap();
    fs::write(f.dest.join("docs/readme.txt"), b"mine").unwrap();
    let o = Options { overwrite: true, ..opts(&f) };
    run_rec(&o, &mut Vec::new()).unwrap();
    assert_eq!(read_tree(&f.dest), expected_tree(&items));
}

#[test]
fn changed_zip_length_is_refused_on_resume() {
    let f = fixture(&standard_items());
    if !sparse_ok(f._dir.path(), "changed_zip_length_is_refused_on_resume") {
        return;
    }
    assert!(run_failing_at(&opts(&f), Step::Journaled(1)).is_err());
    let mut z = fs::OpenOptions::new().append(true).open(&f.zip).unwrap();
    io::Write::write_all(&mut z, b"x").unwrap();
    drop(z);
    let zip_before = fs::read(&f.zip).unwrap();
    let jp = journal_path(&f.zip);
    let journal_before = fs::read(&jp).unwrap();
    let tree_before = read_tree(&f.dest);

    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert!(matches!(r, Err(EngineError::ZipChanged)), "{r:?}");
    assert!(log.is_empty());
    assert_eq!(fs::read(&f.zip).unwrap(), zip_before);
    assert_eq!(fs::read(&jp).unwrap(), journal_before);
    assert_eq!(read_tree(&f.dest), tree_before);
}

#[test]
fn duplicate_names_are_refused_before_extracting() {
    // NTFS compares names through its upcase table: σ/ς and ſ/s are the same
    // name there although their lowercase forms differ.
    let cases: [(&str, &str); 5] = [
        ("a.txt", "A.TXT"),
        ("d/x.bin", "d\\x.bin"),
        ("σ.txt", "ς.txt"),
        ("ſ.txt", "s.txt"),
        ("dir/ς/x", "DIR/σ/x"),
    ];
    for (a, b) in cases {
        let f = fixture(&[
            file("first.bin", vec![1; 5000], CompressionMethod::Stored),
            file(a, vec![2; 10], CompressionMethod::Stored),
            file(b, vec![3; 10], CompressionMethod::Deflated),
        ]);
        let before = fs::read(&f.zip).unwrap();
        let mut log = Vec::new();
        let r = run_rec(&opts(&f), &mut log);
        assert!(matches!(r, Err(EngineError::DuplicateName(_))), "{a} vs {b}: {r:?}");
        assert!(log.is_empty());
        assert!(read_tree(&f.dest).is_empty(), "nothing may be extracted");
        assert!(!journal_path(&f.zip).exists());
        assert_eq!(fs::read(&f.zip).unwrap(), before);
    }
}

#[test]
fn dangerous_names_are_refused_before_extracting() {
    let f = fixture(&[
        file("ok.bin", vec![1; 10], CompressionMethod::Stored),
        file("sub/CON.txt", vec![2; 10], CompressionMethod::Stored),
    ]);
    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert!(matches!(r, Err(EngineError::BadPath { .. })), "{r:?}");
    assert!(log.is_empty());
    assert!(read_tree(&f.dest).is_empty());
    assert!(!journal_path(&f.zip).exists());
}

#[test]
fn hook_error_at_extracted_leaves_no_part_after_rerun() {
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "hook_error_at_extracted_leaves_no_part_after_rerun") {
        return;
    }
    let r = run_failing_at(&opts(&f), Step::Extracted(3));
    assert!(matches!(r, Err(EngineError::Io(_))), "{r:?}");
    assert_eq!(next_index(&f.zip), 3, "journal must not advance");
    assert_eq!(part_files(&f.dest).len(), 1, "simulated crash leaves the temp behind");

    let rep = run_rec(&opts(&f), &mut Vec::new()).unwrap();
    assert!(rep.resumed);
    assert_eq!(rep.entries, STANDARD_ENTRIES);
    assert!(part_files(&f.dest).is_empty());
    assert_eq!(read_tree(&f.dest), expected_tree(&items));
    assert!(!f.zip.exists());
    assert!(!journal_path(&f.zip).exists());
}

#[test]
fn resume_replaces_entry_renamed_but_not_journaled() {
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "resume_replaces_entry_renamed_but_not_journaled") {
        return;
    }
    assert!(run_failing_at(&opts(&f), Step::Renamed(4)).is_err());
    assert_eq!(next_index(&f.zip), 4);
    assert!(f.dest.join("middle.bin").exists());
    // The released prefix spans at least one 64 KiB unit (NTFS), so this holds on Windows too.
    let punched_to = Journal::load(&journal_path(&f.zip)).unwrap().unwrap().punched_to;
    assert!(punched_to >= 64 * 1024, "fixture must release a whole 64 KiB unit, punched_to={punched_to}");
    let head = fs::read(&f.zip).unwrap();
    assert!(head[..4096].iter().all(|&b| b == 0), "finished prefix must already be punched");
    let mut log = Vec::new();
    let rep = run_rec(&opts(&f), &mut log).unwrap();
    assert!(rep.resumed);
    assert!(!log.contains(&Step::Extracted(3)), "finished entries are skipped");
    assert_eq!(read_tree(&f.dest), expected_tree(&items));
}

#[test]
fn resume_after_journal_before_punch_completes() {
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "resume_after_journal_before_punch_completes") {
        return;
    }
    assert!(run_failing_at(&opts(&f), Step::Journaled(6)).is_err());
    assert_eq!(next_index(&f.zip), 7);
    let rep = run_rec(&opts(&f), &mut Vec::new()).unwrap();
    assert!(rep.resumed);
    assert_eq!(read_tree(&f.dest), expected_tree(&items));
    assert!(!f.zip.exists());
}

#[test]
fn decompress_error_mid_entry_removes_temp_and_keeps_journal() {
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "decompress_error_mid_entry_removes_temp_and_keeps_journal") {
        return;
    }
    // Break the first DEFLATE block header of docs/readme.txt (index 2): BTYPE=11 is invalid.
    let hs = {
        let a = zip::ZipArchive::new(fs::File::open(&f.zip).unwrap()).unwrap();
        let i = a.index_for_name("docs/readme.txt").unwrap();
        a.by_index_data(i).unwrap().header_start() as usize
    };
    let mut bytes = fs::read(&f.zip).unwrap();
    let name_len = u16::from_le_bytes([bytes[hs + 26], bytes[hs + 27]]) as usize;
    let extra_len = u16::from_le_bytes([bytes[hs + 28], bytes[hs + 29]]) as usize;
    bytes[hs + 30 + name_len + extra_len] = 0xFF;
    fs::write(&f.zip, &bytes).unwrap();

    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert!(
        matches!(&r, Err(EngineError::EntryDamaged { name, .. }) if name == "docs/readme.txt"),
        "{r:?}"
    );
    assert!(!log.contains(&Step::Extracted(2)));
    assert_eq!(next_index(&f.zip), 2);
    assert!(part_files(&f.dest).is_empty(), "{:?}", part_files(&f.dest));
    assert!(!f.dest.join("docs/readme.txt").exists());
}

#[test]
fn entries_targeting_zip_or_journal_are_refused() {
    // (entry name, overwrite): dest is the zip's own folder.
    let cases = [
        ("in.zip", true),
        ("In.Zip", true),
        ("in.zip.progress", false),
        ("in.zip.progress.tmp", true),
        ("in.zip.progress.table", false),
        ("in.zip.progress.table.tmp", true),
        ("IN.ZIP.PROGRESS.TABLE", true),
    ];
    for (name, overwrite) in cases {
        let f = fixture(&[
            file("first.bin", vec![1; 9000], CompressionMethod::Stored),
            file(name, vec![2; 9000], CompressionMethod::Stored),
        ]);
        let o = Options { zip: f.zip.clone(), dest: f._dir.path().to_path_buf(), overwrite };
        let before = fs::read(&f.zip).unwrap();
        let mut log = Vec::new();
        let r = run_rec(&o, &mut log);
        assert!(matches!(r, Err(EngineError::BadPath { .. })), "{name}: {r:?}");
        assert!(log.is_empty(), "{name}: {log:?}");
        assert_eq!(fs::read(&f.zip).unwrap(), before, "{name}");
        assert!(!journal_path(&f.zip).exists(), "{name}");
        assert!(!f._dir.path().join("first.bin").exists(), "{name}");
    }
}

#[test]
fn resume_refuses_foreign_file_at_resume_entry() {
    let f = fixture(&standard_items());
    if !sparse_ok(f._dir.path(), "resume_refuses_foreign_file_at_resume_entry") {
        return;
    }
    assert!(run_failing_at(&opts(&f), Step::Extracted(4)).is_err());
    assert_eq!(next_index(&f.zip), 4);
    fs::write(f.dest.join("middle.bin"), b"user data, not ours").unwrap();
    let zip_before = fs::read(&f.zip).unwrap();
    let journal_before = fs::read(journal_path(&f.zip)).unwrap();

    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert!(matches!(r, Err(EngineError::DestExists(_))), "{r:?}");
    assert!(log.is_empty(), "{log:?}");
    assert_eq!(fs::read(f.dest.join("middle.bin")).unwrap(), b"user data, not ours");
    assert_eq!(fs::read(&f.zip).unwrap(), zip_before, "nothing more may be punched");
    assert_eq!(fs::read(journal_path(&f.zip)).unwrap(), journal_before);
}

#[test]
fn fresh_start_refuses_existing_part_file() {
    let f = fixture(&standard_items());
    fs::create_dir_all(&f.dest).unwrap();
    let user = f.dest.join("middle.bin.zipshrink-part");
    fs::write(&user, b"precious").unwrap();
    let before = fs::read(&f.zip).unwrap();
    for overwrite in [false, true] {
        let mut log = Vec::new();
        let r = run_rec(&Options { overwrite, ..opts(&f) }, &mut log);
        match &r {
            Err(e @ EngineError::LeftoverTemp(p)) => {
                assert_eq!(p, &user);
                assert!(e.to_string().contains(&user.display().to_string()), "{e}");
            }
            _ => panic!("overwrite={overwrite}: {r:?}"),
        }
        assert!(log.is_empty());
        assert_eq!(fs::read(&user).unwrap(), b"precious");
        assert_eq!(fs::read(&f.zip).unwrap(), before);
        assert!(!journal_path(&f.zip).exists());
    }
}

#[test]
fn resume_refuses_foreign_part_file_of_later_entry() {
    let f = fixture(&standard_items());
    if !sparse_ok(f._dir.path(), "resume_refuses_foreign_part_file_of_later_entry") {
        return;
    }
    assert!(run_failing_at(&opts(&f), Step::Extracted(3)).is_err());
    let user = f.dest.join("last.bin.zipshrink-part");
    fs::write(&user, b"precious").unwrap();
    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert!(matches!(&r, Err(EngineError::LeftoverTemp(p)) if *p == user), "{r:?}");
    assert!(log.is_empty());
    assert_eq!(fs::read(&user).unwrap(), b"precious");
    assert_eq!(next_index(&f.zip), 3);
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(unix)]
#[test]
fn zip_given_by_symlink_is_protected() {
    let dir = tempfile::tempdir().unwrap();
    let (store, work) = (dir.path().join("store"), dir.path().join("work"));
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(&work).unwrap();
    let real = store.join("real.zip");
    write_zip(&real, &[
        file("first.bin", vec![1; 9000], CompressionMethod::Stored),
        file("in.zip", vec![2; 9000], CompressionMethod::Stored),
    ]);
    let link = work.join("in.zip");
    symlink(&real, &link);
    let before = fs::read(&real).unwrap();
    let o = Options { zip: link.clone(), dest: work.clone(), overwrite: true };
    let mut log = Vec::new();
    let r = run_rec(&o, &mut log);
    assert!(matches!(r, Err(EngineError::BadPath { .. })), "{r:?}");
    assert!(log.is_empty(), "{log:?}");
    assert_eq!(fs::read(&real).unwrap(), before);
    assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert!(!journal_path(&link).exists());
}

#[cfg(unix)]
#[test]
fn symlinked_dir_inside_dest_cannot_reach_zip_or_journal() {
    for (name, overwrite) in [("link/in.zip", true), ("link/in.zip.progress", false)] {
        let f = fixture(&[
            file("first.bin", vec![1; 9000], CompressionMethod::Stored),
            file(name, vec![2; 9000], CompressionMethod::Stored),
        ]);
        fs::create_dir_all(&f.dest).unwrap();
        symlink(f._dir.path(), &f.dest.join("link"));
        let before = fs::read(&f.zip).unwrap();
        let mut log = Vec::new();
        let r = run_rec(&Options { overwrite, ..opts(&f) }, &mut log);
        assert!(matches!(r, Err(EngineError::BadPath { .. })), "{name}: {r:?}");
        assert!(log.is_empty(), "{name}: {log:?}");
        assert_eq!(fs::read(&f.zip).unwrap(), before, "{name}");
        assert!(!journal_path(&f.zip).exists(), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn symlinked_subdirectory_cannot_redirect_extraction() {
    let f = fixture(&[
        file("first.bin", vec![1; 9000], CompressionMethod::Stored),
        file("sub/deep/x.bin", vec![2; 9000], CompressionMethod::Stored),
    ]);
    let elsewhere = f._dir.path().join("elsewhere");
    fs::create_dir_all(elsewhere.join("deep")).unwrap();
    fs::create_dir_all(&f.dest).unwrap();
    symlink(&elsewhere, &f.dest.join("sub"));
    for overwrite in [false, true] {
        let mut log = Vec::new();
        let r = run_rec(&Options { overwrite, ..opts(&f) }, &mut log);
        assert!(
            matches!(&r, Err(EngineError::BadPath { reason, .. }) if reason.contains("link")),
            "overwrite={overwrite}: {r:?}"
        );
        assert!(log.is_empty());
        assert!(read_tree(&elsewhere).values().all(|v| v.is_none()), "nothing written outside dest");
        assert!(!journal_path(&f.zip).exists());
        assert!(!f.dest.join("first.bin").exists());
    }
}

#[test]
fn resume_with_different_dest_is_refused() {
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "resume_with_different_dest_is_refused") {
        return;
    }
    assert!(run_failing_at(&opts(&f), Step::Punched(2)).is_err());
    let zip_before = fs::read(&f.zip).unwrap();
    let jp = journal_path(&f.zip);
    let journal_before = fs::read(&jp).unwrap();
    let tree_before = read_tree(&f.dest);

    let other = f._dir.path().join("elsewhere");
    let o = Options { zip: f.zip.clone(), dest: other.clone(), overwrite: false };
    let mut log = Vec::new();
    match run_rec(&o, &mut log) {
        Err(EngineError::DestMismatch { journal, given }) => {
            assert_eq!(journal, fs::canonicalize(&f.dest).unwrap().to_string_lossy());
            assert!(given.ends_with("elsewhere"), "{given}");
        }
        r => panic!("expected DestMismatch, got {r:?}"),
    }
    assert!(log.is_empty());
    assert!(!other.exists());
    assert_eq!(fs::read(&f.zip).unwrap(), zip_before);
    assert_eq!(fs::read(&jp).unwrap(), journal_before);
    assert_eq!(read_tree(&f.dest), tree_before);

    // The original destination still resumes fine.
    run_rec(&opts(&f), &mut Vec::new()).unwrap();
    assert_eq!(read_tree(&f.dest), expected_tree(&items));
}

#[test]
fn journal_records_canonical_dest() {
    let f = fixture(&standard_items());
    if !sparse_ok(f._dir.path(), "journal_records_canonical_dest") {
        return;
    }
    assert!(run_failing_at(&opts(&f), Step::Journaled(0)).is_err());
    let j = Journal::load(&journal_path(&f.zip)).unwrap().unwrap();
    assert_eq!(j.dest, fs::canonicalize(&f.dest).unwrap().to_string_lossy());
}

#[test]
fn file_appearing_at_target_mid_run_stops_after_earlier_entries_were_punched() {
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "file_appearing_at_target_mid_run_stops_after_earlier_entries_were_punched") {
        return;
    }
    let original = fs::read(&f.zip).unwrap();
    let target = f.dest.join("middle.bin"); // entry 4 in header order
    let st = platform();
    let r = run(&opts(&f), st.as_ref(), &mut |s| {
        if s == Step::Extracted(4) {
            fs::write(&target, b"appeared during extraction")?;
        }
        Ok(())
    });
    match r {
        Err(EngineError::DestExists(p)) => assert_eq!(p, target),
        r => panic!("expected DestExists, got {r:?}"),
    }
    let j = Journal::load(&journal_path(&f.zip)).unwrap().unwrap();
    assert_eq!(j.next_index, 4);
    assert!(j.punched_to > 0);
    assert!(part_files(&f.dest).is_empty());
    assert_eq!(fs::read(&target).unwrap(), b"appeared during extraction");
    let start = j.entries[4].header_start as usize;
    assert_eq!(fs::read(&f.zip).unwrap()[start..], original[start..], "unfinished entries intact");

    fs::remove_file(&target).unwrap();
    run_rec(&opts(&f), &mut Vec::new()).unwrap();
    assert_eq!(read_tree(&f.dest), expected_tree(&items));
}

#[test]
fn dest_ending_in_dot_or_space_is_refused_before_changes() {
    for name in ["out.", "out ", "out./sub", "sub/out .", "a. /out"] {
        let f = fixture(&standard_items());
        let dest = f._dir.path().join(name);
        let before = fs::read(&f.zip).unwrap();
        let o = Options { zip: f.zip.clone(), dest, overwrite: false };
        let mut log = Vec::new();
        let r = run_rec(&o, &mut log);
        assert!(matches!(&r, Err(EngineError::BadDest { .. })), "{name:?}: {r:?}");
        assert!(r.unwrap_err().to_string().contains(name.split('/').find(|c| c.ends_with(['.', ' '])).unwrap()));
        assert!(log.is_empty(), "{name:?}");
        assert_eq!(fs::read(&f.zip).unwrap(), before, "{name:?}");
        assert!(!journal_path(&f.zip).exists(), "{name:?}");
        let top = f._dir.path().join(name.split('/').next().unwrap());
        assert!(!top.exists(), "{name:?}: nothing may be created");
    }
    // `.` and `..` components are not names and stay allowed.
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "dest_ending_in_dot_or_space_is_refused_before_changes") {
        return;
    }
    let dest = f._dir.path().join("x").join("..").join(".").join("out");
    fs::create_dir(f._dir.path().join("x")).unwrap();
    run_rec(&Options { zip: f.zip.clone(), dest, overwrite: false }, &mut Vec::new()).unwrap();
    assert_eq!(read_tree(&f.dest), expected_tree(&items));
}

/// Asserts that `r` is a NameTooLong refusal and that nothing was changed.
fn assert_too_long_refused(f: &Fixture, before: &[u8], r: Result<Report, EngineError>, log: &[Step], ctx: &str) {
    assert!(matches!(r, Err(EngineError::NameTooLong(_))), "{ctx}: {r:?}");
    assert!(log.is_empty(), "{ctx}: {log:?}");
    assert_eq!(fs::read(&f.zip).unwrap(), before, "{ctx}: zip unchanged");
    assert!(!journal_path(&f.zip).exists(), "{ctx}: no journal");
    assert!(read_tree(&f.dest).is_empty(), "{ctx}: nothing extracted");
}

#[test]
fn entry_name_too_long_for_temp_name_is_refused_before_changes() {
    // The temp name adds ".zipshrink-part" (15): 240 + 15 = 255 fits, 241 does not.
    for len in [241usize, 245, 255, 256] {
        let name = format!("{}.bin", "n".repeat(len - 4));
        assert_eq!(name.len(), len);
        let f = fixture(&[
            file("first.bin", vec![1; 70_000], CompressionMethod::Stored),
            file(&name, vec![2; 9000], CompressionMethod::Stored),
        ]);
        let before = fs::read(&f.zip).unwrap();
        let mut log = Vec::new();
        let r = run_rec(&opts(&f), &mut log);
        assert_too_long_refused(&f, &before, r, &log, &format!("len {len}"));
    }
    // A directory component longer than 255 is refused too.
    let name = format!("{}/x.bin", "d".repeat(256));
    let f = fixture(&[
        file("first.bin", vec![1; 70_000], CompressionMethod::Stored),
        file(&name, vec![2; 9000], CompressionMethod::Stored),
    ]);
    let before = fs::read(&f.zip).unwrap();
    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert_too_long_refused(&f, &before, r, &log, "long dir");
}

#[test]
fn entry_name_of_240_characters_is_extracted() {
    let name = format!("{}.bin", "n".repeat(236));
    let items = [
        file("first.bin", vec![1; 70_000], CompressionMethod::Stored),
        file(&name, vec![2; 9000], CompressionMethod::Stored),
    ];
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "entry_name_of_240_characters_is_extracted") {
        return;
    }
    run_rec(&opts(&f), &mut Vec::new()).unwrap();
    assert_eq!(read_tree(&f.dest), expected_tree(&items));
}

#[test]
fn zip_name_too_long_for_progress_files_is_refused_before_changes() {
    let dir = tempfile::tempdir().unwrap();
    // 245 characters: the zip itself fits, "<zip>.progress.tmp" does not.
    let zip = dir.path().join(format!("{}.zip", "z".repeat(241)));
    write_zip(&zip, &standard_items());
    let f = Fixture { zip, dest: dir.path().join("out"), _dir: dir };
    let before = fs::read(&f.zip).unwrap();
    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert_too_long_refused(&f, &before, r, &log, "long zip name");
}

/// Platform storage whose `prepare` fails, as FSCTL_SET_SPARSE does on exFAT/FAT32.
struct PrepareFails(Box<dyn Storage>);

impl Storage for PrepareFails {
    fn supports_sparse(&self, path: &Path) -> io::Result<bool> {
        self.0.supports_sparse(path)
    }
    fn prepare(&self, _f: &fs::File) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    fn alloc_unit(&self, f: &fs::File) -> io::Result<u64> {
        self.0.alloc_unit(f)
    }
    fn punch(&self, f: &fs::File, start: u64, end: u64) -> io::Result<()> {
        self.0.punch(f, start, end)
    }
    fn allocated(&self, f: &fs::File) -> io::Result<u64> {
        self.0.allocated(f)
    }
}

#[test]
fn failing_prepare_is_refused_before_any_journal_exists() {
    let f = fixture(&standard_items());
    let before = fs::read(&f.zip).unwrap();
    let st = PrepareFails(platform());
    let mut log = Vec::new();
    let r = run(&opts(&f), &st, &mut |s| {
        log.push(s);
        Ok(())
    });
    assert!(matches!(r, Err(EngineError::SparseUnsupported(_))), "{r:?}");
    assert!(log.is_empty(), "{log:?}");
    assert_eq!(fs::read(&f.zip).unwrap(), before, "zip unchanged");
    let names: Vec<String> = fs::read_dir(f._dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["in.zip".to_string()], "no progress files, no destination");
}

#[test]
fn died_during_cleanup_finishes_on_rerun() {
    // (delete the table too?) Cleanup deletes the zip, then the table, then the state.
    for drop_table in [false, true] {
        let items = standard_items();
        let f = fixture(&items);
        if !sparse_ok(f._dir.path(), "died_during_cleanup_finishes_on_rerun") {
            return;
        }
        let last = STANDARD_ENTRIES - 1;
        assert!(run_failing_at(&opts(&f), Step::Punched(last)).is_err());
        assert_eq!(next_index(&f.zip), STANDARD_ENTRIES);
        fs::remove_file(&f.zip).unwrap();
        if drop_table {
            fs::remove_file(table_path(&f.zip)).unwrap();
        }
        let mut log = Vec::new();
        let rep = run_rec(&opts(&f), &mut log).unwrap();
        assert!(rep.resumed && log.is_empty(), "drop_table={drop_table}: {rep:?} {log:?}");
        assert_eq!(rep.entries, STANDARD_ENTRIES);
        assert!(!journal_path(&f.zip).exists() && !table_path(&f.zip).exists(), "drop_table={drop_table}");
        assert_eq!(read_tree(&f.dest), expected_tree(&items));
    }
}

#[test]
fn missing_table_with_zip_present_is_corrupt_and_changes_nothing() {
    let f = fixture(&standard_items());
    if !sparse_ok(f._dir.path(), "missing_table_with_zip_present_is_corrupt_and_changes_nothing") {
        return;
    }
    assert!(run_failing_at(&opts(&f), Step::Punched(2)).is_err());
    fs::remove_file(table_path(&f.zip)).unwrap();
    let zip_before = fs::read(&f.zip).unwrap();
    let state_before = fs::read(journal_path(&f.zip)).unwrap();
    let tree_before = read_tree(&f.dest);
    let mut log = Vec::new();
    let r = run_rec(&opts(&f), &mut log);
    assert!(matches!(r, Err(EngineError::Journal(JournalError::Corrupt))), "{r:?}");
    assert!(log.is_empty());
    assert_eq!(fs::read(&f.zip).unwrap(), zip_before);
    assert_eq!(fs::read(journal_path(&f.zip)).unwrap(), state_before);
    assert_eq!(read_tree(&f.dest), tree_before);
}

/// Platform storage that, at every punch, reads the durable journal state from
/// disk and records `(end, punched_to on disk)`.
struct JournalBeforePunch {
    inner: Box<dyn Storage>,
    jpath: PathBuf,
    punches: std::cell::RefCell<Vec<(u64, Option<u64>)>>,
}

impl Storage for JournalBeforePunch {
    fn supports_sparse(&self, path: &Path) -> io::Result<bool> {
        self.inner.supports_sparse(path)
    }
    fn prepare(&self, f: &fs::File) -> io::Result<()> {
        self.inner.prepare(f)
    }
    fn alloc_unit(&self, f: &fs::File) -> io::Result<u64> {
        self.inner.alloc_unit(f)
    }
    fn punch(&self, f: &fs::File, start: u64, end: u64) -> io::Result<()> {
        assert_eq!(start, 0);
        let on_disk = load_state(&self.jpath).unwrap().map(|s| s.punched_to);
        self.punches.borrow_mut().push((end, on_disk));
        self.inner.punch(f, start, end)
    }
    fn allocated(&self, f: &fs::File) -> io::Result<u64> {
        self.inner.allocated(f)
    }
}

#[test]
fn zip_bytes_are_released_only_after_the_journal_covers_them() {
    let items = standard_items();
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "zip_bytes_are_released_only_after_the_journal_covers_them") {
        return;
    }
    let st = JournalBeforePunch { inner: platform(), jpath: journal_path(&f.zip), punches: Default::default() };
    // A fresh run that stops after entry 5, then a resume (which re-punches first).
    let r = run(&opts(&f), &st, &mut |s| if s == Step::Punched(5) { Err(io::Error::other("stop")) } else { Ok(()) });
    assert!(r.is_err());
    run(&opts(&f), &st, &mut |_| Ok(())).unwrap();
    assert_eq!(read_tree(&f.dest), expected_tree(&items));

    let punches = st.punches.into_inner();
    assert!(punches.len() > STANDARD_ENTRIES, "{punches:?}");
    assert!(punches.iter().any(|&(end, _)| end > 0), "test must release something: {punches:?}");
    for &(end, on_disk) in &punches {
        let journaled = on_disk.unwrap_or(0);
        assert!(end <= journaled, "released [0, {end}) but the durable journal covers only {journaled}: {punches:?}");
    }
}

#[cfg(unix)]
#[test]
fn overwrite_never_replaces_an_output_of_this_run_through_another_name() {
    let a = Prng::new(5).bytes(70_000);
    let items = [
        file("a/x.bin", a.clone(), CompressionMethod::Stored),
        file("pad.bin", vec![7; 9000], CompressionMethod::Stored),
        file("b/x.bin", vec![9; 9000], CompressionMethod::Stored),
    ];
    let f = fixture(&items);
    if !sparse_ok(f._dir.path(), "overwrite_never_replaces_an_output_of_this_run_through_another_name") {
        return;
    }
    // After a/x.bin is finished and its zip bytes are released, "b" starts to
    // resolve to "a" (as a different spelling of one name does on NTFS).
    let (dest, st) = (f.dest.clone(), platform());
    let r = run(&Options { overwrite: true, ..opts(&f) }, st.as_ref(), &mut |s| {
        if s == Step::Punched(0) {
            symlink(&dest.join("a"), &dest.join("b"));
        }
        Ok(())
    });
    match r {
        Err(EngineError::DestExists(p)) => assert_eq!(p, f.dest.join("b/x.bin")),
        r => panic!("expected DestExists, got {r:?}"),
    }
    assert_eq!(fs::read(f.dest.join("a/x.bin")).unwrap(), a, "finished output must survive");
    assert_eq!(next_index(&f.zip), 2);
    assert!(!f.dest.join("a/x.bin.zipshrink-part").exists(), "temp must be removed");
}
