//! Shred engine: overwrite file contents, scramble the name, delete.
//! Reliable on HDD; on SSD/NVMe overwrite is best-effort (see PLAN.md §3).

use rand::{RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rayon::prelude::*;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const CHUNK: usize = 1 << 20; // 1 MiB sequential writes; a multiple of 4096 as raw disks need

mod method;
pub use method::{Group, Method, Pass, Spec, SPECS};
use method::PassGen;

fn open_for_overwrite(path: &Path) -> io::Result<File> {
    // Buffered writes plus sync_all per pass: WRITE_THROUGH measured 2x slower here.
    // FILE_FLAG_NO_BUFFERING with aligned buffers is an option if benchmarks ever favour it.
    OpenOptions::new().read(true).write(true).open(path)
}

/// Read-only handle that bypasses the OS file cache, so a read-back really comes from the disk.
#[cfg(windows)]
fn open_uncached(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path)
}

// Elsewhere the read-back goes through the OS cache, so verify is weaker; O_DIRECT would fix that.
#[cfg(not(windows))]
fn open_uncached(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Progress events for `shred_path_cb` / `shred_file_cb`.
pub enum Event<'a> {
    /// Pass `pass` (1-based) of `passes` has written `done` of `len` bytes of `path`.
    Pass { path: &'a Path, pass: usize, passes: usize, done: u64, len: u64 },
    /// Read-back verification of the last pass: `done` of `len` bytes compared.
    Verify { path: &'a Path, done: u64, len: u64 },
    /// `path` is finished (shredded or failed).
    Done { path: &'a Path, result: &'a io::Result<()> },
}

/// Set to stop shredding: files in progress stop mid-pass (left partly overwritten, never restored), unstarted files are skipped.
pub static CANCEL: AtomicBool = AtomicBool::new(false);

fn cancelled() -> bool {
    CANCEL.load(Ordering::Relaxed)
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "stopped (file may be partly overwritten)")
}

/// Write one full pass over `len` bytes from the start of `f`, then flush.
/// Calls `progress(bytes_written)` at the start and after each chunk.
/// `seed` drives Random passes so `verify_pass` can replay them. Setting `stop` aborts between chunks.
pub fn overwrite_pass_cb(f: &mut File, len: u64, pass: Pass, seed: [u8; 32], stop: &AtomicBool, progress: &mut dyn FnMut(u64)) -> io::Result<()> {
    let mut buf = vec![0u8; CHUNK];
    let mut pg = PassGen::new(pass, seed);
    f.seek(SeekFrom::Start(0))?;
    let mut left = len;
    progress(0);
    while left > 0 {
        if stop.load(Ordering::Relaxed) {
            return Err(interrupted());
        }
        let n = left.min(CHUNK as u64) as usize;
        if pg.in_place() {
            // encrypt what is on disk now: read the chunk, XOR the keystream, write it back
            f.read_exact(&mut buf[..n])?;
            f.seek(SeekFrom::Current(-(n as i64)))?;
        }
        pg.fill(&mut buf[..n], len - left);
        f.write_all(&buf[..n])?;
        left -= n as u64;
        progress(len - left);
    }
    f.sync_all()?;
    progress(len);
    Ok(())
}

/// Read `len` bytes back from the start and compare with what `pass`/`seed` wrote.
/// Each read asks for a multiple of `round` bytes (4096 for an uncached file handle, whose last read
/// stops short at the end of the file; 1 for a disk, whose length is already whole sectors).
pub fn verify_pass(f: &mut File, len: u64, pass: Pass, seed: [u8; 32], stop: &AtomicBool, round: usize, progress: &mut dyn FnMut(u64)) -> io::Result<()> {
    let mut pg = PassGen::new(pass, seed);
    let mut want = vec![0u8; CHUNK];
    // uncached reads need a sector-aligned buffer: take a 4096-aligned window of a larger one
    let mut raw = vec![0u8; CHUNK + 4096];
    let at = raw.as_ptr().align_offset(4096);
    let got = &mut raw[at..at + CHUNK];
    f.seek(SeekFrom::Start(0))?;
    let mut done = 0u64;
    progress(0);
    while done < len {
        if stop.load(Ordering::Relaxed) {
            return Err(interrupted());
        }
        let n = (len - done).min(CHUNK as u64) as usize;
        pg.fill(&mut want[..n], done);
        let ask = n.next_multiple_of(round); // CHUNK is a multiple of 4096, so ask <= CHUNK
        let mut have = 0;
        while have < n {
            match f.read(&mut got[have..ask])? {
                0 => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("verify: file ended at byte {}", done + have as u64))),
                k => have += k,
            }
        }
        if want[..n] != got[..n] {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("verify failed in bytes {done}..{}", done + n as u64)));
        }
        done += n as u64;
        progress(done);
    }
    Ok(())
}

/// Shred a single regular file. Symlinks are unlinked, never followed.
pub fn shred_file(path: &Path, method: Method) -> io::Result<()> {
    shred_file_cb(path, method, &|_| {})
}

/// `shred_file` that reports per-pass progress as `Event::Pass`.
pub fn shred_file_cb(path: &Path, method: Method, on: &(dyn Fn(&Event) + Sync)) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        #[cfg(windows)]
        {
            // junctions and folder links only go away with RemoveDirectory; the target is not touched
            use std::os::windows::fs::FileTypeExt;
            if meta.file_type().is_symlink_dir() {
                return fs::remove_dir(path);
            }
        }
        return fs::remove_file(path);
    }
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    if let Some(n) = link_count(path).filter(|&n| n > 1) {
        // overwriting would also destroy the other names' data (BleachBit refuses these too)
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("file has {n} hard links; refusing to overwrite shared data")));
    }
    let mut perm = meta.permissions();
    if perm.readonly() {
        perm.set_readonly(false);
        fs::set_permissions(path, perm)?;
    }
    let len = meta.len();
    // Alternate data streams keep their own clusters; overwrite (and verify) them too.
    for (stream, size) in list_streams(path) {
        let mut sp = path.as_os_str().to_owned();
        sp.push(&stream);
        overwrite_target(Path::new(&sp), size, method, &mut |_, _| {}, &mut |_| {})?;
    }
    let passes = method.passes().len();
    overwrite_target(
        path,
        len,
        method,
        &mut |pass, done| on(&Event::Pass { path, pass, passes, done, len }),
        &mut |done| on(&Event::Verify { path, done, len }),
    )?;
    // Hide the original name before unlinking. Same length as the old name: a longer one can grow the
    // directory index and leave more name remnants.
    // One rename is enough to hide the name from a normal undelete.
    let len = path.file_name().map_or(8, name_len).max(1);
    let mut rng = ChaCha8Rng::from_entropy();
    let mut tag = vec![0u8; len];
    let mut renamed = None;
    for _ in 0..8 {
        rng.fill_bytes(&mut tag);
        let name: String = tag.iter().map(|b| (b'a' + b % 26) as char).collect();
        let cand = path.with_file_name(name);
        if !cand.exists() {
            renamed = Some(cand);
            break;
        }
    }
    match renamed.and_then(|r| fs::rename(path, &r).ok().map(|()| r)) {
        Some(r) => fs::remove_file(r),
        None => fs::remove_file(path),
    }
}

/// Every pass of `method` over the first `len` bytes of `target` (a file or `file:stream`), the
/// uncached read-back if the method has one, then truncate. `on_pass(pass, done)` is 1-based.
fn overwrite_target(target: &Path, len: u64, method: Method, on_pass: &mut dyn FnMut(usize, u64), on_verify: &mut dyn FnMut(u64)) -> io::Result<()> {
    let mut f = open_for_overwrite(target)?;
    let mut last = None;
    for (i, &p) in method.passes().iter().enumerate() {
        let mut seed = [0u8; 32];
        ChaCha8Rng::from_entropy().fill_bytes(&mut seed);
        overwrite_pass_cb(&mut f, len, p, seed, &CANCEL, &mut |done| on_pass(i + 1, done))?;
        last = Some((p, seed));
    }
    if let (true, Some((p, seed))) = (method.verify(), last) {
        // a second, uncached handle: reading through `f` would be served from the RAM cache
        verify_pass(&mut open_uncached(target)?, len, p, seed, &CANCEL, 4096, on_verify)?;
    }
    f.set_len(0)?;
    f.sync_all()
}

/// Name length as the file system counts it. Windows counts UTF-16 units; `OsStr::len` counts up to
/// 3 bytes per character, and a 255-character limit then makes the rename fail on long non-ASCII names.
fn name_len(n: &std::ffi::OsStr) -> usize {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        n.encode_wide().count()
    }
    #[cfg(not(windows))]
    {
        n.len()
    }
}

/// Number of hard links to the file (None when unknown).
#[cfg(windows)]
fn link_count(path: &Path) -> Option<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let f = File::open(path).ok()?;
    // SAFETY: valid open handle, zeroed out-struct of the right type.
    unsafe {
        let mut i: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        (GetFileInformationByHandle(f.as_raw_handle() as _, &mut i) != 0).then_some(i.nNumberOfLinks)
    }
}

#[cfg(not(windows))]
fn link_count(_: &Path) -> Option<u32> {
    None
}

/// Named NTFS streams of `path` as (":name", size); the default stream is skipped.
#[cfg(windows)]
pub fn list_streams(path: &Path) -> Vec<(String, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindFirstStreamW, FindNextStreamW, WIN32_FIND_STREAM_DATA,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut out = vec![];
    // SAFETY: `wide` is NUL-terminated; `data` is a valid out-struct; handle closed below.
    unsafe {
        let mut data: WIN32_FIND_STREAM_DATA = std::mem::zeroed();
        let h = FindFirstStreamW(wide.as_ptr(), 0, &mut data as *mut _ as *mut _, 0);
        if h == INVALID_HANDLE_VALUE {
            return out; // not NTFS or no streams info: nothing to do
        }
        loop {
            let n = data.cStreamName.iter().position(|&c| c == 0).unwrap_or(data.cStreamName.len());
            let full = String::from_utf16_lossy(&data.cStreamName[..n]);
            if let Some(name) = full.strip_suffix(":$DATA") {
                if name.len() > 1 {
                    out.push((name.to_string(), data.StreamSize as u64));
                }
            }
            if FindNextStreamW(h, &mut data as *mut _ as *mut _) == 0 {
                break;
            }
        }
        FindClose(h);
    }
    out
}

#[cfg(not(windows))]
pub fn list_streams(_: &Path) -> Vec<(String, u64)> {
    vec![]
}

/// Shred everything inside `dir`, keeping `dir` itself.
pub fn shred_children(dir: &Path, method: Method) -> Vec<(PathBuf, io::Error)> {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => return vec![(dir.to_path_buf(), e)],
    };
    rd.flatten().flat_map(|e| shred_path(&e.path(), method)).collect()
}

/// Empty each reachable `X:\$Recycle.Bin\<SID>` folder (other users' need admin).
pub fn shred_recycle_bins(method: Method) -> Vec<(PathBuf, io::Error)> {
    let mut errs = vec![];
    for drive in b'A'..=b'Z' {
        let bin = PathBuf::from(format!("{}:\\$Recycle.Bin", drive as char));
        if let Ok(rd) = fs::read_dir(&bin) {
            for sid in rd.flatten() {
                if sid.path().is_dir() {
                    errs.extend(shred_children(&sid.path(), method));
                }
            }
        }
    }
    errs
}

/// (file count, total bytes) under `path`, for reports. Symlinks not followed.
pub fn tree_stats(path: &Path) -> (u64, u64) {
    let Ok(m) = fs::symlink_metadata(path) else { return (0, 0) };
    if !m.is_dir() {
        return (1, m.len());
    }
    let (mut files, mut dirs) = (vec![], vec![]);
    if collect(path, &mut files, &mut dirs).is_err() {
        return (0, 0);
    }
    let bytes = files.iter().filter_map(|p| fs::symlink_metadata(p).ok()).map(|m| m.len()).sum();
    (files.len() as u64, bytes)
}

pub mod drive;
pub mod free;
pub mod recover;
pub mod undelete;
pub mod traces;
pub mod power;

fn collect(dir: &Path, files: &mut Vec<PathBuf>, dirs: &mut Vec<PathBuf>) -> io::Result<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        let ft = fs::symlink_metadata(&p)?.file_type();
        if ft.is_dir() {
            collect(&p, files, dirs)?;
            dirs.push(p);
        } else {
            files.push(p);
        }
    }
    Ok(())
}

/// Refuse roots like `C:\` or `/`, and folders whose loss breaks Windows or wipes whole accounts:
/// the Windows folder, Program Files, ProgramData, your profile folder and the folder holding all
/// profiles. Files and folders inside them stay allowed. Missing paths count as protected.
pub fn is_protected(path: &Path) -> bool {
    let Ok(p) = fs::canonicalize(path) else { return true };
    if p.parent().is_none() {
        return true;
    }
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let profiles = profile.as_ref().and_then(|d| d.parent()).map(Path::to_path_buf);
    ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"]
        .iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .chain(profile)
        .chain(profiles)
        .filter_map(|d| fs::canonicalize(d).ok())
        .any(|d| d == p)
}

/// Shred a file or a whole directory tree (files in parallel). Returns per-path failures.
pub fn shred_path(path: &Path, method: Method) -> Vec<(PathBuf, io::Error)> {
    shred_path_cb(path, method, &|_| {})
}

/// Like `shred_path`, and reports `Event`s (from worker threads, files run in parallel).
pub fn shred_path_cb(path: &Path, method: Method, on: &(dyn Fn(&Event) + Sync)) -> Vec<(PathBuf, io::Error)> {
    let paths = if is_protected(path) { vec![] } else { traces::paths_under(path) };
    let errs = shred_inner(path, method, on);
    if errs.is_empty() {
        traces::clean_recent(&paths); // the Recent shortcut would still show the file's name and path
    }
    errs
}

fn shred_inner(path: &Path, method: Method, on: &(dyn Fn(&Event) + Sync)) -> Vec<(PathBuf, io::Error)> {
    if is_protected(path) {
        return vec![(path.to_path_buf(), io::Error::new(io::ErrorKind::PermissionDenied, "protected or missing path"))];
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) => return vec![(path.to_path_buf(), e)],
    };
    if !meta.is_dir() {
        let r = shred_file_cb(path, method, on);
        on(&Event::Done { path, result: &r });
        return r.err().map(|e| vec![(path.to_path_buf(), e)]).unwrap_or_default();
    }
    let (mut files, mut dirs) = (vec![], vec![]);
    if let Err(e) = collect(path, &mut files, &mut dirs) {
        return vec![(path.to_path_buf(), e)];
    }
    let mut errs: Vec<_> = files
        .par_iter()
        .filter_map(|f| {
            if cancelled() {
                return None; // never started: untouched
            }
            let r = shred_file_cb(f, method, on);
            on(&Event::Done { path: f, result: &r });
            r.err().map(|e| (f.clone(), e))
        })
        .collect();
    if cancelled() {
        // files are still there, so the folders cannot go; unstarted files left no error of their own
        errs.push((path.to_path_buf(), interrupted()));
        return errs;
    }
    dirs.push(path.to_path_buf()); // children were pushed before parents
    for d in dirs {
        if let Err(e) = fs::remove_dir(&d) {
            errs.push((d, e));
        }
    }
    errs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("eraseium-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn hard_linked_file_is_refused_and_its_data_kept() {
        let d = tmp("hardlink");
        let (a, b) = (d.join("a.bin"), d.join("b.bin"));
        fs::write(&a, b"shared data").unwrap();
        fs::hard_link(&a, &b).unwrap();
        if cfg!(windows) {
            assert!(shred_file(&a, Method::Nist).is_err());
            assert_eq!(fs::read(&b).unwrap(), b"shared data");
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn renamed_name_keeps_the_original_length() {
        let d = tmp("rename");
        let p = d.join("secret-plan.txt");
        fs::write(&p, b"x").unwrap();
        shred_file(&p, Method::Nist).unwrap();
        assert!(fs::read_dir(&d).unwrap().next().is_none());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn pass_overwrites_content() {
        let d = tmp("pass");
        let p = d.join("a.bin");
        fs::write(&p, vec![0xAAu8; 3 * CHUNK + 17]).unwrap();
        let mut f = OpenOptions::new().write(true).open(&p).unwrap();
        overwrite_pass_cb(&mut f, 3 * CHUNK as u64 + 17, Pass::Fill(0), [0; 32], &AtomicBool::new(false), &mut |_| {}).unwrap();
        drop(f);
        assert!(fs::read(&p).unwrap().iter().all(|&b| b == 0));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn shreds_readonly_file_and_tree() {
        let d = tmp("tree");
        let sub = d.join("sub");
        fs::create_dir(&sub).unwrap();
        let ro = sub.join("ro.txt");
        fs::write(&ro, b"secret").unwrap();
        let mut perm = fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&ro, perm).unwrap();
        fs::write(d.join("empty"), b"").unwrap();
        let errs = shred_path(&d, Method::Dod);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!d.exists());
    }

    #[cfg(windows)]
    #[test]
    fn shreds_alternate_data_stream() {
        let d = tmp("ads");
        let p = d.join("f.txt");
        fs::write(&p, b"main").unwrap();
        fs::write(d.join("f.txt:hidden"), b"secret stream").unwrap();
        assert_eq!(list_streams(&p), vec![(":hidden".to_string(), 13)]);
        assert!(shred_path(&d, Method::Nist).is_empty());
        assert!(!d.exists());
    }

    #[test]
    fn reports_each_pass_with_progress() {
        use std::sync::Mutex;
        let d = tmp("events");
        let p = d.join("big.bin");
        fs::write(&p, vec![1u8; 2 * CHUNK + 5]).unwrap();
        let seen = Mutex::new(vec![]);
        shred_file_cb(&p, Method::Dod, &|ev| {
            if let Event::Pass { pass, passes, done, len, .. } = ev {
                seen.lock().unwrap().push((*pass, *passes, *done, *len));
            }
        })
        .unwrap();
        let s = seen.into_inner().unwrap();
        let len = 2 * CHUNK as u64 + 5;
        for pass in 1..=3 {
            assert!(s.contains(&(pass, 3, 0, len)), "pass {pass} start missing");
            assert!(s.contains(&(pass, 3, len, len)), "pass {pass} end missing");
        }
        assert!(!p.exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn every_method_shreds_a_file_including_verify() {
        let d = tmp("allmethods");
        for sp in SPECS {
            let p = d.join(sp.id);
            fs::write(&p, vec![0x42u8; CHUNK + 7]).unwrap();
            let verified = std::sync::atomic::AtomicBool::new(false);
            shred_file_cb(&p, sp.method, &|ev| {
                if let Event::Verify { done, len, .. } = ev {
                    if done == len {
                        verified.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            })
            .unwrap_or_else(|e| panic!("{}: {e}", sp.id));
            assert!(!p.exists(), "{}", sp.id);
            assert_eq!(verified.into_inner(), sp.verify, "{}", sp.id);
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn aes_pass_encrypts_in_place_and_is_reversible_with_the_same_seed() {
        let d = tmp("aes");
        let p = d.join("f.bin");
        let original: Vec<u8> = (0..(2 * CHUNK + 123)).map(|i| (i % 251) as u8).collect();
        fs::write(&p, &original).unwrap();
        let mut f = OpenOptions::new().read(true).write(true).open(&p).unwrap();
        let len = original.len() as u64;
        overwrite_pass_cb(&mut f, len, Pass::Aes256, [9; 32], &CANCEL, &mut |_| {}).unwrap();
        let enc = fs::read(&p).unwrap();
        assert_eq!(enc.len(), original.len());
        assert!(enc.iter().zip(&original).filter(|(a, b)| a == b).count() < original.len() / 50);
        overwrite_pass_cb(&mut f, len, Pass::Aes256, [9; 32], &CANCEL, &mut |_| {}).unwrap(); // CTR: same keystream undoes it
        drop(f);
        assert_eq!(fs::read(&p).unwrap(), original);
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn long_non_ascii_name_is_renamed_before_delete() {
        assert_eq!(name_len(std::ffi::OsStr::new("şifre.txt")), 9);
        let d = tmp("longname");
        let p = d.join(format!("{}.txt", "秘".repeat(200))); // 204 characters, 604 bytes
        fs::write(&p, b"x").unwrap();
        // the same-length random name must be legal: renaming by hand proves it
        let renamed = p.with_file_name("a".repeat(name_len(p.file_name().unwrap())));
        fs::rename(&p, &renamed).unwrap();
        fs::rename(&renamed, &p).unwrap();
        shred_file(&p, Method::Nist).unwrap();
        assert!(fs::read_dir(&d).unwrap().next().is_none());
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn junction_is_removed_and_its_target_kept() {
        let d = tmp("junction");
        let (victim, target) = (d.join("victim"), d.join("target"));
        fs::create_dir_all(&victim).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), b"keep").unwrap();
        let ok = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(victim.join("link")).arg(&target).output().unwrap().status.success();
        assert!(ok, "mklink /J failed");
        let errs = shred_path(&victim, Method::Nist);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!victim.exists());
        assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"keep");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn uncached_verify_handles_odd_lengths_and_catches_damage() {
        let d = tmp("uncached");
        let p = d.join("f.bin");
        let len = 2 * CHUNK as u64 + 4097 + 3; // last read is a short one at the end of the file
        fs::write(&p, vec![0u8; len as usize]).unwrap();
        let stop = AtomicBool::new(false);
        let mut f = OpenOptions::new().read(true).write(true).open(&p).unwrap();
        overwrite_pass_cb(&mut f, len, Pass::Random, [3; 32], &stop, &mut |_| {}).unwrap();
        verify_pass(&mut open_uncached(&p).unwrap(), len, Pass::Random, [3; 32], &stop, 4096, &mut |_| {}).unwrap();
        f.seek(SeekFrom::Start(len - 2)).unwrap();
        f.write_all(&[0, 0]).unwrap();
        f.sync_all().unwrap();
        drop(f);
        let e = verify_pass(&mut open_uncached(&p).unwrap(), len, Pass::Random, [3; 32], &stop, 4096, &mut |_| {}).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn refuses_system_and_profile_folders_but_not_their_contents() {
        let var = |v: &str| PathBuf::from(std::env::var_os(v).unwrap());
        for p in [var("SystemRoot"), var("ProgramFiles"), var("USERPROFILE"), var("USERPROFILE").parent().unwrap().to_path_buf()] {
            assert!(is_protected(&p), "{} must be refused", p.display());
            assert!(is_protected(&PathBuf::from(format!("{}\\", p.display()))), "{}\\ must be refused", p.display());
        }
        assert!(!is_protected(&var("SystemRoot").join("win.ini")));
        let d = tmp("notprotected"); // under the profile's AppData: inside, so allowed
        assert!(!is_protected(&d));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn refuses_root() {
        let root = fs::canonicalize(std::env::temp_dir()).unwrap().ancestors().last().unwrap().to_path_buf();
        assert!(is_protected(&root));
        assert!(!shred_path(&root, Method::Nist).is_empty());
    }
}
