//! Installer + menu alat. Muncul kalau zipshrink.exe dibuka dengan klik dua
//! kali (tanpa argumen, dan jendela konsolnya dimiliki proses ini sendiri).
//!
//! Pemasangan (Windows, hanya untuk akun ini, tanpa admin): menyalin exe ke
//! `%LOCALAPPDATA%\Programs\zipshrink`, memasang menu klik kanan untuk .zip,
//! pintasan Start Menu, dan entri Settings > Apps untuk mencopot.
//! Mengekstrak berarti menjalankan `zipshrink --menu <zip>` lagi.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode};

const USAGE_HINT: &str = "Zip dihancurkan bertahap selama ekstraksi dan dihapus di akhir. \
Kalau proses terhenti, pilih zip yang sama lagi untuk melanjutkan.";

/// True when this process alone owns its console window, i.e. it was opened
/// by a double click (a shell or a test harness shares its console).
#[cfg(windows)]
pub fn launched_by_double_click() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    let mut ids = [0u32; 2];
    // SAFETY: `ids` is writable for 2 u32 and the length passed matches.
    let n = unsafe { GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) };
    n == 1
}

#[cfg(not(windows))]
pub fn launched_by_double_click() -> bool {
    false
}

fn read_line() -> String {
    let mut s = String::new();
    let _ = io::stdin().read_line(&mut s);
    s.trim().to_string()
}

fn prompt(text: &str) -> String {
    print!("{text}");
    let _ = io::stdout().flush();
    read_line()
}

fn wait_enter(text: &str) {
    let _ = prompt(text);
}

/// Asks for a zip: the Windows file dialog, or a typed path as a fallback.
fn pick_zip() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
            Add-Type -AssemblyName System.Windows.Forms; \
            $d = New-Object System.Windows.Forms.OpenFileDialog; \
            $d.Title = 'Pilih file zip'; \
            $d.Filter = 'File zip (*.zip)|*.zip|Semua file (*.*)|*.*'; \
            if ($d.ShowDialog() -eq 'OK') { [Console]::Out.Write($d.FileName) }";
        if let Ok(o) = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", script])
            .output()
        {
            if o.status.success() {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                return if s.is_empty() { None } else { Some(PathBuf::from(s)) };
            }
        }
    }
    let s = prompt("Ketik atau tempel lokasi file zip (kosong = batal): ");
    let s = s.trim_matches('"').trim().to_string();
    if s.is_empty() { None } else { Some(PathBuf::from(s)) }
}

fn extract() {
    println!("{USAGE_HINT}\n");
    let Some(zip) = pick_zip() else {
        println!("Dibatalkan.");
        return;
    };
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            println!("Tidak bisa menemukan zipshrink.exe: {e}");
            return;
        }
    };
    // The child asks for confirmation (unless resuming) and pauses itself.
    if let Err(e) = Command::new(exe).arg("--menu").arg(&zip).status() {
        println!("Gagal menjalankan zipshrink: {e}");
    }
}

// ---------------------------------------------------------------- Windows --

#[cfg(windows)]
mod platform {
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const MENU_KEY: &str = r"HKCU\Software\Classes\SystemFileAssociations\.zip\shell\zipshrink";
    const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\zipshrink";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn env_path(name: &str) -> Option<PathBuf> {
        std::env::var_os(name).map(PathBuf::from)
    }

    pub fn install_dir() -> Option<PathBuf> {
        Some(env_path("LOCALAPPDATA")?.join("Programs").join("zipshrink"))
    }

    fn shortcut_path() -> Option<PathBuf> {
        Some(env_path("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs\zipshrink.lnk"))
    }

    fn same(a: &Path, b: &Path) -> bool {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    }

    /// Whether the running exe is the installed copy.
    pub fn running_installed() -> bool {
        match (std::env::current_exe(), install_dir()) {
            (Ok(me), Some(d)) => same(&me, &d.join("zipshrink.exe")),
            _ => false,
        }
    }

    fn reg(args: &[&str]) -> bool {
        Command::new("reg").args(args).output().map(|o| o.status.success()).unwrap_or(false)
    }

    fn ps_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }

    pub fn install() -> Result<String, String> {
        let dir = install_dir().ok_or("variabel LOCALAPPDATA tidak ada")?;
        let target = dir.join("zipshrink.exe");
        let me = std::env::current_exe().map_err(|e| format!("lokasi exe tidak diketahui: {e}"))?;
        fs::create_dir_all(&dir).map_err(|e| format!("tidak bisa membuat {}: {e}", dir.display()))?;
        if !same(&me, &target) {
            fs::copy(&me, &target).map_err(|e| format!("tidak bisa menyalin ke {}: {e}", target.display()))?;
        }
        let exe = target.display().to_string();
        let dir_s = dir.display().to_string();

        let command_key = format!("{MENU_KEY}\\command");
        let ok = reg(&["add", MENU_KEY, "/ve", "/d", "Ekstrak hemat ruang (zipshrink)", "/f"])
            && reg(&["add", MENU_KEY, "/v", "Icon", "/d", &format!("\"{exe}\""), "/f"])
            && reg(&["add", &command_key, "/ve", "/d", &format!("\"{exe}\" --menu \"%1\""), "/f"]);
        if !ok {
            return Err("gagal menulis menu klik kanan ke registry".into());
        }

        let uninstall = format!("\"{exe}\" --uninstall");
        let ok = reg(&["add", UNINSTALL_KEY, "/v", "DisplayName", "/d", "zipshrink", "/f"])
            && reg(&["add", UNINSTALL_KEY, "/v", "DisplayVersion", "/d", env!("CARGO_PKG_VERSION"), "/f"])
            && reg(&["add", UNINSTALL_KEY, "/v", "InstallLocation", "/d", &dir_s, "/f"])
            && reg(&["add", UNINSTALL_KEY, "/v", "DisplayIcon", "/d", &exe, "/f"])
            && reg(&["add", UNINSTALL_KEY, "/v", "UninstallString", "/d", &uninstall, "/f"])
            && reg(&["add", UNINSTALL_KEY, "/v", "NoModify", "/t", "REG_DWORD", "/d", "1", "/f"])
            && reg(&["add", UNINSTALL_KEY, "/v", "NoRepair", "/t", "REG_DWORD", "/d", "1", "/f"]);
        if !ok {
            return Err("gagal mendaftarkan di Settings > Apps".into());
        }

        let mut note = String::new();
        if let Some(lnk) = shortcut_path() {
            let script = format!(
                "$s = (New-Object -ComObject WScript.Shell).CreateShortcut({}); \
                 $s.TargetPath = {}; $s.WorkingDirectory = {}; $s.Save()",
                ps_quote(&lnk.display().to_string()),
                ps_quote(&exe),
                ps_quote(&dir_s)
            );
            let made = Command::new("powershell")
                .args(["-NoProfile", "-Command", &script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if !made {
                note.push_str("\n(Pintasan Start Menu gagal dibuat; tidak masalah, sisanya sudah terpasang.)");
            }
        }
        Ok(format!("Terpasang di {exe}{note}"))
    }

    pub fn uninstall() -> Result<String, String> {
        let _ = reg(&["delete", MENU_KEY, "/f"]);
        let _ = reg(&["delete", UNINSTALL_KEY, "/f"]);
        if let Some(lnk) = shortcut_path() {
            let _ = fs::remove_file(lnk);
        }
        // The running exe cannot delete itself: remove the folder a moment
        // later, and only the folder this installer created.
        if let Some(dir) = install_dir() {
            let ours = dir.file_name().is_some_and(|n| n == "zipshrink")
                && dir.parent().and_then(|p| p.file_name()).is_some_and(|n| n == "Programs");
            if ours && dir.exists() {
                let _ = Command::new("cmd")
                    .raw_arg(format!("/C ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display()))
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
            }
        }
        Ok("zipshrink sudah dicopot (menu klik kanan, pintasan, dan folder programnya).".into())
    }

    pub fn location() -> Option<String> {
        install_dir().map(|d| d.display().to_string())
    }
}

#[cfg(not(windows))]
mod platform {
    pub fn running_installed() -> bool {
        true
    }
    pub fn install() -> Result<String, String> {
        Err("pemasangan hanya tersedia di Windows".into())
    }
    pub fn uninstall() -> Result<String, String> {
        Err("pencopotan hanya tersedia di Windows".into())
    }
    pub fn location() -> Option<String> {
        None
    }
}

fn do_install() {
    match platform::install() {
        Ok(m) => {
            println!("{m}");
            println!("Klik kanan file .zip, lalu pilih \"Ekstrak hemat ruang (zipshrink)\".");
            println!("Windows 11: pilih \"Show more options\" dulu. Menu alat ini ada di Start Menu.");
        }
        Err(e) => println!("Gagal memasang: {e}"),
    }
}

/// `zipshrink --uninstall` (also what Settings > Apps runs).
pub fn uninstall_cli() -> ExitCode {
    let code = match platform::uninstall() {
        Ok(m) => {
            println!("{m}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("Gagal mencopot: {e}");
            ExitCode::from(1)
        }
    };
    if launched_by_double_click() {
        wait_enter("\nTekan Enter untuk menutup...");
    }
    code
}

pub fn run() -> ExitCode {
    if !platform::running_installed() {
        println!("zipshrink belum terpasang di komputer ini.");
        println!("Memasang akan: menyalin program ke folder pengguna Anda, menambah menu klik");
        println!("kanan untuk file .zip, dan pintasan Start Menu. Tanpa admin, mudah dicopot.");
        println!();
        let a = prompt("Pasang sekarang? Tekan Enter = ya, ketik n = nanti saja: ");
        if !a.eq_ignore_ascii_case("n") {
            do_install();
            wait_enter("\nTekan Enter untuk membuka menu alat...");
        }
    }
    loop {
        println!();
        println!("==============================");
        println!("  zipshrink - menu alat");
        println!("==============================");
        println!("  1. Ekstrak file zip (baru atau melanjutkan)");
        println!("  2. Pasang / perbarui zipshrink");
        println!("  3. Copot zipshrink");
        println!("  4. Bantuan");
        println!("  0. Keluar");
        if let Some(l) = platform::location() {
            println!("\n  (lokasi pemasangan: {l})");
        }
        println!();
        match prompt("Pilih nomor: ").as_str() {
            "1" => {
                extract();
                wait_enter("\nTekan Enter untuk kembali ke menu...");
            }
            "2" => {
                do_install();
                wait_enter("\nTekan Enter untuk kembali ke menu...");
            }
            "3" => {
                let a = prompt("Yakin mencopot zipshrink? [y/N] ");
                if matches!(a.to_lowercase().as_str(), "y" | "ya") {
                    return uninstall_cli_quiet();
                }
            }
            "4" => {
                println!("\n{}", crate::USAGE);
                wait_enter("\nTekan Enter untuk kembali ke menu...");
            }
            "0" | "q" | "Q" => return ExitCode::SUCCESS,
            "" => {}
            other => println!("Pilihan tidak dikenal: {other}"),
        }
    }
}

/// Uninstall from the menu: no extra pause, the window closes with the menu.
fn uninstall_cli_quiet() -> ExitCode {
    match platform::uninstall() {
        Ok(m) => println!("{m}"),
        Err(e) => println!("Gagal mencopot: {e}"),
    }
    wait_enter("\nTekan Enter untuk menutup...");
    ExitCode::SUCCESS
}
