//! Runs the real CLI: the report must cover what happened, including failures.
use std::process::Command;

#[test]
fn prompt_names_every_target_and_no_keeps_everything() {
    use std::io::Write;
    let d = std::env::temp_dir().join(format!("eraseium-cli-prompt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("folder")).unwrap();
    std::fs::write(d.join("folder").join("x.txt"), b"keep").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_eraseium"))
        .env("APPDATA", &d)
        .arg(d.join("folder"))
        .arg(std::env::var_os("SystemRoot").unwrap())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"no\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(&format!("{}  (folder, 1 file)", d.join("folder").display())), "{text}");
    assert!(text.contains("(protected, will be refused)"), "{text}");
    assert_eq!(out.status.code(), Some(1));
    assert!(d.join("folder").join("x.txt").exists());
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn report_lists_shredded_and_failed_targets() {
    let d = std::env::temp_dir().join(format!("eraseium-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let (ok, missing, report) = (d.join("ok.txt"), d.join("missing.txt"), d.join("r.json"));
    std::fs::write(&ok, b"secret").unwrap();
    // own APPDATA: shredding `ok.txt` must not clean the developer's real Recent\ok.txt.lnk
    let out = Command::new(env!("CARGO_BIN_EXE_eraseium")).env("APPDATA", &d).arg(&ok).arg(&missing).arg("--report").arg(&report).arg("-y").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "a failed target must fail the run");
    assert!(!ok.exists());
    let r: serde_json::Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert_eq!(r["files_attempted"], 1);
    assert_eq!(r["stopped"], false);
    let failed: Vec<&str> = r["failures"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert_eq!(failed, vec![missing.display().to_string()]);
    std::fs::remove_dir_all(d).unwrap();
}
