//! `zipshrink <zip> [tujuan] [--overwrite]`
//!
//! Exit codes: 0 success, 1 runtime error, 2 refusal (nothing was modified)
//! or invalid arguments. Messages go to stderr; progress and summary to stdout.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod menu;

use zipshrink::engine::{run, EngineError, Options, Step};
use zipshrink::journal::{journal_path, table_path, Journal, JournalError};
use zipshrink::preflight::preflight;
use zipshrink::storage::platform;

const USAGE: &str = "\
Pemakaian: zipshrink <file.zip> [folder-tujuan] [--overwrite]

Mengekstrak zip sambil melepas ruang disk dari bagian zip yang sudah selesai
diekstrak. Setelah selesai, file zip dihapus. Kalau proses terhenti, jalankan
perintah yang sama lagi untuk melanjutkan.

  folder-tujuan   bawaan: folder di samping zip, bernama seperti zip tanpa .zip
  --overwrite     timpa file yang sudah ada di folder tujuan
  --menu          mode menu klik kanan: minta konfirmasi (kecuali melanjutkan)
                  dan menahan jendela sampai Enter ditekan
  -h, --help      tampilkan bantuan ini

Uji zip dulu dengan `7z t file.zip`: zip dihancurkan selama ekstraksi.

Kode keluar: 0 berhasil; 1 terjadi kesalahan (kalau ekstraksi sudah dimulai,
jalankan lagi untuk melanjutkan, kecuali pesan menyebut zip rusak); 2 ditolak
sebelum zip diubah.";

const REFUSED: u8 = 2;
const FAILED: u8 = 1;

struct Args {
    zip: PathBuf,
    dest: Option<PathBuf>,
    overwrite: bool,
    /// Right-click menu mode: ask before starting, keep the window open at the end.
    interactive: bool,
}

enum Parsed {
    Run(Args),
    Help,
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Parsed, String> {
    let mut positional = Vec::new();
    let mut overwrite = false;
    let mut interactive = false;
    let mut options_done = false;
    for a in args {
        match a.to_str() {
            Some("--") if !options_done => options_done = true,
            Some("-h" | "--help") if !options_done => return Ok(Parsed::Help),
            Some("--overwrite") if !options_done => overwrite = true,
            Some("--menu") if !options_done => interactive = true,
            Some(s) if !options_done && s.starts_with('-') && s.len() > 1 => {
                return Err(format!("opsi tidak dikenal: {s}"));
            }
            _ => positional.push(PathBuf::from(a)),
        }
    }
    let mut it = positional.into_iter();
    let zip = it.next().ok_or("file zip belum disebutkan")?;
    let dest = it.next();
    if it.next().is_some() {
        return Err("terlalu banyak argumen".into());
    }
    Ok(Parsed::Run(Args { zip, dest, overwrite, interactive }))
}

/// Folder next to the zip named like the zip without `.zip` (any case);
/// `<name>-isi` when the name has no `.zip` extension, so it never equals the zip.
fn default_dest(zip: &Path) -> PathBuf {
    let has_zip_ext = zip.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    match zip.file_stem() {
        Some(stem) if has_zip_ext => zip.with_file_name(stem),
        _ => {
            let mut name = zip.file_name().map(OsString::from).unwrap_or_default();
            name.push("-isi");
            zip.with_file_name(name)
        }
    }
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// Bytes read from the start of the zip to detect whether a failed run changed it.
const HEAD_LEN: u64 = 64 * 1024;

fn read_head(zip: &Path) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    File::open(zip).ok()?.take(HEAD_LEN).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// Whether the extraction has started, judged from the state on disk (not
/// from the error): journal progress, an unreadable journal, or a changed
/// zip head all mean the zip may already be partly released.
fn work_started(zip: &Path, head_before: &Option<Vec<u8>>) -> bool {
    let progressed = match Journal::load(&journal_path(zip)) {
        Ok(None) => false,
        Ok(Some(j)) => j.next_index > 0 || j.punched_to > 0,
        Err(_) => true,
    };
    progressed || read_head(zip) != *head_before
}

/// Indonesian message for an engine error and whether the error is one of the
/// engine's up-front rejections (a refusal, exit 2, only if no work started).
fn describe(e: &EngineError, zip: &Path) -> (u8, String) {
    match e {
        EngineError::BadPath { name, reason } => {
            (REFUSED, format!("nama entri tidak aman {name:?}: {reason}"))
        }
        EngineError::DuplicateName(n) => (REFUSED, format!("nama entri ganda di dalam zip: {n}")),
        EngineError::DestExists(p) => (
            REFUSED,
            format!("sudah ada di tujuan: {} (pakai --overwrite untuk menimpa)", p.display()),
        ),
        EngineError::LeftoverTemp(p) => (
            REFUSED,
            format!(
                "file sementara {} menghalangi dan bukan dari ekstraksi ini; hapus lalu jalankan lagi",
                p.display()
            ),
        ),
        EngineError::Unsupported(m) => (REFUSED, format!("entri tidak didukung: {m}")),
        EngineError::ZipChanged => (
            REFUSED,
            format!(
                "zip sudah berubah sejak catatan progres {} ditulis",
                journal_path(zip).display()
            ),
        ),
        EngineError::DestMismatch { journal, given } => (
            REFUSED,
            format!(
                "catatan progres milik folder tujuan {journal}, bukan {given}; \
                 jalankan lagi dengan tujuan {journal}"
            ),
        ),
        EngineError::SparseUnsupported(e) => (
            REFUSED,
            format!(
                "volume tempat {} tidak bisa melepas sebagian file (sparse file; misalnya \
                 FAT32/exFAT): {e}. Pindahkan zip ke volume NTFS",
                zip.display()
            ),
        ),
        EngineError::NameTooLong(p) => (
            REFUSED,
            format!(
                "nama terlalu panjang untuk filesystem (maksimal 255 karakter per nama file atau \
                 folder, termasuk akhiran yang ditambahkan zipshrink seperti .zipshrink-part \
                 atau .progress.table.tmp): {}",
                p.display()
            ),
        ),
        EngineError::BadDest { path, reason } => (
            REFUSED,
            format!(
                "folder tujuan {} tidak bisa dipakai: {reason}. Sebutkan folder tujuan lain \
                 sebagai argumen kedua",
                path.display()
            ),
        ),
        EngineError::CrcMismatch { name, expected, actual } => (
            FAILED,
            format!(
                "entri {name:?} di dalam zip rusak: CRC tidak cocok \
                 (seharusnya {expected:08x}, didapat {actual:08x})"
            ),
        ),
        EngineError::EntryDamaged { name, reason } => {
            (FAILED, format!("entri {name:?} di dalam zip rusak dan tidak bisa dibaca: {reason}"))
        }
        EngineError::Io(e) => (FAILED, format!("kesalahan I/O: {e}")),
        EngineError::Zip(e) => (FAILED, format!("zip rusak atau tidak bisa dibaca: {e}")),
        EngineError::Journal(JournalError::Corrupt) => (
            FAILED,
            format!("catatan progres {} rusak", journal_path(zip).display()),
        ),
        EngineError::Journal(JournalError::OldFormat) => (
            FAILED,
            format!(
                "catatan progres {} dibuat oleh versi zipshrink yang lebih lama dan tidak bisa \
                 dibaca versi ini; lanjutkan dengan versi lama itu",
                journal_path(zip).display()
            ),
        ),
        EngineError::Journal(JournalError::Io(e)) => (
            FAILED,
            format!("kesalahan I/O pada catatan progres {}: {e}", journal_path(zip).display()),
        ),
    }
}

/// What the user can do about a failure once the extraction has started.
#[derive(PartialEq)]
enum Remedy {
    /// Fix the cause (disk full, file locked, ...) and run the same command again.
    Rerun,
    /// The zip itself is damaged: running again hits the same entry.
    ZipDamaged,
    /// The progress files cannot be used: running again cannot continue.
    JournalUnusable,
    /// The message already says what to do.
    InMessage,
}

fn remedy(e: &EngineError) -> Remedy {
    match e {
        // Reading the zip failed (locked, network share): may pass next time.
        EngineError::Zip(zip::result::ZipError::Io(_)) => Remedy::Rerun,
        EngineError::CrcMismatch { .. } | EngineError::EntryDamaged { .. } | EngineError::Zip(_) => {
            Remedy::ZipDamaged
        }
        EngineError::Journal(JournalError::Corrupt | JournalError::OldFormat) => Remedy::JournalUnusable,
        EngineError::DestMismatch { .. } => Remedy::InMessage,
        _ => Remedy::Rerun,
    }
}

/// Help for a damaged zip. `started`: part of the zip may already be released.
fn damaged_help(zip: &Path, dest: &Path, started: bool) -> String {
    let (j, t) = (journal_path(zip), table_path(zip));
    if !started {
        return format!(
            "Zip ini rusak, jadi zipshrink tidak bisa mengekstraknya; mencoba lagi akan \
             berhenti di entri yang sama. Zip belum diubah sama sekali: file {} dan {} \
             boleh dihapus. Periksa zip dengan `7z t` dan lihat bagian \"Pemulihan\" di \
             README (7-Zip atau modul zipfile Python mungkin masih bisa mengambil entri lain).",
            j.display(),
            t.display()
        );
    }
    format!(
        "Zip ini rusak, jadi ekstraksi tidak bisa diselesaikan dengan zipshrink; mencoba \
         lagi akan berhenti di entri yang sama.\n\
         Entri yang sudah selesai aman di {}.\n\
         Entri yang belum selesai mungkin masih bisa diekstrak dari zip yang sudah \
         sebagian dilepas ini dengan alat lain, misalnya 7-Zip atau modul zipfile Python.\n\
         Jangan hapus zip, {} atau {} sebelum Anda yakin. Lihat bagian \"Pemulihan\" di README.",
        dest.display(),
        j.display(),
        t.display()
    )
}

/// Waits for Enter so a window opened by the right-click menu stays readable.
fn pause() {
    println!();
    print!("Tekan Enter untuk menutup jendela ini...");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
}

/// Asks whether to start; only an explicit y/Y/ya continues.
fn confirm(zip: &Path, dest: &Path) -> bool {
    println!();
    println!("File : {}", zip.display());
    println!("Hasil: {}", dest.display());
    println!();
    println!("PERINGATAN: zip ini dihancurkan bertahap selama ekstraksi dan dihapus di akhir.");
    println!("Simpan salinan kalau zip ini penting.");
    println!();
    print!("Lanjutkan? [y/N] ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_lowercase().as_str(), "y" | "ya")
}

fn main() -> ExitCode {
    // Klik dua kali pada exe: tampilkan menu alat.
    if std::env::args_os().len() == 1 && menu::launched_by_double_click() {
        return menu::run();
    }
    // Dipanggil dari Settings > Apps.
    if std::env::args_os().len() == 2 && std::env::args_os().nth(1).is_some_and(|a| a == "--uninstall") {
        return menu::uninstall_cli();
    }
    let args = match parse_args(std::env::args_os().skip(1)) {
        Ok(Parsed::Run(a)) => a,
        Ok(Parsed::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("zipshrink: {msg}\n\n{USAGE}");
            return ExitCode::from(REFUSED);
        }
    };
    let interactive = args.interactive;
    let code = cli(args);
    if interactive {
        pause();
    }
    code
}

fn cli(args: Args) -> ExitCode {
    let st = platform();
    if let Err(r) = preflight(&args.zip, st.as_ref()) {
        eprintln!("zipshrink: {r}");
        return ExitCode::from(REFUSED);
    }

    let dest = args.dest.clone().unwrap_or_else(|| default_dest(&args.zip));
    let resuming = journal_path(&args.zip).exists();
    if args.interactive && !resuming && !confirm(&args.zip, &dest) {
        println!("Dibatalkan. Zip tidak diubah.");
        return ExitCode::from(REFUSED);
    }
    let mut out = io::stdout();
    if resuming {
        let _ = writeln!(out, "melanjutkan dari catatan sebelumnya ke {}", dest.display());
    }
    // Reads only the central directory; the head may already be punched.
    let total = File::open(&args.zip)
        .ok()
        .and_then(|f| zip::ZipArchive::new(f).ok())
        .map(|a| a.len());

    let head_before = read_head(&args.zip);
    let opts = Options { zip: args.zip.clone(), dest: dest.clone(), overwrite: args.overwrite };
    let mut done = 0usize;
    // Output errors are ignored: they must not abort the extraction.
    let mut hook = |s: Step| -> io::Result<()> {
        if let Step::Punched(i) = s {
            done += 1;
            let _ = match total {
                Some(n) => writeln!(out, "[{}/{n}] entri selesai", i + 1),
                None => writeln!(out, "[{}] entri selesai", i + 1),
            };
            let _ = out.flush();
        }
        Ok(())
    };
    match run(&opts, st.as_ref(), &mut hook) {
        Ok(rep) => {
            let mut out = io::stdout();
            let _ = writeln!(
                out,
                "Selesai: {done} entri diekstrak pada proses ini (total {} entri) ke {}.",
                rep.entries,
                dest.display()
            );
            let _ = writeln!(out, "Ruang yang dikembalikan selama ekstraksi: {}.", human(rep.reclaimed_bytes));
            if rep.resumed {
                let _ = writeln!(out, "Proses ini melanjutkan ekstraksi sebelumnya.");
            }
            let _ = writeln!(out, "File zip dan catatan progres sudah dihapus.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            let (kind, msg) = describe(&e, &args.zip);
            eprintln!("zipshrink: {msg}");
            let started = work_started(&args.zip, &head_before);
            if kind == REFUSED && !started {
                return ExitCode::from(REFUSED);
            }
            match remedy(&e) {
                Remedy::Rerun => eprintln!(
                    "Ekstraksi belum selesai. Atasi masalahnya, lalu jalankan perintah yang sama lagi untuk melanjutkan."
                ),
                Remedy::ZipDamaged => eprintln!("{}", damaged_help(&args.zip, &dest, started)),
                Remedy::JournalUnusable => eprintln!(
                    "Catatan progres tidak bisa dipakai, jadi ekstraksi tidak bisa dilanjutkan \
                     dengan zipshrink. Entri yang sudah selesai aman di {}. Lihat bagian \
                     \"Pemulihan\" di README; jangan hapus zip sebelum Anda yakin.",
                    dest.display()
                ),
                Remedy::InMessage => {}
            }
            ExitCode::from(FAILED)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dest_strips_zip_extension() {
        assert_eq!(default_dest(Path::new("d/a.zip")), PathBuf::from("d/a"));
        assert_eq!(default_dest(Path::new("A.ZiP")), PathBuf::from("A"));
        assert_eq!(default_dest(Path::new("d/a.tar.zip")), PathBuf::from("d/a.tar"));
        assert_eq!(default_dest(Path::new("d/archive")), PathBuf::from("d/archive-isi"));
        assert_eq!(default_dest(Path::new("d/.zip")), PathBuf::from("d/.zip-isi"));
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human(0), "0 B");
        assert_eq!(human(1023), "1023 B");
        assert_eq!(human(1536), "1.5 KiB");
        assert_eq!(human(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }

    fn parse(v: &[&str]) -> Result<Parsed, String> {
        parse_args(v.iter().map(OsString::from))
    }

    #[test]
    fn args() {
        let Ok(Parsed::Run(a)) = parse(&["x.zip", "--overwrite", "out"]) else { panic!() };
        assert_eq!((a.zip, a.dest, a.overwrite), ("x.zip".into(), Some("out".into()), true));
        let Ok(Parsed::Run(a)) = parse(&["--", "-x.zip"]) else { panic!() };
        assert_eq!(a.zip, PathBuf::from("-x.zip"));
        assert!(matches!(parse(&["x.zip", "--help"]), Ok(Parsed::Help)));
        assert!(parse(&[]).is_err());
        assert!(parse(&["a", "b", "c"]).is_err());
        assert!(parse(&["a", "-f"]).is_err());
        let Ok(Parsed::Run(a)) = parse(&["--menu", "x.zip"]) else { panic!() };
        assert!(a.interactive && !a.overwrite);
    }
}
