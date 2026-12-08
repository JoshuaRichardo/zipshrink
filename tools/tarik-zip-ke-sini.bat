@echo off
chcp 65001 >nul
setlocal
if "%~1"=="" (
  echo Cara pakai: tarik file .zip ke ikon file ini.
  echo.
  pause
  exit /b 2
)
if not exist "%~dp0zipshrink.exe" (
  echo.
  echo  zipshrink.exe tidak ditemukan di folder ini:
  echo  %~dp0
  echo  Taruh zipshrink.exe di folder yang sama dengan file .bat ini.
  echo  Zip Anda TIDAK diubah.
  echo.
  pause
  exit /b 2
)
if exist "%~1.progress" goto jalan
echo.
echo  File: %~1
echo.
echo  PERINGATAN: zip ini akan DIHANCURKAN bertahap selama ekstraksi dan
echo  dihapus di akhir. Hasil ekstrak masuk ke folder di sebelahnya.
echo  Simpan salinan kalau zip ini penting.
echo.
choice /C YN /M "Lanjutkan"
if errorlevel 2 exit /b 2
:jalan
"%~dp0zipshrink.exe" "%~1"
echo.
echo  Kode keluar: %errorlevel%   (0 = selesai, 1 = gagal/bisa dilanjutkan, 2 = ditolak)
echo  Kalau proses terhenti: tarik zip yang sama ke sini lagi untuk melanjutkan.
echo.
pause
