//! Recovery check: how much of a known file can still be found in a raw volume/disk image.
//! Sector-level match (no filesystem parsing), so it works for any file type and fragmented data.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{self, Read};

const SEC: usize = 512;

pub struct Report {
    pub total: usize,     // full 512-byte sectors of the original (uniform ones excluded)
    pub found: usize,     // distinct original sectors seen at least once in the source
    pub longest_run: usize, // longest stretch found in original order on consecutive source sectors
    pub header_found: bool, // first sector of the original is present
    pub scanned: u64,
}

fn h(s: &[u8]) -> u64 {
    let mut x = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut x);
    x.finish()
}

fn uniform(s: &[u8]) -> bool {
    s.iter().all(|&b| b == s[0])
}

/// Opens a file, a disk image, or a raw volume given as `D:` (administrator).
pub(crate) fn open_source(source: &str) -> io::Result<File> {
    File::open(if source.len() == 2 && source.ends_with(':') { format!(r"\\.\{source}") } else { source.to_string() })
}

/// `source`: a file, a disk image, or a raw volume like `D:` (administrator).
pub fn scan(source: &str, original: &[u8]) -> io::Result<Report> {
    scan_reader(open_source(source)?, original)
}

/// Read exactly the clusters a file used to occupy (`"lcn:count,lcn:count"`, file order) and match them against the original.
pub fn check_extents(source: &str, original: &[u8], cluster: u64, extents: &str) -> io::Result<Report> {
    use std::io::{Seek, SeekFrom};
    let mut f = open_source(source)?;
    let mut data = Vec::new();
    for e in extents.split(',').filter(|e| !e.is_empty()) {
        let bad = || io::Error::new(io::ErrorKind::InvalidInput, format!("bad extent '{e}', want lcn:count"));
        let (l, c) = e.split_once(':').ok_or_else(bad)?;
        let (l, c): (u64, u64) = (l.parse().map_err(|_| bad())?, c.parse().map_err(|_| bad())?);
        let ctx = |what: &str, er: io::Error| io::Error::new(er.kind(), format!("{what} at lcn {l} x{c} clusters of {cluster} bytes: {er}"));
        let (Some(at), Some(bytes)) = (l.checked_mul(cluster), c.checked_mul(cluster)) else { return Err(bad()) };
        f.seek(SeekFrom::Start(at)).map_err(|er| ctx("seek", er))?;
        let mut left = usize::try_from(bytes).map_err(|_| bad())?;
        // only as much as the original is long: a typo like 1:99999999999 must not read terabytes into memory
        while left > 0 && data.len() < original.len() {
            let n = left.min(1 << 20); // raw volumes want whole sectors: 1 MiB pieces keep every read aligned
            let start = data.len();
            data.resize(start + n, 0);
            f.read_exact(&mut data[start..]).map_err(|er| ctx("read", er))?;
            left -= n;
        }
    }
    data.truncate(original.len());
    scan_reader(&data[..], original)
}

pub fn scan_reader(mut r: impl Read, original: &[u8]) -> io::Result<Report> {
    let mut map: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut total = 0;
    for (i, s) in original.chunks_exact(SEC).enumerate() {
        if !uniform(s) {
            map.entry(h(s)).or_default().push(i);
            total += 1;
        }
    }
    let mut seen = HashSet::new();
    let (mut run, mut longest) = (0usize, 0usize);
    let mut prev: Option<usize> = None; // original index matched by the previous source sector
    let mut buf = vec![0u8; 4 << 20];
    let mut scanned = 0u64;
    loop {
        let mut n = 0;
        while n < buf.len() {
            match r.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(_) => break, // end of a raw volume often errors instead of returning 0
            }
        }
        for s in buf[..n].chunks_exact(SEC) {
            let hit = if uniform(s) { None } else { map.get(&h(s)).and_then(|v| v.iter().copied().find(|&i| original[i * SEC..(i + 1) * SEC] == *s)) };
            match hit {
                Some(i) => {
                    seen.insert(i);
                    run = if prev.is_some_and(|p| p + 1 == i) { run + 1 } else { 1 };
                    longest = longest.max(run);
                    prev = Some(i);
                }
                None => { run = 0; prev = None; }
            }
        }
        scanned += n as u64;
        if n < buf.len() {
            break;
        }
    }
    Ok(Report { total, found: seen.len(), longest_run: longest, header_found: seen.contains(&0), scanned })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{RngCore, SeedableRng};

    #[test]
    fn extents_read_only_what_the_original_needs() {
        let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(2);
        let mut img = vec![0u8; 2 << 20];
        rng.fill_bytes(&mut img);
        let p = std::env::temp_dir().join(format!("eraseium-extents-{}", std::process::id()));
        std::fs::write(&p, &img).unwrap();
        let src = p.to_str().unwrap();
        // ~400 TB listed: stops after the 1 MiB that covers the original
        let r = check_extents(src, &img[..SEC * 8], 4096, "0:99999999999").unwrap();
        assert_eq!((r.found, r.total), (8, 8));
        // overflowing numbers are refused, not wrapped around
        assert!(check_extents(src, &img[..SEC], 4096, "0:99999999999999999").is_err_and(|e| e.kind() == io::ErrorKind::InvalidInput));
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn finds_intact_partial_and_none() {
        let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(1);
        let mut orig = vec![0u8; SEC * 40];
        rng.fill_bytes(&mut orig);
        let mut img = vec![0u8; SEC * 100];
        rng.fill_bytes(&mut img);
        img[SEC * 10..SEC * 50].copy_from_slice(&orig);
        let r = scan_reader(&img[..], &orig).unwrap();
        assert_eq!((r.found, r.total, r.longest_run, r.header_found), (40, 40, 40, true));
        rng.fill_bytes(&mut img[SEC * 30..SEC * 50]); // half overwritten
        let r = scan_reader(&img[..], &orig).unwrap();
        assert_eq!((r.found, r.longest_run, r.header_found), (20, 20, true));
        rng.fill_bytes(&mut img);
        assert_eq!(scan_reader(&img[..], &orig).unwrap().found, 0);
    }
}
