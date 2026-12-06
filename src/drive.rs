//! Whole-disk wipe: overwrite every byte of a physical drive, then read back to verify.
//! The writer works on any `File`, so it is tested on a plain file; the Windows
//! disk plumbing (listing, system-disk guard, volume locking) is in `win`.
//! NOT implemented: NVMe Sanitize / ATA Secure Erase (needs real hardware to test safely).

use crate::{overwrite_pass_cb, verify_pass, Method};
use rand::{RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::fs::File;
use std::io;
use std::sync::atomic::AtomicBool;

/// Overwrite `len` bytes of `f` per `method`, then verify the final pass by reading it back.
/// `progress(pass_index, bytes_done_in_pass)` is called after every chunk.
pub fn wipe_device(f: &mut File, len: u64, method: Method, stop: &AtomicBool, progress: &mut dyn FnMut(usize, u64)) -> io::Result<()> {
    let passes = method.passes();
    for (i, &pass) in passes.iter().enumerate() {
        let mut seed = [0u8; 32];
        ChaCha8Rng::from_entropy().fill_bytes(&mut seed);
        overwrite_pass_cb(f, len, pass, seed, stop, &mut |d| progress(i, d))?;
        if i + 1 == passes.len() {
            verify_pass(f, len, pass, seed, stop, 1, &mut |_| {})?;
        }
    }
    Ok(())
}

#[cfg(windows)]
pub mod win {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::{ptr, slice};
    use windows_sys::Win32::Storage::FileSystem::IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS;
    use windows_sys::Win32::System::Ioctl::*;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const SHARE_RW: u32 = 3;

    /// SAFETY: `out` must point to `out_len` writable bytes (or be null with 0).
    unsafe fn ioctl(f: &File, code: u32, out: *mut u8, out_len: u32) -> io::Result<()> {
        let mut ret = 0u32;
        let ok = unsafe { DeviceIoControl(f.as_raw_handle() as _, code, ptr::null(), 0, out as _, out_len, &mut ret, ptr::null_mut()) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    fn open_query(path: &str) -> io::Result<File> {
        OpenOptions::new().access_mode(0).share_mode(SHARE_RW).open(path)
    }

    fn open_rw(path: &str) -> io::Result<File> {
        OpenOptions::new().read(true).write(true).share_mode(SHARE_RW).open(path)
    }

    /// Physical disk numbers that hold volume `letter` (empty if unknown).
    pub fn volume_disks(letter: char) -> Vec<u32> {
        let Ok(f) = open_query(&format!(r"\\.\{letter}:")) else { return vec![] };
        let mut buf = [0u64; 64]; // 512 bytes, 8-aligned
        // SAFETY: buf is 512 writable bytes; result parsed within the n<=20 extents that fit.
        unsafe {
            if ioctl(&f, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, buf.as_mut_ptr() as *mut u8, 512).is_err() {
                return vec![];
            }
            let v = &*(buf.as_ptr() as *const VOLUME_DISK_EXTENTS);
            let n = (v.NumberOfDiskExtents as usize).min(20);
            slice::from_raw_parts(v.Extents.as_ptr(), n).iter().map(|e| e.DiskNumber).collect()
        }
    }

    fn disk_length(f: &File) -> io::Result<u64> {
        let mut info = GET_LENGTH_INFORMATION { Length: 0 };
        // SAFETY: info is a valid out-struct of the size passed.
        unsafe { ioctl(f, IOCTL_DISK_GET_LENGTH_INFO, &mut info as *mut _ as *mut u8, std::mem::size_of::<GET_LENGTH_INFORMATION>() as u32)? };
        Ok(info.Length as u64)
    }

    pub struct DiskInfo {
        pub number: u32,
        pub bytes: u64,
        pub letters: Vec<char>,
    }

    pub fn list_disks() -> Vec<DiskInfo> {
        (0..64u32)
            .filter_map(|n| {
                let f = open_query(&format!(r"\\.\PhysicalDrive{n}")).ok()?;
                let bytes = disk_length(&f).ok()?;
                let letters = ('A'..='Z').filter(|&l| volume_disks(l).contains(&n)).collect();
                Some(DiskInfo { number: n, bytes, letters })
            })
            .collect()
    }

    /// Disks we must never wipe: the one holding the system drive and the one this exe runs from.
    fn protected_disks() -> io::Result<Vec<u32>> {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let mut disks = volume_disks(sys.chars().next().unwrap_or('C').to_ascii_uppercase());
        if disks.is_empty() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "cannot determine the system disk; refusing (run as administrator)"));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(l) = exe.to_string_lossy().trim_start_matches(r"\\?\").chars().next() {
                disks.extend(volume_disks(l.to_ascii_uppercase()));
            }
        }
        Ok(disks)
    }

    /// Wipe physical disk `n` completely. Destroys all data and the partition table. Needs administrator.
    pub fn wipe_disk(n: u32, method: Method, stop: &AtomicBool, progress: &mut dyn FnMut(usize, u64, u64)) -> io::Result<()> {
        if protected_disks()?.contains(&n) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("disk {n} holds the system or this program; refusing")));
        }
        // Lock + dismount every volume on the disk, hold the handles for the whole wipe.
        let mut locks = vec![];
        for l in ('A'..='Z').filter(|&l| volume_disks(l).contains(&n)) {
            let v = open_rw(&format!(r"\\.\{l}:"))?;
            // SAFETY: control codes without output buffers.
            unsafe {
                ioctl(&v, FSCTL_LOCK_VOLUME, ptr::null_mut(), 0).map_err(|e| io::Error::new(e.kind(), format!("cannot lock {l}: (files open?) {e}")))?;
                ioctl(&v, FSCTL_DISMOUNT_VOLUME, ptr::null_mut(), 0)?;
            }
            locks.push(v);
        }
        let mut f = open_rw(&format!(r"\\.\PhysicalDrive{n}"))?;
        let len = disk_length(&f)?;
        // Best effort: drop the partition layout so Windows allows writes to the first sectors.
        // SAFETY: no buffers.
        let _ = unsafe { ioctl(&f, IOCTL_DISK_DELETE_DRIVE_LAYOUT, ptr::null_mut(), 0) };
        wipe_device(&mut f, len, method, stop, &mut |pass, done| progress(pass, done, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Pass, CHUNK};
    use std::io::{Seek, SeekFrom, Write};
    use std::sync::atomic::Ordering;

    fn tmpfile(len: u64, fill: u8) -> (std::path::PathBuf, File) {
        let p = std::env::temp_dir().join(format!("eraseium-dev-{}-{fill}", std::process::id()));
        std::fs::write(&p, vec![fill; len as usize]).unwrap();
        let f = std::fs::OpenOptions::new().read(true).write(true).open(&p).unwrap();
        (p, f)
    }

    #[test]
    fn nist_wipe_replaces_everything() {
        let len = 2 * CHUNK as u64 + 4096;
        let (p, mut f) = tmpfile(len, 0xAA);
        let stop = AtomicBool::new(false);
        wipe_device(&mut f, len, Method::Nist, &stop, &mut |_, _| {}).unwrap();
        drop(f);
        let data = std::fs::read(&p).unwrap();
        assert_eq!(data.len() as u64, len);
        assert!(data.iter().filter(|&&b| b == 0xAA).count() < data.len() / 50);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn dod_wipe_verifies_and_changes_data() {
        let len = CHUNK as u64 + 8192;
        let (p, mut f) = tmpfile(len, 0x55);
        let stop = AtomicBool::new(false);
        wipe_device(&mut f, len, Method::Dod, &stop, &mut |_, _| {}).unwrap();
        drop(f);
        let data = std::fs::read(&p).unwrap();
        assert!(data.iter().filter(|&&b| b == 0x55).count() < data.len() / 50);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn verify_detects_corruption_and_stop_aborts() {
        let len = CHUNK as u64;
        let (p, mut f) = tmpfile(len, 0);
        let seed = [7u8; 32];
        let stop = AtomicBool::new(false);
        overwrite_pass_cb(&mut f, len, Pass::Random, seed, &stop, &mut |_| {}).unwrap();
        verify_pass(&mut f, len, Pass::Random, seed, &stop, 1, &mut |_| {}).unwrap();
        f.seek(SeekFrom::Start(100)).unwrap();
        f.write_all(&[0x00, 0x00, 0x00, 0x00]).unwrap();
        assert!(verify_pass(&mut f, len, Pass::Random, seed, &stop, 1, &mut |_| {}).is_err());
        stop.store(true, Ordering::Relaxed);
        assert!(overwrite_pass_cb(&mut f, len, Pass::Fill(0), seed, &stop, &mut |_| {}).is_err());
        drop(f);
        std::fs::remove_file(p).unwrap();
    }
}
