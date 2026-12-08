# zipshrink Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** CLI Windows (`zipshrink.exe <file.zip> [folder-tujuan]`) yang mengekstrak zip entri demi entri sambil melepas ruang disk zip yang sudah terpakai, dan bisa dilanjutkan setelah proses mati.

**Architecture:** Crate Rust lib + bin. Pelepasan ruang ada di balik trait `Storage` (impl Windows: `FSCTL_SET_SPARSE`/`FSCTL_SET_ZERO_DATA`; impl Linux: `fallocate(PUNCH_HOLE|KEEP_SIZE)`) supaya mesin ekstrak dan tes crash bisa jalan di Linux. Entri diproses berurutan menurut posisi header lokal, jadi entri yang selesai selalu berupa prefiks; catatan (`<nama>.zip.progress`) hanya menyimpan `next_index` dan batas yang sudah dilepas.

**Tech Stack:** Rust stable, crate `zip` (versi stabil terbaru, pastikan zip64 aktif), `crc32fast`, `serde`+`serde_json`, `windows-sys` (cfg windows), `libc` (cfg unix), dev: `tempfile`.

**Spec:** `/home/claude/zipshrink/DESIGN.md`

## Global Constraints

- Urutan per entri tidak boleh dibalik: ekstrak ke nama sementara → `FlushFileBuffers` + cek CRC32 → rename → tulis catatan atomik (file sementara, flush, `MoveFileExW` `REPLACE_EXISTING | WRITE_THROUGH`) → **baru** lepas ruang.
- Pelepasan: hanya `[0, batas)`, ujung dibulatkan **ke bawah** ke kelipatan unit alokasi NTFS (biasanya 64 KB). Daftar isi di ekor zip tidak dilepas sampai semua entri selesai.
- Granularitas per entri utuh. Tidak ada pelepasan di tengah entri.
- Dukungan sparse dideteksi lewat `GetVolumeInformationW` (`FILE_SUPPORTS_SPARSE_FILES`), bukan nama filesystem. Volume tanpa sparse ditolak sebelum ada yang diubah.
- Ditolak: zip terenkripsi, zip terpecah, zip read-only, path berbahaya (`enclosed_name()` + nama cadangan Windows CON/NUL/dll + karakter terlarang). Zip64 harus didukung.
- Saat resume, entri yang sudah selesai tidak dibaca dari zip.
- Zip dan catatan dihapus hanya setelah semua entri selesai.
- Ukuran "Size on disk" diukur dengan `GetCompressedFileSizeW` (Windows) / `st_blocks` (Linux).

## Review Focus

1. Zip kosong atau hanya berisi direktori → selesai normal, zip dihapus.
2. File tujuan sudah ada saat mulai baru → error, tidak ada yang dilepas (kecuali `--overwrite`).
3. Zip berubah antara dua kali jalan (panjang beda dari catatan) → menolak resume, tidak melepas apa pun.
4. Disk penuh / error tulis di tengah entri → file sementara dihapus, catatan tidak maju, zip utuh.
5. Nama entri ganda dalam satu zip → ditolak sebelum mengekstrak apa pun.

---

### Task 1: Kerangka proyek + validasi path

**Files:**
- Create: `Cargo.toml`, `src/lib.rs`, `src/safe_path.rs`, `.gitignore`
- Test: `src/safe_path.rs` (modul `tests`)

**Interfaces:**
- Produces: `pub fn dest_path(root: &Path, entry_name: &str) -> Result<PathBuf, PathError>`; `pub enum PathError { Escapes, Reserved(String), InvalidChar(char), Empty }`

- [ ] **Step 1:** `git init`, buat crate (`lib` + `bin zipshrink`), dependensi sesuai Tech Stack, `src/lib.rs` mendeklarasikan modul `safe_path`.
- [ ] **Step 2: Tes gagal.** Tes: `dest_path(r, "a/b.txt")` → `r/a/b.txt`; `"a\\b.txt"` juga → `r/a/b.txt`; `"../x"`, `"/x"`, `"C:/x"`, `"a/../../x"` → `Escapes`; `"CON"`, `"a/nul.txt"`, `"COM1"` → `Reserved`; `"a:b"`, `"a<b"`, `"a|b"` → `InvalidChar`; `"a./b"` dan `"a /b"` (akhiran titik/spasi) → ditolak; `"dir/"` (direktori) → ok; `""` → `Empty`. Jalankan `cargo test safe_path` → FAIL.
- [ ] **Step 3:** Implementasikan `dest_path`: normalkan `\`→`/`, tolak per komponen sesuai aturan di atas, gabungkan ke `root`.
- [ ] **Step 4:** `cargo test safe_path` → PASS.
- [ ] **Step 5:** Commit `feat: scaffold crate and path validation`.

### Task 2: Catatan progres (journal)

**Files:**
- Create: `src/journal.rs`; Modify: `src/lib.rs`
- Test: `src/journal.rs` (modul `tests`)

**Interfaces:**
- Produces:
  - `pub struct Journal { pub zip_len: u64, pub entries: Vec<EntryMeta>, pub next_index: usize, pub punched_to: u64 }`
  - `pub struct EntryMeta { pub name: String, pub header_start: u64, pub compressed_size: u64, pub crc32: u32 }`
  - `pub fn Journal::save_atomic(&self, path: &Path) -> io::Result<()>` (temp file → flush → `MoveFileExW` write-through di Windows / `rename`+fsync di Unix)
  - `pub fn Journal::load(path: &Path) -> Result<Option<Journal>, JournalError>` (`None` kalau file tidak ada; `Err(Corrupt)` kalau CRC isi tidak cocok)
  - `pub fn journal_path(zip: &Path) -> PathBuf` → `<nama>.zip.progress`

- [ ] **Step 1: Tes gagal.** `save_atomic` lalu `load` mengembalikan nilai sama; `load` file yang satu byte-nya diubah → `Err(Corrupt)`; setelah `save_atomic` tidak ada file `*.tmp` tersisa; `journal_path("x/a.zip")` == `"x/a.zip.progress"`. Jalankan → FAIL.
- [ ] **Step 2:** Implementasi: JSON via serde dengan field `crc` atas isi; urutan temp → flush → rename.
- [ ] **Step 3:** Tes PASS. Commit `feat: atomic progress journal`.

### Task 3: Storage (pelepasan ruang)

**Files:**
- Create: `src/storage.rs`, `src/storage_unix.rs`, `src/storage_windows.rs`; Modify: `src/lib.rs`
- Test: `tests/storage.rs`

**Interfaces:**
- Produces:
  - `pub trait Storage { fn supports_sparse(&self, path: &Path) -> io::Result<bool>; fn prepare(&self, f: &File) -> io::Result<()>; fn alloc_unit(&self, f: &File) -> io::Result<u64>; fn punch(&self, f: &File, start: u64, end: u64) -> io::Result<()>; fn allocated(&self, f: &File) -> io::Result<u64>; }`
  - `pub fn platform() -> Box<dyn Storage>`
  - `pub fn punch_aligned(s: &dyn Storage, f: &File, upto: u64) -> io::Result<u64>`: membulatkan `upto` ke bawah ke kelipatan `alloc_unit`, memanggil `punch(f, 0, aligned)`, mengembalikan `aligned`.

- [ ] **Step 1: Tes gagal** (lewati dengan pesan jelas bila filesystem tes tidak mendukung punch): file 8 MiB berisi byte non-nol; `prepare`; `punch_aligned(upto = 4 MiB + 100)` → panjang file tetap 8 MiB; `allocated` turun minimal `aligned - alloc_unit`; byte `[0, aligned)` terbaca nol; byte setelah `aligned` utuh; nilai kembalian kelipatan `alloc_unit`.
- [ ] **Step 2:** Impl Unix dengan `fallocate(PUNCH_HOLE|KEEP_SIZE)` dan `st_blocks*512`; impl Windows dengan `FSCTL_SET_SPARSE` (sekali di `prepare`), `FSCTL_SET_ZERO_DATA`, `GetCompressedFileSizeW`, `GetDiskFreeSpaceW` atau 64 KB untuk `alloc_unit`, `GetVolumeInformationW` untuk `supports_sparse`.
- [ ] **Step 3:** `cargo test --test storage` → PASS; `cargo check --target x86_64-pc-windows-gnu` → bersih (jika target belum ada: `rustup target add x86_64-pc-windows-gnu`).
- [ ] **Step 4:** Commit `feat: storage trait with unix and windows punch`.

### Task 4: Mesin ekstrak

**Files:**
- Create: `src/engine.rs`; Modify: `src/lib.rs`
- Test: `tests/engine.rs`, helper `tests/common/mod.rs` (membuat zip uji: N file acak STORED dan DEFLATE, plus direktori)

**Interfaces:**
- Consumes: `dest_path`, `Journal`, `Storage`/`punch_aligned`.
- Produces:
  - `pub struct Options { pub zip: PathBuf, pub dest: PathBuf, pub overwrite: bool }`
  - `pub enum Step { Extracted(usize), Verified(usize), Renamed(usize), Journaled(usize), Punched(usize) }`
  - `pub struct Report { pub entries: usize, pub reclaimed_bytes: u64, pub resumed: bool }`
  - `pub fn run(opts: &Options, st: &dyn Storage, hook: &mut dyn FnMut(Step) -> io::Result<()>) -> Result<Report, EngineError>`

Perilaku: pada mulai baru → validasi semua nama (duplikat/path berbahaya ditolak), tulis catatan awal, tolak jika file tujuan sudah ada (kecuali `overwrite`). Pada resume → validasi `zip_len` sama dengan catatan; hapus `*.zipshrink-part`; entri `next_index` boleh menimpa hasil rename yang belum tercatat. `hook` dipanggil setelah tiap langkah; `Err` dari hook menghentikan `run` seketika (dipakai tes crash).

- [ ] **Step 1: Tes gagal.** Jalan normal: semua file hasil identik dengan sumber, zip dan catatan terhapus, `Report.entries` benar. Urutan: hook merekam; untuk tiap `i`, `Journaled(i)` muncul sebelum `Punched(i)`. CRC rusak (ubah satu byte data entri tengah di zip): `Err(CrcMismatch)`, `next_index` di catatan tidak maju, tidak ada `Punched` untuk entri itu. Review Focus 1, 2, 3, 5 masing-masing satu tes (zip kosong; file tujuan ada → error & tidak ada `Punched`; ubah panjang zip lalu jalankan ulang → `Err(ZipChanged)`; nama ganda → `Err(DuplicateName)`). Review Focus 4: hook yang mengembalikan `io::Error` saat `Extracted` → tidak ada sisa `*.zipshrink-part` pada jalan ulang dan catatan tidak maju. Jalankan → FAIL.
- [ ] **Step 2:** Implementasi `run` sesuai urutan di Global Constraints. Entri diurutkan menurut `header_start`; `punch_aligned(.., upto = header_start entri berikutnya, atau awal daftar isi bila terakhir)`; setelah selesai semua, hapus zip lalu catatan.
- [ ] **Step 3:** `cargo test --test engine` → PASS. Commit `feat: resumable extraction engine`.

### Task 5: Tes crash di setiap langkah + ruang puncak

**Files:**
- Test: `tests/crash.rs`

**Interfaces:**
- Consumes: `run`, `Step`, `Journal::load`, `Storage::allocated`.

- [ ] **Step 1: Tes.** `crash_at_every_step_then_resume`: jalankan sekali tanpa gangguan untuk menghitung jumlah langkah `S` dan menyimpan hasil acuan. Untuk setiap `n` dalam `0..S`: salin zip baru, jalankan dengan hook yang gagal pada langkah ke-`n`, **pada titik gagal** periksa invarian (setiap entri `< next_index` di catatan ada di tujuan dengan CRC benar), lalu jalankan ulang tanpa gangguan dan periksa: seluruh pohon tujuan sama dengan acuan, zip dan catatan terhapus. Tes kedua `peak_space_bound`: di tiap `Punched(i)` ukur `allocated(zip) + total ukuran hasil ekstrak`; harus `<= zip_len + entri_terbesar + 2 * alloc_unit`.
- [ ] **Step 2:** Jalankan `cargo test --test crash`. Bila gagal, perbaiki **engine** (bukan tesnya) sampai lolos.
- [ ] **Step 3:** Commit `test: crash-at-every-step and peak space bound`.

### Task 6: CLI + penolakan

**Files:**
- Create: `src/main.rs`
- Test: `tests/cli.rs`

**Interfaces:**
- Consumes: `run`, `platform()`, `Storage::supports_sparse`.

Perilaku: argumen `<zip> [tujuan] [--overwrite]`; tujuan bawaan = folder bernama sama dengan zip tanpa `.zip`. Sebelum mengubah apa pun: tolak zip terenkripsi, zip terpecah (nomor disk di EOCD ≠ 0), zip read-only, volume tanpa sparse; kode keluar 2 untuk penolakan, 1 untuk error, 0 sukses. Cetak progres per entri dan total ruang yang dikembalikan.

- [ ] **Step 1: Tes gagal** (pakai biner hasil build): zip terenkripsi → exit 2, pesan menyebut "terenkripsi", zip tidak berubah (byte sama); zip read-only → exit 2; zip normal → exit 0, tujuan benar, zip hilang.
- [ ] **Step 2:** Implementasi. **Step 3:** `cargo test --test cli` → PASS. Commit `feat: cli with refusals`.

### Task 7: Build Windows + panduan uji manual

**Files:**
- Create: `README.md`

- [ ] **Step 1:** `cargo build --release --target x86_64-pc-windows-gnu` (butuh `gcc-mingw-w64-x86-64`; jika tidak bisa dipasang di lingkungan ini, jangan dipalsukan: serahkan kode + instruksi `cargo build --release` untuk dijalankan di Windows pengguna dan katakan terus terang).
- [ ] **Step 2:** `README.md` berisi langkah uji manual di Windows: buat zip ±200 MB berisi file sudah terkompres, jalankan, perhatikan **Size on disk** zip turun sambil Size tetap; matikan proses (Ctrl+C / tutup jendela) di tengah lalu jalankan ulang; coba di flashdisk exFAT (harus ditolak).
- [ ] **Step 3:** Kirim exe (bila ada) ke pengguna. Commit `docs: readme and windows build`.

---

## Self-Review (sudah dijalankan)
Cakupan spec: urutan aman (T4), watermark/prefiks (T4), perataan (T3), sparse via volume info (T3, T6), batas per entri (T4/T5 bound), penolakan (T1, T6), tes tampak berhasil/"Size on disk" (T3, T5, T7), tidak bisa tes Windows (T3 check + T7). Nama tipe konsisten antar tugas.
