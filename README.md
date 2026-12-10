<p align="center"><img src="assets/zipshrink-logo-512.png" width="128" alt="logo zipshrink"></p>

# zipshrink

Alat baris perintah untuk Windows (NTFS) yang mengekstrak file zip sambil
**mengembalikan ruang disk dari bagian zip yang sudah selesai diekstrak**.
Zip 2 GB berisi data yang sudah terkompres (video, game, gambar) cukup butuh
sekitar 2 GB total, bukan 4 GB. Kalau proses mati, jalankan perintah yang sama
lagi untuk melanjutkan.

> Status: seluruh tes (termasuk tes crash di setiap langkah dan batas
> ruang puncak) lolos di Windows asli, lewat GitHub Actions dan di laptop
> pengembang. Tetap mulai dari zip kecil atau salinan, karena zip dihancurkan
> selama ekstraksi.

## Batasan (jujur)

- Hemat ruang **hanya** kalau isi zip sudah terkompres. Zip 2 GB yang
  mengembang jadi 5 GB tetap butuh sekitar 5 GB; yang hilang hanya kebutuhan
  tambahan sebesar zip.
- Ruang tambahan puncak = **entri terbesar** di dalam zip (satu entri
  diekstrak penuh dulu, baru bagian zipnya dilepas).
- Hanya NTFS (butuh sparse file). exFAT/FAT32 **ditolak** sebelum ada yang diubah.
- Zip **dihancurkan sedikit demi sedikit** selama ekstraksi dan **tidak bisa
  dikembalikan**. Di akhir, file zip **dihapus**.
- Zip terenkripsi dan zip terpecah (split) ditolak. Nama entri berbahaya
  (path keluar folder, nama cadangan Windows seperti CON/NUL) ditolak.
- Tidak mempercepat ekstraksi. Tampilannya konsol (baris perintah dan menu teks), bukan jendela GUI.

## Instalasi (satu klik)

Tanpa Rust, tanpa admin, hanya untuk akun Anda.

1. Buka tab **Actions** repo ini, klik run `build-windows` terbaru yang
   bercentang hijau, lalu unduh artifact **zipshrink-windows** (bagian
   *Artifacts* di bawah halaman run).
2. Ekstrak zipnya. Klik dua kali **`zipshrink.exe`**.
3. Muncul pertanyaan *Pasang sekarang?* Tekan **Enter**.

Yang dilakukan pemasangan: menyalin program ke
`%LOCALAPPDATA%\Programs\zipshrink`, menambah menu klik kanan
**Ekstrak hemat ruang (zipshrink)** untuk file `.zip`, membuat pintasan di Start
Menu, dan mendaftar di Settings > Apps. Setelah itu muncul menu alat:

```
1. Ekstrak file zip (baru atau melanjutkan)
2. Pasang / perbarui zipshrink
3. Copot zipshrink
4. Bantuan
0. Keluar
```

### Memakainya

- **Klik kanan** file `.zip` > **Ekstrak hemat ruang (zipshrink)** (Windows 11:
  *Show more options* dulu), atau buka menu alat dari Start Menu lalu pilih 1.
- Jawab `y` saat ditanya. Hasilnya masuk ke folder di sebelah zip, dan zip
  dihapus di akhir.
- Kalau proses terhenti, pilih zip yang sama lagi untuk melanjutkan (tidak ditanya
  konfirmasi lagi).
- Zipnya harus berada di drive **NTFS**. exFAT/FAT32 ditolak sebelum ada yang
  diubah.

### Mencopot

Menu alat > **3. Copot zipshrink**, atau Settings > Apps > zipshrink >
Uninstall. Itu menghapus menu klik kanan, pintasan, entri Apps, dan folder
programnya. File hasil ekstraksi tidak disentuh.

## Build di Windows

1. Pasang Rust lewat <https://rustup.rs> (`winget install --id Rustlang.Rustup -e`),
   dan **Visual Studio Build Tools** dengan komponen *Desktop development with C++*
   (tanpa itu `cargo` gagal dengan `linker link.exe not found`).
2. Di folder proyek:

```
cargo test
cargo build --release
```

Hasilnya: `target\release\zipshrink.exe` (satu file). Klik dua kali untuk memasangnya
(lihat *Instalasi*), atau jalankan dari terminal seperti di bawah.

## Pemakaian

**Uji zip dulu** sebelum menjalankan zipshrink, karena zip akan dihancurkan
selama ekstraksi:

```
7z t file.zip
```

(`7z` dari 7-Zip; di Explorer bisa juga klik kanan > 7-Zip > Test archive.)
Kalau hasilnya ada error, jangan pakai zipshrink untuk zip itu.

```
zipshrink <file.zip> [folder-tujuan] [--overwrite]
```

- `folder-tujuan`: bawaan folder di samping zip, bernama seperti zip tanpa `.zip`.
- `--overwrite`: timpa file yang sudah ada di folder tujuan.
- `-h`, `--help`: bantuan.

Kode keluar:

| Kode | Arti |
|------|------|
| 0 | berhasil |
| 1 | terjadi kesalahan; kalau ekstraksi sudah dimulai, jalankan lagi untuk melanjutkan (kecuali pesan menyebut zip atau catatan progres rusak; lihat "Pemulihan") |
| 2 | ditolak sebelum zip diubah, atau argumen salah |

Pesan kesalahan ke stderr; progres dan ringkasan ke stdout.

## Melanjutkan setelah terhenti

Jalankan **perintah yang sama persis** lagi. Alat ini membaca dua file catatan
di samping zip: `<nama>.zip.progress` (posisi terakhir, kecil, ditulis ulang
setiap entri) dan `<nama>.zip.progress.table` (salinan daftar isi zip, ditulis
sekali di awal). Entri yang sudah selesai dilewati dan entri yang setengah jadi
diulang. Folder tujuan harus sama; kalau berbeda, alat menolak dan menyebut
tujuan yang benar. Jangan menghapus file `.progress`/`.progress.table` atau
memindahkan/mengubah zip di tengah jalan.

## Pemulihan

Kalau zipshrink berhenti karena **zip rusak** (pesan "entri ... di dalam zip
rusak" atau "zip rusak") atau karena **catatan progres rusak**, menjalankan
ulang tidak akan menolong: proses akan berhenti di tempat yang sama.

- Entri yang sudah selesai **aman** di folder tujuan.
- Zip yang sudah sebagian dilepas masih punya daftar isi yang utuh di
  ekornya. Entri yang **belum** selesai sering masih bisa diekstrak dengan alat
  lain, misalnya 7-Zip atau modul `zipfile` Python. Entri yang sudah selesai
  akan gagal dibaca dari zip itu (bagiannya sudah dilepas), dan itu wajar:
  salinannya sudah ada di folder tujuan. Ekstrak ke folder lain dulu, lalu
  pindahkan yang Anda perlukan.
- `python -m zipfile -e` berhenti di entri pertama yang gagal, jadi pakai
  skrip kecil ini (simpan sebagai `selamatkan.py`, lalu jalankan
  `python selamatkan.py file.zip folder-lain`); entri yang gagal dilewati:

  ```python
  import sys, zipfile

  z = zipfile.ZipFile(sys.argv[1])
  for name in z.namelist():
      try:
          z.extract(name, sys.argv[2])
      except Exception as e:
          print("dilewati:", name, "-", e)
  ```

- **Jangan menghapus** zip, `<nama>.zip.progress`, atau
  `<nama>.zip.progress.table` dengan tangan selama Anda belum yakin semua yang
  bisa diselamatkan sudah diambil.

## Cara melihat hasilnya

Di Explorer, klik kanan zip > Properties selama proses jalan. **Size** tetap,
sedangkan **Size on disk** turun. Alat juga mencetak total ruang yang
dikembalikan di akhir. (Properties perlu ditutup lalu dibuka lagi untuk
menyegarkan angkanya.)

## Rencana uji manual di Windows

Lakukan berurutan. Laporkan hasil tiap langkah, termasuk kalau gagal.

1. **Build dan tes.** Jalankan `cargo test` lalu `cargo build --release` di
   Windows. Catat tes yang gagal atau error kompilasi (salin teks lengkapnya).
   Kalau ada yang gagal, hentikan di sini dan laporkan.
2. **Zip uji ±200 MB.** Buat zip dari file yang sudah terkompres (mis. beberapa
   video MP4, JPG, atau zip/7z lain), total sekitar 200 MB. **Salin zip itu**,
   jalankan alat pada salinannya, dan perhatikan Size on disk turun sementara
   Size tetap. Di akhir folder hasil harus lengkap dan zip hilang.
3. **Interupsi lalu lanjutkan.** Salin zip lagi, jalankan, lalu hentikan di
   tengah (Ctrl+C atau tutup jendela). Jalankan perintah yang sama lagi dan
   pastikan selesai. Bandingkan folder hasil dengan isi zip asli (yang Anda
   simpan terpisah), mis. `fc /b` atau `certutil -hashfile <file> SHA256`
   untuk beberapa file, atau bandingkan folder dengan alat pembanding.
   Ulangi beberapa kali dengan waktu hentikan yang berbeda.
4. **exFAT.** Taruh zip di flashdisk exFAT (atau FAT32) dan jalankan. Harus
   ditolak dengan pesan jelas, kode keluar 2 (`echo %ERRORLEVEL%`), dan zip
   tidak berubah.
5. **Satu entri sangat besar.** Buat zip berisi satu file besar (mis. 1 GB
   atau lebih, sudah terkompres). Amati ruang bebas drive selama proses:
   puncak ruang tambahan kira-kira sebesar entri itu, sesuai batasan di atas.

## Kalau ada yang salah

- **Simpan salinan zip penting** sampai Anda percaya pada alat ini. Zip asli
  tidak bisa dipulihkan setelah proses mulai.
- Kalau proses berhenti dengan error, jangan hapus apa pun; jalankan perintah
  yang sama lagi setelah masalahnya diatasi (ruang disk penuh, antivirus
  mengunci file, dll.). Kalau pesannya menyebut zip atau catatan progres
  rusak, ikuti bagian "Pemulihan" di atas.
- Saat melapor, sertakan: perintah yang dijalankan, seluruh teks pesan,
  kode keluar, jenis drive/filesystem, dan ukuran zip. Jangan kirim zip pribadi.
