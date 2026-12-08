//! End-to-end tests of the `zipshrink` binary.

mod common;

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Output};

use common::*;
use zip::unstable::write::FileOptionsExt;
use zip::write::SimpleFileOptions;
use zipshrink::engine::{run, Options, Step};
use zipshrink::journal::journal_path;
use zipshrink::storage::platform;

fn zipshrink(args: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zipshrink")).args(args).output().unwrap()
}

fn zipshrink_str(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zipshrink")).args(args).output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Asserts a refusal: exit code 2, the zip's bytes unchanged, no journal, no destination.
fn assert_refused(o: &Output, zip: &Path, before: &[u8], dest: &Path) {
    assert_eq!(o.status.code(), Some(2), "stdout: {}\nstderr: {}", stdout(o), stderr(o));
    assert!(!stderr(o).trim().is_empty(), "a message is expected on stderr");
    assert_eq!(fs::read(zip).unwrap(), before, "zip must be unchanged");
    assert!(!journal_path(zip).exists(), "no journal may be created");
    assert!(!dest.exists(), "nothing may be extracted");
}

#[test]
fn normal_zip_is_extracted_to_default_dest() {
    let items = standard_items();
    let dir = tempfile::tempdir().unwrap();
    if !sparse_ok(dir.path(), "normal_zip_is_extracted_to_default_dest") {
        return;
    }
    let zip = dir.path().join("in.zip");
    write_zip(&zip, &items);

    let o = zipshrink(&[&zip]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    let dest = dir.path().join("in");
    assert_eq!(read_tree(&dest), expected_tree(&items));
    assert!(!zip.exists(), "zip must be deleted");
    assert!(!journal_path(&zip).exists(), "journal must be deleted");
    let out = stdout(&o);
    assert!(out.contains(&format!("[1/{STANDARD_ENTRIES}]")), "{out}");
    assert!(out.contains(&format!("[{STANDARD_ENTRIES}/{STANDARD_ENTRIES}]")), "{out}");
    assert!(out.contains("dikembalikan"), "summary mentions reclaimed space: {out}");
}

#[test]
fn explicit_dest_and_uppercase_extension() {
    let items = standard_items();
    let dir = tempfile::tempdir().unwrap();
    if !sparse_ok(dir.path(), "explicit_dest_and_uppercase_extension") {
        return;
    }
    let zip = dir.path().join("Data.ZIP");
    write_zip(&zip, &items);
    let o = zipshrink(&[&zip]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    assert_eq!(read_tree(&dir.path().join("Data")), expected_tree(&items));

    write_zip(&zip, &items);
    let dest = dir.path().join("sub").join("target");
    let o = zipshrink(&[&zip, &dest]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    assert_eq!(read_tree(&dest), expected_tree(&items));
}

#[test]
fn zip_without_zip_extension_does_not_target_itself() {
    let items = standard_items();
    let dir = tempfile::tempdir().unwrap();
    if !sparse_ok(dir.path(), "zip_without_zip_extension_does_not_target_itself") {
        return;
    }
    let zip = dir.path().join("archive");
    write_zip(&zip, &items);
    let o = zipshrink(&[&zip]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    assert_eq!(read_tree(&dir.path().join("archive-isi")), expected_tree(&items));
}

#[test]
fn encrypted_zip_is_refused_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("secret.zip");
    {
        let mut w = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
        w.start_file("plain.txt", SimpleFileOptions::default()).unwrap();
        w.write_all(b"not secret").unwrap();
        let enc = SimpleFileOptions::default().with_deprecated_encryption(b"pw").unwrap();
        w.start_file("hidden.txt", enc).unwrap();
        w.write_all(b"secret data").unwrap();
        w.finish().unwrap();
    }
    let before = fs::read(&zip).unwrap();
    let o = zipshrink(&[&zip]);
    assert_refused(&o, &zip, &before, &dir.path().join("secret"));
    assert!(stderr(&o).contains("terenkripsi"), "{}", stderr(&o));
    assert!(stderr(&o).contains("hidden.txt"), "{}", stderr(&o));
}

#[cfg(unix)]
#[test]
fn read_only_zip_is_refused_unchanged() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("ro.zip");
    write_zip(&zip, &standard_items());
    fs::set_permissions(&zip, fs::Permissions::from_mode(0o444)).unwrap();
    let before = fs::read(&zip).unwrap();
    let o = zipshrink(&[&zip]);
    assert_refused(&o, &zip, &before, &dir.path().join("ro"));
    assert!(stderr(&o).contains("read-only"), "{}", stderr(&o));
}

/// Offset of the (last) end-of-central-directory record.
fn eocd_offset(bytes: &[u8]) -> usize {
    bytes.windows(4).rposition(|w| w == b"PK\x05\x06").unwrap()
}

#[test]
fn split_zip_is_refused_unchanged() {
    // EOCD + 4: number of this disk; EOCD + 6: disk where the central directory starts.
    for field in [4usize, 6] {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("split.zip");
        write_zip(&zip, &standard_items());
        let mut bytes = fs::read(&zip).unwrap();
        let at = eocd_offset(&bytes) + field;
        bytes[at] = 1;
        fs::write(&zip, &bytes).unwrap();

        let o = zipshrink(&[&zip]);
        assert_refused(&o, &zip, &bytes, &dir.path().join("split"));
        assert!(stderr(&o).contains("terpecah"), "field {field}: {}", stderr(&o));
    }
}

#[test]
fn missing_zip_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("nope.zip");
    let o = zipshrink(&[&zip]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("nope.zip"), "{}", stderr(&o));
    assert!(!dir.path().join("nope").exists());
}

#[test]
fn directory_instead_of_zip_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let o = zipshrink(&[dir.path()]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
}

#[test]
fn not_a_zip_is_refused_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("junk.zip");
    let before = vec![7u8; 5000];
    fs::write(&zip, &before).unwrap();
    let o = zipshrink(&[&zip]);
    assert_refused(&o, &zip, &before, &dir.path().join("junk"));
}

#[test]
fn missing_arguments_print_usage() {
    let o = zipshrink_str(&[]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("Pemakaian"), "{}", stderr(&o));
}

#[test]
fn unknown_option_and_extra_arguments_are_refused() {
    for args in [&["a.zip", "--paksa"][..], &["a.zip", "b", "c"][..]] {
        let o = zipshrink_str(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert!(stderr(&o).contains("Pemakaian"), "{args:?}: {}", stderr(&o));
    }
}

#[test]
fn help_prints_usage_to_stdout() {
    for flag in ["-h", "--help"] {
        let o = zipshrink_str(&[flag]);
        assert_eq!(o.status.code(), Some(0));
        assert!(stdout(&o).contains("Pemakaian"), "{}", stdout(&o));
        assert!(stdout(&o).contains("--overwrite"), "{}", stdout(&o));
    }
}

#[test]
fn existing_destination_file_is_refused_and_overwrite_replaces_it() {
    let items = standard_items();
    let dir = tempfile::tempdir().unwrap();
    if !sparse_ok(dir.path(), "existing_destination_file_is_refused_and_overwrite_replaces_it") {
        return;
    }
    let zip = dir.path().join("in.zip");
    write_zip(&zip, &items);
    let dest = dir.path().join("in");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("first.bin"), b"user file").unwrap();
    let before = fs::read(&zip).unwrap();

    let o = zipshrink(&[&zip]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("first.bin"), "{}", stderr(&o));
    assert_eq!(fs::read(&zip).unwrap(), before);
    assert!(!journal_path(&zip).exists());
    assert_eq!(fs::read(dest.join("first.bin")).unwrap(), b"user file");

    let o = zipshrink_str(&[zip.to_str().unwrap(), "--overwrite"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(read_tree(&dest), expected_tree(&items));
}

/// Runs the engine as a library and "crashes" it right after entry `i` was punched.
fn crash_after_punch(zip: &Path, dest: &Path, i: usize) {
    let st = platform();
    let opts = Options { zip: zip.to_path_buf(), dest: dest.to_path_buf(), overwrite: false };
    let r = run(&opts, st.as_ref(), &mut |s| {
        if s == Step::Punched(i) {
            Err(io::Error::other("simulated crash"))
        } else {
            Ok(())
        }
    });
    assert!(r.is_err());
    assert!(journal_path(zip).exists());
}

#[test]
fn resume_after_crash_finishes_with_binary() {
    let items = standard_items();
    let dir = tempfile::tempdir().unwrap();
    if !sparse_ok(dir.path(), "resume_after_crash_finishes_with_binary") {
        return;
    }
    let zip = dir.path().join("in.zip");
    write_zip(&zip, &items);
    let dest = dir.path().join("in");
    crash_after_punch(&zip, &dest, 3);
    // The head of the zip is now punched (zeros); preflight must not parse it.
    // The released prefix spans at least one 64 KiB unit, so this holds on NTFS too.
    let j = zipshrink::journal::Journal::load(&journal_path(&zip)).unwrap().unwrap();
    assert!(j.punched_to >= 64 * 1024, "fixture must release a whole 64 KiB unit: {}", j.punched_to);
    assert_eq!(&fs::read(&zip).unwrap()[..4], &[0, 0, 0, 0]);

    let o = zipshrink(&[&zip]);
    assert_eq!(o.status.code(), Some(0), "stdout: {}\nstderr: {}", stdout(&o), stderr(&o));
    let out = stdout(&o);
    assert!(out.contains("melanjutkan dari catatan sebelumnya"), "{out}");
    assert!(out.contains(&format!("[5/{STANDARD_ENTRIES}]")), "{out}");
    assert!(!out.contains(&format!("[4/{STANDARD_ENTRIES}]")), "finished entries are not repeated: {out}");
    assert_eq!(read_tree(&dest), expected_tree(&items));
    assert!(!zip.exists());
    assert!(!journal_path(&zip).exists());
}

/// Library run that fails right after `at`, leaving a journal behind.
fn crash_at(zip: &Path, dest: &Path, at: Step) {
    let st = platform();
    let opts = Options { zip: zip.to_path_buf(), dest: dest.to_path_buf(), overwrite: false };
    let r = run(&opts, st.as_ref(), &mut |s| {
        if s == at {
            Err(io::Error::other("simulated crash"))
        } else {
            Ok(())
        }
    });
    assert!(r.is_err());
    assert!(journal_path(zip).exists());
}

const RESUME_HINT: &str = "jalankan perintah yang sama lagi untuk melanjutkan";

#[test]
fn resume_with_different_dest_fails_and_names_journal_dest() {
    let items = standard_items();
    let dir = tempfile::tempdir().unwrap();
    if !sparse_ok(dir.path(), "resume_with_different_dest_fails_and_names_journal_dest") {
        return;
    }
    let zip = dir.path().join("in.zip");
    write_zip(&zip, &items);
    let dest = dir.path().join("in");
    crash_after_punch(&zip, &dest, 3);
    let zip_before = fs::read(&zip).unwrap();
    let journal_before = fs::read(journal_path(&zip)).unwrap();
    let tree_before = read_tree(&dest);

    let other = dir.path().join("other");
    let o = zipshrink(&[&zip, &other]);
    // The zip is already partly released, so this is not "nothing was changed".
    assert_eq!(o.status.code(), Some(1), "stdout: {}\nstderr: {}", stdout(&o), stderr(&o));
    let canon = fs::canonicalize(&dest).unwrap();
    let err = stderr(&o);
    assert!(err.contains(&format!("jalankan lagi dengan tujuan {}", canon.display())), "{err}");
    assert!(!err.contains("Tidak ada yang diubah"), "{err}");
    assert!(!other.exists(), "nothing may be extracted elsewhere");
    assert_eq!(fs::read(&zip).unwrap(), zip_before);
    assert_eq!(fs::read(journal_path(&zip)).unwrap(), journal_before);
    assert_eq!(read_tree(&dest), tree_before);
}

#[test]
fn different_dest_before_any_progress_is_a_refusal() {
    let dir = tempfile::tempdir().unwrap();
    if !sparse_ok(dir.path(), "different_dest_before_any_progress_is_a_refusal") {
        return;
    }
    let zip = dir.path().join("in.zip");
    write_zip(&zip, &standard_items());
    crash_at(&zip, &dir.path().join("in"), Step::Extracted(0));
    let j = zipshrink::journal::Journal::load(&journal_path(&zip)).unwrap().unwrap();
    assert_eq!((j.next_index, j.punched_to), (0, 0));
    let zip_before = fs::read(&zip).unwrap();

    let other = dir.path().join("other");
    let o = zipshrink(&[&zip, &other]);
    assert_eq!(o.status.code(), Some(2), "stderr: {}", stderr(&o));
    assert!(stderr(&o).contains("jalankan lagi dengan tujuan"), "{}", stderr(&o));
    assert_eq!(fs::read(&zip).unwrap(), zip_before);
    assert!(!other.exists());
}

#[test]
fn dest_file_blocking_a_resume_is_an_error_with_resume_hint() {
    let items = standard_items();
    let dir = tempfile::tempdir().unwrap();
    if !sparse_ok(dir.path(), "dest_file_blocking_a_resume_is_an_error_with_resume_hint") {
        return;
    }
    let zip = dir.path().join("in.zip");
    write_zip(&zip, &items);
    let original = fs::read(&zip).unwrap();
    let dest = dir.path().join("in");
    crash_after_punch(&zip, &dest, 3);
    // Appears between the runs at an entry (k = 9, last.bin) not yet extracted.
    fs::write(dest.join("last.bin"), b"user file").unwrap();
    let journal_before = fs::read(journal_path(&zip)).unwrap();
    let j = zipshrink::journal::Journal::load(&journal_path(&zip)).unwrap().unwrap();
    assert_eq!(j.next_index, 4);

    let o = zipshrink(&[&zip]);
    assert_eq!(o.status.code(), Some(1), "stdout: {}\nstderr: {}", stdout(&o), stderr(&o));
    let err = stderr(&o);
    assert!(err.contains("last.bin"), "{err}");
    assert!(err.contains(RESUME_HINT), "{err}");
    assert!(!err.contains("Tidak ada yang diubah"), "{err}");
    assert_eq!(fs::read(journal_path(&zip)).unwrap(), journal_before);
    let start = j.entries[4].header_start as usize;
    assert_eq!(fs::read(&zip).unwrap()[start..], original[start..], "unfinished entries intact");
    assert_eq!(fs::read(dest.join("last.bin")).unwrap(), b"user file");

    // Following the hint works.
    fs::remove_file(dest.join("last.bin")).unwrap();
    let o = zipshrink(&[&zip]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    assert_eq!(read_tree(&dest), expected_tree(&items));
    assert!(!zip.exists());
}

#[test]
fn default_dest_ending_in_dot_is_refused_with_hint() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a..zip"); // default destination would be "a."
    write_zip(&zip, &standard_items());
    let before = fs::read(&zip).unwrap();
    let o = zipshrink(&[&zip]);
    assert_refused(&o, &zip, &before, &dir.path().join("a."));
    let err = stderr(&o);
    assert!(err.contains("argumen kedua"), "{err}");
    assert!(err.contains("\"a.\""), "{err}");
}

/// Corrupts entry `name` of the zip at `zip`: for "middle.bin" a byte of its
/// STORED data is flipped (CRC mismatch); otherwise the first DEFLATE block
/// header of `name` is made invalid (decompression error).
fn damage_entry(zip: &Path, name: &str) {
    let mut bytes = fs::read(zip).unwrap();
    if name == "middle.bin" {
        let pos = bytes.windows(MARKER.len()).position(|w| w == MARKER).unwrap();
        bytes[pos + 3] ^= 0xFF;
    } else {
        let a = zip::ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
        let hs = a.by_index_data(a.index_for_name(name).unwrap()).unwrap().header_start() as usize;
        let name_len = u16::from_le_bytes([bytes[hs + 26], bytes[hs + 27]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[hs + 28], bytes[hs + 29]]) as usize;
        bytes[hs + 30 + name_len + extra_len] = 0xFF;
    }
    fs::write(zip, &bytes).unwrap();
}

#[test]
fn damaged_entry_midway_explains_rerun_cannot_help() {
    // middle.bin: CRC mismatch; late/child.bin: corrupt DEFLATE data.
    for name in ["middle.bin", "late/child.bin"] {
        let items = standard_items();
        let dir = tempfile::tempdir().unwrap();
        if !sparse_ok(dir.path(), "damaged_entry_midway_explains_rerun_cannot_help") {
            return;
        }
        let zip = dir.path().join("in.zip");
        write_zip(&zip, &items);
        damage_entry(&zip, name);

        let o = zipshrink(&[&zip]);
        assert_eq!(o.status.code(), Some(1), "{name}: stdout: {}\nstderr: {}", stdout(&o), stderr(&o));
        let err = stderr(&o);
        assert!(err.contains(&format!("{name:?}")) && err.contains("rusak"), "{name}: {err}");
        assert!(err.contains("7-Zip") && err.contains("zipfile"), "{name}: {err}");
        assert!(err.contains("Pemulihan"), "{name}: {err}");
        assert!(!err.contains(RESUME_HINT), "{name}: rerunning is not the remedy: {err}");
        assert!(!err.contains("Atasi masalahnya"), "{name}: {err}");
        // Finished entries are in place; the zip and its progress files are kept.
        assert_eq!(fs::read(dir.path().join("in/first.bin")).unwrap().len(), FIRST_LEN, "{name}");
        assert!(zip.exists() && journal_path(&zip).exists(), "{name}");
    }
}
