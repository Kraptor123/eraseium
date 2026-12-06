//! Windows leaves traces of a file besides its data: a Recent shortcut (name, path, dates) and a thumbnail
//! in Explorer's thumbnail cache. Shredding the file alone leaves both behind.
//! Not handled (see README): NTFS $LogFile/$UsnJrnl name records, Jump Lists, shadow copies, File History.

use crate::{shred_file, Method};
use std::path::{Path, PathBuf};

fn dir_under(var: &str, rel: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(|b| PathBuf::from(b).join(rel))
}

/// Shred the `Recent\<name>.lnk` shortcut of each shredded path. Returns how many were shredded.
pub fn clean_recent(paths: &[PathBuf]) -> usize {
    if cfg!(test) {
        return 0; // unit tests shred names like `f.txt`: never touch the developer's own Recent folder
    }
    dir_under("APPDATA", r"Microsoft\Windows\Recent").map_or(0, |recent| clean_recent_in(&recent, paths))
}

fn clean_recent_in(recent: &Path, paths: &[PathBuf]) -> usize {
    paths
        .iter()
        .filter(|p| {
            let Some(name) = p.file_name() else { return false };
            let mut lnk = recent.join(name).into_os_string();
            lnk.push(".lnk");
            let Ok(bytes) = std::fs::read(&lnk) else { return false };
            // A shortcut to another file with the same name is not ours: keep it.
            // No readable target (most folder shortcuts): fall back to matching by name.
            // both sides trimmed: `absolute` keeps the trailing `\` that tab completion adds to folders
            let ours = lnk_target(&bytes).is_none_or(|t| t.trim_end_matches('\\').eq_ignore_ascii_case(p.to_string_lossy().trim_end_matches('\\')));
            ours && shred_file(Path::new(&lnk), Method::Nist).is_ok()
        })
        .count()
}

/// The local target path in a shortcut's LinkInfo block (MS-SHLLINK 2.3), or None when it has none
/// or stores it only in the ANSI code page with non-ASCII bytes (not decoded here).
fn lnk_target(b: &[u8]) -> Option<String> {
    let u32at = |s: &[u8], o: usize| s.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as usize);
    if u32at(b, 0)? != 0x4C {
        return None;
    }
    let flags = u32at(b, 0x14)?;
    let mut o = 0x4C;
    if flags & 1 != 0 {
        o += 2 + b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as usize)?; // skip the ID list
    }
    if flags & 2 == 0 {
        return None; // no LinkInfo
    }
    let li = b.get(o..o + u32at(b, o)?)?;
    if u32at(li, 8)? & 1 == 0 {
        return None; // no local path
    }
    if u32at(li, 4)? >= 0x24 {
        let wide = |at: usize| -> Option<String> {
            let w: Vec<u16> = li.get(at..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
            Some(String::from_utf16_lossy(&w))
        };
        return Some(wide(u32at(li, 0x1C)?)? + &wide(u32at(li, 0x20)?)?);
    }
    let ansi = |at: usize| -> Option<String> {
        let s: Vec<u8> = li.get(at..)?.iter().copied().take_while(|&c| c != 0).collect();
        s.is_ascii().then(|| String::from_utf8(s).unwrap())
    };
    Some(ansi(u32at(li, 0x10)?)? + &ansi(u32at(li, 0x18)?)?)
}

/// Shred Explorer's thumbnail/icon caches (they regenerate). Returns (shredded, failed): Explorer keeps
/// some open, so failures are normal while it runs; they work after signing out or from another account.
pub fn clean_thumbnails() -> (usize, usize) {
    let Some(dir) = dir_under("LOCALAPPDATA", r"Microsoft\Windows\Explorer") else { return (0, 0) };
    let (mut ok, mut bad) = (0, 0);
    let Ok(rd) = std::fs::read_dir(&dir) else { return (0, 0) };
    for e in rd.flatten() {
        let p = e.path();
        let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if (n.starts_with("thumbcache_") || n.starts_with("iconcache_")) && n.ends_with(".db") {
            if shred_file(&p, Method::Nist).is_ok() { ok += 1 } else { bad += 1 }
        }
    }
    (ok, bad)
}

/// Stop Explorer (it keeps the caches open), shred the thumbnail/icon caches, start Explorer again.
/// Side effect the caller must warn about: open Explorer windows close and the taskbar blinks.
/// Returns (shredded, still locked).
#[cfg(windows)]
pub fn clean_thumbnails_restart_explorer() -> (usize, usize) {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::time::Duration;
    const NO_WINDOW: u32 = 0x0800_0000;
    let run = |prog: &str, args: &[&str]| Command::new(prog).args(args).creation_flags(NO_WINDOW).output();
    // Folder windows live inside explorer.exe and die with it: note them now, reopen them afterwards.
    let open_folders: Vec<String> = run(
        "powershell",
        &["-NoProfile", "-Command", "(New-Object -ComObject Shell.Application).Windows() | ForEach-Object { $_.Document.Folder.Self.Path }"],
    )
    .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
    .unwrap_or_default();
    let (mut ok, mut bad) = (0, 0);
    for _ in 0..3 {
        let _ = run("taskkill", &["/F", "/IM", "explorer.exe"]);
        std::thread::sleep(Duration::from_millis(700));
        let (o, b) = clean_thumbnails();
        ok += o;
        bad = b;
        if b == 0 {
            break; // Windows may restart Explorer by itself between tries; then it locks the files again
        }
    }
    let running = run("tasklist", &["/FI", "IMAGENAME eq explorer.exe", "/NH"]).is_ok_and(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains("explorer.exe"));
    if !running {
        let _ = Command::new("explorer.exe").spawn();
    }
    let up = || run("tasklist", &["/FI", "IMAGENAME eq explorer.exe", "/NH"]).is_ok_and(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains("explorer.exe"));
    for _ in 0..20 {
        if up() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    std::thread::sleep(Duration::from_millis(1500)); // let the shell finish starting
    let mut seen = std::collections::HashSet::new();
    for f in open_folders.iter().filter(|f| seen.insert(f.to_lowercase())).take(20) {
        let _ = Command::new("explorer.exe").arg(f).spawn();
    }
    (ok, bad)
}

#[cfg(not(windows))]
pub fn clean_thumbnails_restart_explorer() -> (usize, usize) {
    (0, 0)
}

/// Absolute paths of `path` and everything under it, collected before it is shredded.
pub fn paths_under(path: &Path) -> Vec<PathBuf> {
    let Ok(root) = std::path::absolute(path) else { return vec![] };
    let mut v = vec![];
    if root.is_dir() {
        let mut files = vec![];
        let _ = crate::collect(&root, &mut files, &mut v);
        v.extend(files);
    }
    v.push(root);
    v
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// A real shortcut made by Windows' own shortcut writer, pointing at `target`.
    fn make_lnk(lnk: &Path, target: &Path) {
        let quote = |p: &Path| p.display().to_string().replace('\'', "''"); // a ' in the path (user O'Brien) ends the string
        let ps = format!("$s = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath = '{}'; $s.Save()", quote(lnk), quote(target));
        let ok = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &ps]).status().unwrap().success();
        assert!(ok, "could not create {}", lnk.display());
    }

    #[test]
    fn only_shortcuts_to_the_shredded_path_are_removed() {
        // long form: a TEMP like C:\Users\RUNNER~1 (CI) differs from the long path the shortcut stores
        let tmp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let tmp = PathBuf::from(tmp.to_string_lossy().trim_start_matches(r"\\?\"));
        let d = tmp.join(format!("eraseium-recent-o'brien-{}", std::process::id())); // ' tests the quoting
        let _ = std::fs::remove_dir_all(&d);
        let (recent, mine, other) = (d.join("Recent"), d.join("mine"), d.join("other"));
        for x in [&recent, &mine, &other] {
            std::fs::create_dir_all(x).unwrap();
        }
        let (a, b, b_elsewhere) = (mine.join("a.txt"), mine.join("b.txt"), other.join("b.txt"));
        for f in [&a, &b, &b_elsewhere] {
            std::fs::write(f, b"x").unwrap();
        }
        make_lnk(&recent.join("a.txt.lnk"), &a);
        make_lnk(&recent.join("b.txt.lnk"), &b_elsewhere); // same name, different file
        assert_eq!(lnk_target(&std::fs::read(recent.join("a.txt.lnk")).unwrap()).unwrap().to_lowercase(), a.display().to_string().to_lowercase());
        make_lnk(&recent.join("mine.lnk"), &mine);
        assert!(lnk_target(&std::fs::read(recent.join("mine.lnk")).unwrap()).is_some(), "folder shortcut must carry a target, or the name fallback hides the check");
        let mine_typed = PathBuf::from(format!("{}\\", mine.display())); // as tab completion types it
        assert_eq!(clean_recent_in(&recent, &[a.clone(), b.clone(), mine_typed]), 2);
        assert!(!recent.join("a.txt.lnk").exists());
        assert!(recent.join("b.txt.lnk").exists());
        assert!(!recent.join("mine.lnk").exists());
        std::fs::remove_dir_all(d).unwrap();
    }
}
