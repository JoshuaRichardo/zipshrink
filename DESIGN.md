# zipshrink — Rancangan (nama kerja)

Tanggal: 2026-12-08. Status: menunggu persetujuan.

## Tujuan
Mengekstrak file zip di Windows (NTFS) sambil melepas ruang disk dari bagian zip yang sudah selesai diekstrak. Zip 2 GB berisi data yang sudah terkompres (video, game, gambar) cukup butuh sekitar 2 GB total, bukan 4 GB. Kalau proses mati, menjalankan ulang melanjutkan dari titik terakhir.

## Bukan tujuan
- Tidak mempercepat ekstrak.
- Tidak menghemat ruang untuk isi yang mengembang besar saat diekstrak (zip 2 GB jadi 5 GB tetap butuh 5 GB; yang hilang hanya kebutuhan tambahan sebesar zip).
- Tidak mendukung zip terenkripsi, zip terpecah (split/multi-disk), atau GUI (tahap 1 adalah CLI).

## Anti-tujuan (dianggap gagal walau jalan)
- Ada data yang hilang: bagian zip dibuang padahal file hasil ekstraknya belum aman di disk.
- Hasil ekstrak salah atau rusak tanpa ketahuan.

## Keputusan
Bahasa: Rust (pilihan pengguna). Satu exe, `zipshrink.exe <file.zip> [folder-tujuan]`.

### Cara kerja
1. Buka zip, baca hanya daftar isi di akhir file. Simpan salinan daftar isi di file catatan (`<nama>.zip.progress`).
2. Urutkan entri berdasarkan posisi header lokal di dalam zip (bukan urutan daftar isi).
3. Untuk tiap entri, urutannya **selalu** begini:
   1. Ekstrak ke nama sementara.
   2. `FlushFileBuffers` pada hasil, lalu cek CRC32.
   3. Rename ke nama akhir.
   4. Tulis catatan secara atomik: tulis file sementara, flush, lalu `MoveFileExW` dengan `REPLACE_EXISTING | WRITE_THROUGH`.
   5. **Baru setelah itu** lepas ruang zip.
4. Pelepasan ruang memakai satu nilai "batas bawah": posisi byte terendah yang masih dibutuhkan entri belum selesai. Yang dilepas hanya `[0, batas)`, dengan ujungnya dibulatkan ke bawah ke kelipatan unit alokasi NTFS (biasanya 64 KB; kalau tidak dibulatkan, byte hanya diisi nol tanpa ruang kembali). Daftar isi di ekor zip tidak dilepas sampai semua selesai.
5. Setelah semua entri selesai, hapus zip dan file catatan.

### Urutan yang tidak boleh dibalik
Catatan ditulis sebelum pelepasan ruang. Kalau mati setelah catatan tapi sebelum pelepasan, saat dijalankan ulang pelepasan hanya diulang (aman). Kebalikannya menghilangkan data.

### Melanjutkan setelah mati
Saat dijalankan ulang, alat ini percaya pada catatan: entri yang sudah selesai dilewati tanpa dibaca dari zip (karena bagiannya mungkin sudah dilepas). Entri yang setengah jadi dihapus file sementaranya dan diulang dari awal.

### Batas keras
- Granularitas pelepasan adalah **per entri utuh**. Entri terkompres (deflate) tidak bisa dilanjutkan di tengah, jadi pelepasan di tengah satu entri akan menghilangkan entri itu kalau proses mati. Konsekuensinya: butuh ruang tambahan sebesar entri terbesar di dalam zip. Mode "lepas di tengah entri" hanya aman untuk entri STORED (tanpa kompresi) dan bukan bagian tahap 1.
- Hanya volume yang mendukung sparse file. Deteksi lewat `GetVolumeInformationW` (`FILE_SUPPORTS_SPARSE_FILES`), bukan lewat nama filesystem. exFAT/FAT32 ditolak dengan pesan jelas sebelum ada yang diubah.
- Zip harus bisa ditulis (bukan read-only).
- Ditolak: zip terenkripsi, zip terpecah, nama path berbahaya (pakai `enclosed_name()`, plus nama cadangan Windows seperti CON/NUL dan karakter terlarang).
- Zip64 harus didukung.

### Cara terlihat berhasil
Di Explorer, "Size" zip tetap 2 GB selama proses. Yang turun adalah **"Size on disk"**. Alat ini mencetak ruang yang sudah dikembalikan, dan test mengukurnya lewat `GetCompressedFileSizeW` (Windows) atau `st_blocks` (Linux).

## Pendekatan yang dipertimbangkan
- Python + ctypes: cepat dibuat, tapi butuh Python/exe besar.
- C#/.NET: nyaman, satu exe, tapi lebih besar dari Rust.
- **Rust (dipilih pengguna):** exe kecil dan cepat, tanpa instalasi.

## Diserahkan ke pembuat
- Pilihan crate (`zip` untuk baca, `windows-sys` untuk API Windows); pastikan versi yang dipakai hanya membaca daftar isi saat membuka zip dan tidak menyentuh bagian yang sudah dilepas.
- Format file catatan (usulan: JSON kecil + CRC sendiri).
- Pelepasan ruang dibuat di balik satu trait: implementasi Windows (`FSCTL_SET_SPARSE` sekali, lalu `FSCTL_SET_ZERO_DATA`) dan implementasi Linux (`fallocate` PUNCH_HOLE|KEEP_SIZE). Dengan begitu logika inti dan tes "mati di setiap langkah lalu lanjutkan" bisa dijalankan di Linux; exe Windows dikompilasi silang (`x86_64-pc-windows-gnu`).
- **Jalur Windows tidak bisa dites di lingkungan ini.** Harus dicoba di mesin pengguna, dengan zip kecil dulu.
