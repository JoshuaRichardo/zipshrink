//! Windows (NTFS) storage: sparse files + `FSCTL_SET_ZERO_DATA`.
//!
//! NOTE: written against windows-sys 0.61.2 but not compiled in the
//! development sandbox (no Windows target available there).

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{HANDLE, MAX_PATH, NO_ERROR};
use windows_sys::Win32::Storage::FileSystem::{
    GetCompressedFileSizeW, GetFinalPathNameByHandleW, GetVolumeInformationW,
    GetVolumePathNameW, FILE_NAME_NORMALIZED, INVALID_FILE_SIZE, VOLUME_NAME_DOS,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FILE_ZERO_DATA_INFORMATION, FSCTL_SET_SPARSE, FSCTL_SET_ZERO_DATA,
};
use windows_sys::Win32::System::SystemServices::FILE_SUPPORTS_SPARSE_FILES;

use super::Storage;

/// NTFS frees sparse ranges in 64 KiB units; punch only 64 KiB-aligned ranges.
const NTFS_SPARSE_UNIT: u64 = 64 * 1024;

pub struct PlatformStorage;

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn handle(f: &File) -> HANDLE {
    f.as_raw_handle() as HANDLE
}

fn fsctl(f: &File, code: u32, input: *const c_void, input_len: u32) -> io::Result<()> {
    let mut returned: u32 = 0;
    // SAFETY: `f` is an open handle; `input` points to `input_len` valid bytes
    // (or is null with length 0); no output buffer; synchronous (no OVERLAPPED).
    let ok = unsafe {
        DeviceIoControl(
            handle(f),
            code,
            input,
            input_len,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Full path of an open file (`\\?\C:\...` form) via its handle.
fn final_path(f: &File) -> io::Result<Vec<u16>> {
    let mut buf: Vec<u16> = vec![0; MAX_PATH as usize + 1];
    loop {
        // SAFETY: `buf` is writable for `buf.len()` u16s.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                handle(f),
                buf.as_mut_ptr(),
                buf.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        };
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        let n = n as usize;
        if n < buf.len() {
            // Success: n excludes the terminating NUL.
            buf.truncate(n);
            buf.push(0);
            return Ok(buf);
        }
        // Buffer too small: n is the required size including the NUL.
        buf = vec![0; n];
    }
}

impl Storage for PlatformStorage {
    /// Checks `FILE_SUPPORTS_SPARSE_FILES` on the volume that holds `path`.
    /// `GetVolumePathNameW` resolves a relative path against the boot volume,
    /// not the current directory's drive, so the path is made absolute first.
    fn supports_sparse(&self, path: &Path) -> io::Result<bool> {
        let p = wide(&std::path::absolute(path)?);
        let mut root: Vec<u16> = vec![0; p.len().max(MAX_PATH as usize) + 1];
        // SAFETY: `p` is NUL-terminated; `root` is writable for `root.len()` u16s.
        let ok = unsafe { GetVolumePathNameW(p.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut flags: u32 = 0;
        // SAFETY: `root` is a NUL-terminated volume root; all optional out
        // buffers are null with size 0; `flags` is a valid out pointer.
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
                ptr::null_mut(),
                0,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(flags & FILE_SUPPORTS_SPARSE_FILES != 0)
    }

    /// Marks the file sparse (`FSCTL_SET_SPARSE`). Needs write access.
    fn prepare(&self, f: &File) -> io::Result<()> {
        fsctl(f, FSCTL_SET_SPARSE, ptr::null(), 0)
    }

    /// Fixed 64 KiB (NTFS sparse allocation granularity).
    fn alloc_unit(&self, _f: &File) -> io::Result<u64> {
        Ok(NTFS_SPARSE_UNIT)
    }

    /// `FSCTL_SET_ZERO_DATA` on `[start, end)`. Needs write access and a
    /// file already marked sparse by `prepare` (otherwise zeros are written).
    fn punch(&self, f: &File, start: u64, end: u64) -> io::Result<()> {
        if end <= start {
            return Ok(());
        }
        let too_big = || io::Error::new(io::ErrorKind::InvalidInput, "punch range exceeds i64");
        let info = FILE_ZERO_DATA_INFORMATION {
            FileOffset: i64::try_from(start).map_err(|_| too_big())?,
            BeyondFinalZero: i64::try_from(end).map_err(|_| too_big())?,
        };
        fsctl(
            f,
            FSCTL_SET_ZERO_DATA,
            &info as *const FILE_ZERO_DATA_INFORMATION as *const c_void,
            std::mem::size_of::<FILE_ZERO_DATA_INFORMATION>() as u32,
        )
    }

    /// `GetCompressedFileSizeW` on the file's final path (actual on-disk size
    /// for sparse/compressed files).
    fn allocated(&self, f: &File) -> io::Result<u64> {
        let path = final_path(f)?;
        let mut high: u32 = 0;
        // SAFETY: `path` is NUL-terminated; `high` is a valid out pointer.
        let low = unsafe { GetCompressedFileSizeW(path.as_ptr(), &mut high) };
        if low == INVALID_FILE_SIZE {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(NO_ERROR as i32) {
                return Err(err);
            }
        }
        Ok((u64::from(high) << 32) | u64::from(low))
    }
}
