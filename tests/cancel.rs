//! Own test binary: CANCEL is a process-wide flag and would break parallel unit tests.
use eraseium::{shred_file, shred_path, Method, CANCEL};
use std::sync::atomic::Ordering;

#[test]
fn cancelled_shred_leaves_the_file_and_reports_interrupted() {
    let p = std::env::temp_dir().join(format!("eraseium-cancel-{}.bin", std::process::id()));
    std::fs::write(&p, vec![7u8; 4 << 20]).unwrap();
    // one test only: tests in a binary run in parallel and would race on CANCEL
    let d = std::env::temp_dir().join(format!("eraseium-cancel-dir-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("a.txt"), b"secret").unwrap();
    CANCEL.store(true, Ordering::Relaxed);
    let e = shred_file(&p, Method::Nist).unwrap_err();
    let dir_errs = shred_path(&d, Method::Nist); // stopped before any file started
    CANCEL.store(false, Ordering::Relaxed);
    assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
    assert_eq!(std::fs::metadata(&p).unwrap().len(), 4 << 20); // not deleted, not truncated
    assert!(!dir_errs.is_empty(), "a stopped folder must not look like success");
    assert_eq!(std::fs::read(d.join("a.txt")).unwrap(), b"secret");
    std::fs::remove_file(p).unwrap();
    std::fs::remove_dir_all(d).unwrap();
}
