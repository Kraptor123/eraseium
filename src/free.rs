//! Free-space wipe: fill the volume with pattern files, then delete them.

use crate::{Method, Pass, CHUNK};
use rand::{RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const FILE_MAX: u64 = 1 << 30; // 1 GiB per file (FAT32-safe)
const SMALL_FILES: u32 = 100_000; // fixed cap for the tiny-file phase; enough for typical MFT slack

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Write files into `work` until the volume is full (or `limit` bytes). Returns bytes written.
fn fill_pass(work: &Path, pass: Pass, limit: Option<u64>, stop: &AtomicBool) -> io::Result<u64> {
    let mut buf = vec![0u8; CHUNK];
    let mut seed = [0u8; 32];
    ChaCha8Rng::from_entropy().fill_bytes(&mut seed);
    let mut pg = crate::method::PassGen::new(pass, seed);
    let mut total = 0u64;
    'files: for i in 0.. {
        let Ok(mut f) = File::create(work.join(format!("w{i}"))) else { break };
        let mut in_file = 0u64;
        while in_file < FILE_MAX {
            if stop.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted"));
            }
            let mut n = CHUNK as u64;
            if let Some(l) = limit {
                n = n.min(l - total);
                if n == 0 {
                    let _ = f.sync_all();
                    break 'files;
                }
            }
            let n = n as usize;
            buf[..n].fill(0); // no existing data in free space: AES pass degenerates to a pure keystream
            pg.fill(&mut buf[..n], in_file);
            if f.write_all(&buf[..n]).is_err() {
                break 'files; // volume full
            }
            in_file += n as u64;
            total += n as u64;
        }
        f.sync_all()?;
    }
    Ok(total)
}

/// Tiny files reuse leftover MFT records / directory slots that big files cannot reach.
fn small_files(work: &Path, stop: &AtomicBool) {
    let data = [0u8; 512];
    for i in 0..SMALL_FILES {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let ok = File::create(work.join(format!("s{i}"))).and_then(|mut f| f.write_all(&data));
        if ok.is_err() {
            return;
        }
    }
}

/// Wipe free space of the volume holding `dir`. Temp files are always removed, even on error/Ctrl-C.
/// WARNING: the volume is 100% full while this runs; other programs on it may fail.
pub fn wipe_free_space(dir: &Path, method: Method, stop: &AtomicBool) -> io::Result<u64> {
    // A crash or power loss leaves the filler behind and the disk 100% full: remove old ones first.
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".eraseium-wipe-")) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
    let work = dir.join(format!(".eraseium-wipe-{}", std::process::id()));
    fs::create_dir(&work)?;
    let _guard = Cleanup(work.clone());
    let mut total = 0;
    for &pass in method.passes() {
        total += fill_pass(&work, pass, None, stop)?;
        small_files(&work, stop);
        fs::remove_dir_all(&work)?;
        fs::create_dir(&work)?;
    }
    Ok(total)
}

/// After a free-space wipe, tell an SSD which blocks are free (TRIM) so the controller can erase them.
/// Uses `defrag X: /L` (needs administrator; fails harmlessly on HDDs). Returns the tool's message.
pub fn retrim(dir: &Path) -> io::Result<String> {
    let drive: String = dir.canonicalize()?.to_string_lossy().trim_start_matches(r"\\?\").chars().take(2).collect();
    if !drive.ends_with(':') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no drive letter"));
    }
    let out = std::process::Command::new("defrag").arg(&drive).arg("/L").output()?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).trim().to_string();
    // defrag can exit 0 while printing an error (with or without an "(0x..." code);
    // a real retrim prints a 100% completion report across locales ("100%" or "%100").
    let ok = out.status.success() && !text.contains("(0x") && text.contains("100") && text.contains('%');
    if ok { Ok(text) } else { Err(io::Error::other(text.lines().next().unwrap_or("defrag failed").to_string())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrim_never_claims_success_without_admin() {
        // not elevated in the test run: must be an Err, not a false "TRIM sent"
        let elevated = std::process::Command::new("net").arg("session").output().is_ok_and(|o| o.status.success());
        if !elevated {
            let e = retrim(&std::env::temp_dir()).unwrap_err();
            assert_ne!(e.to_string(), "no drive letter"); // the drive must be found; defrag itself refuses
        }
    }

    #[test]
    fn fill_respects_limit_and_cleans_up() {
        let d = std::env::temp_dir().join(format!("eraseium-free-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let stop = AtomicBool::new(false);
        let n = fill_pass(&d, Pass::Random, Some(3 * CHUNK as u64), &stop).unwrap();
        assert_eq!(n, 3 * CHUNK as u64);
        let on_disk: u64 = fs::read_dir(&d).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
        assert_eq!(on_disk, n);
        stop.store(true, Ordering::Relaxed);
        assert!(fill_pass(&d, Pass::Fill(0), Some(CHUNK as u64), &stop).is_err());
        fs::remove_dir_all(&d).unwrap();
    }
}
