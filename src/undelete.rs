//! NTFS undelete + JPEG carving, to measure what survives a delete or a shred.
//! Reads a raw volume (`D:`, administrator) or a disk image. Read-only.
//! Limits: no $ATTRIBUTE_LIST (very fragmented files), no compressed/encrypted data, JPEG-only carving.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

type Runs = Vec<(Option<u64>, u64)>; // (start cluster or None for sparse, length in clusters)

fn u16le(b: &[u8], o: usize) -> u16 { u16::from_le_bytes(b[o..o + 2].try_into().unwrap()) }
fn u32le(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }
fn u64le(b: &[u8], o: usize) -> u64 { u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) }

/// Raw volumes only accept sector-aligned reads, so align everything to 4 KiB.
fn read_at(f: &mut File, off: u64, len: usize) -> io::Result<Vec<u8>> {
    let a = off & !4095;
    let end = (off + len as u64 + 4095) & !4095;
    f.seek(SeekFrom::Start(a))?;
    let mut b = vec![0u8; (end - a) as usize];
    let mut n = 0;
    while n < b.len() {
        match f.read(&mut b[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if n == 0 => return Err(e),
            Err(_) => break,
        }
    }
    b.truncate(n);
    let s = (off - a) as usize;
    let mut v = if b.len() > s { b[s..].to_vec() } else { vec![] };
    v.truncate(len);
    Ok(v)
}

fn fixup(r: &mut [u8]) -> bool {
    if r.len() < 48 || &r[..4] != b"FILE" {
        return false;
    }
    let (uo, uc) = (u16le(r, 4) as usize, u16le(r, 6) as usize);
    if uo + uc * 2 > r.len() {
        return false;
    }
    for i in 1..uc {
        let e = i * 512 - 2;
        if e + 2 > r.len() || r[e..e + 2] != r[uo..uo + 2] {
            return false; // torn / overwritten record
        }
        let (a, b) = (r[uo + 2 * i], r[uo + 2 * i + 1]);
        r[e] = a;
        r[e + 1] = b;
    }
    true
}

fn parse_runs(b: &[u8]) -> Runs {
    let (mut v, mut i, mut lcn) = (vec![], 0usize, 0i64);
    while i < b.len() && b[i] != 0 {
        let (ls, os) = ((b[i] & 15) as usize, (b[i] >> 4) as usize);
        i += 1;
        if ls > 8 || os > 8 || i + ls + os > b.len() {
            break;
        }
        let len = (0..ls).fold(0u64, |a, k| a | (b[i + k] as u64) << (8 * k));
        i += ls;
        if os == 0 {
            v.push((None, len));
        } else {
            let mut d = (0..os).fold(0i64, |a, k| a | (b[i + k] as i64) << (8 * k));
            if os < 8 && b[i + os - 1] & 0x80 != 0 {
                d |= -1i64 << (8 * os);
            }
            i += os;
            lcn += d;
            v.push((Some(lcn as u64), len));
        }
    }
    v
}

pub struct Entry {
    pub rec: u64,
    pub name: String,
    pub deleted: bool,
    pub dir: bool,
    pub size: u64,
    resident: Option<Vec<u8>>,
    runs: Runs,
}

fn parse_record(r: &[u8], rec: u64) -> Option<Entry> {
    let flags = u16le(r, 0x16);
    let mut e = Entry { rec, name: String::new(), deleted: flags & 1 == 0, dir: flags & 2 != 0, size: 0, resident: None, runs: vec![] };
    let mut o = u16le(r, 0x14) as usize;
    let mut ns = 255u8;
    while o + 8 <= r.len() {
        let (ty, al) = (u32le(r, o), u32le(r, o + 4) as usize);
        // 0x18 = smallest attribute header; the fields read below sit inside it (damaged records must not panic)
        if ty == 0xFFFF_FFFF || al < 0x18 || o + al > r.len() {
            break;
        }
        let nonres = r[o + 8] != 0;
        if ty == 0x30 && !nonres {
            let c = o + u16le(r, o + 0x14) as usize;
            if c + 0x42 <= r.len() {
                let (n, space) = (r[c + 0x40] as usize, r[c + 0x41]);
                if (space != 2 || ns == 255) && c + 0x42 + n * 2 <= r.len() {
                    let u: Vec<u16> = (0..n).map(|k| u16le(r, c + 0x42 + 2 * k)).collect();
                    e.name = String::from_utf16_lossy(&u);
                    ns = space;
                }
            }
        } else if ty == 0x80 && r[o + 9] == 0 {
            if nonres && o + 0x40 <= r.len() {
                e.size = u64le(r, o + 0x30);
                let ro = o + u16le(r, o + 0x20) as usize;
                if ro <= o + al {
                    e.runs = parse_runs(&r[ro..o + al]);
                }
            } else if !nonres {
                let (cl, co) = (u32le(r, o + 0x10) as usize, u16le(r, o + 0x14) as usize);
                if o + co + cl <= r.len() {
                    e.resident = Some(r[o + co..o + co + cl].to_vec());
                    e.size = cl as u64;
                }
            }
        }
        o += al;
    }
    Some(e)
}

pub struct Vol {
    f: File,
    cluster: u64,
    rec: usize,
    mft: Runs,
    mft_size: u64,
    total_clusters: u64,
    bitmap: Vec<u8>,
}

impl Vol {
    pub fn open(source: &str) -> io::Result<Vol> {
        let mut f = crate::recover::open_source(source)?;
        let b = read_at(&mut f, 0, 512)?;
        let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
        if b.len() < 512 || &b[3..11] != b"NTFS    " {
            return Err(bad("not an NTFS volume"));
        }
        let (bps, spc) = (u16le(&b, 0xB) as u64, b[0xD] as u64);
        let cluster = bps * spc;
        let cpr = b[0x40] as i8;
        let rec = if cpr > 0 { cpr as u64 * cluster } else { 1u64 << (-cpr) } as usize;
        let total_clusters = u64le(&b, 0x28) / spc.max(1);
        let mut v = Vol { f, cluster, rec, mft: vec![], mft_size: 0, total_clusters, bitmap: vec![] };
        let mut r0 = read_at(&mut v.f, u64le(&b, 0x30) * cluster, rec)?;
        if !fixup(&mut r0) {
            return Err(bad("cannot read $MFT record"));
        }
        let e = parse_record(&r0, 0).ok_or_else(|| bad("bad $MFT"))?;
        v.mft = e.runs;
        v.mft_size = e.size;
        let bm = v.bitmap_record()?.ok_or_else(|| bad("no $Bitmap"))?;
        v.bitmap = v.read_runs(&bm.runs, bm.size)?;
        Ok(v)
    }

    fn read_runs(&mut self, runs: &Runs, size: u64) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(size as usize);
        for &(lcn, len) in runs {
            let bytes = (len * self.cluster).min(size - out.len() as u64) as usize;
            match lcn {
                Some(l) => out.extend(read_at(&mut self.f, l * self.cluster, bytes)?),
                None => out.resize(out.len() + bytes, 0),
            }
            if out.len() as u64 >= size {
                break;
            }
        }
        out.truncate(size as usize);
        Ok(out)
    }

    /// MFT record 6, $Bitmap: which clusters are in use.
    fn bitmap_record(&mut self) -> io::Result<Option<Entry>> {
        let mut bm = None;
        self.walk_records(&mut |n, r| {
            if n == 6 {
                bm = parse_record(r, 6);
            }
            n < 6
        })?;
        Ok(bm)
    }

    /// Deleted file records that parse cleanly.
    pub fn entries(&mut self) -> io::Result<Vec<Entry>> {
        let mut v = vec![];
        // keep only candidates: a real volume has millions of records
        self.walk_records(&mut |n, r| {
            v.extend(parse_record(r, n).filter(|e| e.deleted && !e.dir && e.size > 0));
            true
        })?;
        Ok(v)
    }

    /// Calls `each(number, record)` for every MFT record whose fixup checks out, until it returns false.
    /// Reads the MFT run by run in 4 MiB blocks (a real volume has millions of records) and carries a
    /// record that continues in the next run.
    fn walk_records(&mut self, each: &mut dyn FnMut(u64, &[u8]) -> bool) -> io::Result<()> {
        let (mut n, mut pending) = (0u64, Vec::new()); // `pending` starts at record `n`
        let mut left = self.mft_size;
        for (lcn, len) in self.mft.clone() {
            let run = (len * self.cluster).min(left);
            let mut off = 0;
            while off < run {
                let k = (run - off).min(4 << 20) as usize;
                match lcn {
                    Some(l) => {
                        let b = read_at(&mut self.f, l * self.cluster + off, k)?;
                        let short = b.len() < k;
                        pending.extend(b);
                        if short {
                            left = 0; // end of the volume: stop here
                            break;
                        }
                    }
                    None => pending.resize(pending.len() + k, 0),
                }
                off += k as u64;
                let whole = pending.len() / self.rec * self.rec;
                for r in pending[..whole].chunks_exact_mut(self.rec) {
                    if fixup(r) && !each(n, r) {
                        return Ok(());
                    }
                    n += 1;
                }
                pending.drain(..whole);
            }
            left -= run.min(left);
            if left == 0 {
                break;
            }
        }
        Ok(())
    }

    fn allocated(&self, c: u64) -> bool {
        self.bitmap.get((c / 8) as usize).is_some_and(|b| b >> (c % 8) & 1 == 1)
    }

    /// Bytes of the file as the MFT describes them, plus (clusters, clusters now owned by someone else).
    pub fn recover(&mut self, e: &Entry) -> io::Result<(Vec<u8>, u64, u64)> {
        if let Some(d) = &e.resident {
            return Ok((d.clone(), 0, 0));
        }
        let (mut n, mut reused) = (0, 0);
        for &(lcn, len) in &e.runs {
            if let Some(l) = lcn {
                n += len;
                reused += (l..l + len).filter(|&c| self.allocated(c)).count() as u64;
            }
        }
        Ok((self.read_runs(&e.runs.clone(), e.size)?, n, reused))
    }

    /// Carve JPEGs out of unallocated clusters; returns (offset, bytes).
    pub fn carve_jpegs(&mut self, max: usize) -> io::Result<Vec<(u64, Vec<u8>)>> {
        let (mut found, mut skip_to) = (vec![], 0u64);
        let total = self.total_clusters * self.cluster;
        let step = 4u64 << 20;
        let mut base = 0;
        while base < total && found.len() < max {
            let buf = read_at(&mut self.f, base, step as usize)?;
            if buf.is_empty() {
                break;
            }
            let mut o = 0;
            while o + 3 <= buf.len() {
                let abs = base + o as u64;
                if abs >= skip_to && buf[o..o + 3] == [0xFF, 0xD8, 0xFF] && !self.allocated(abs / self.cluster) {
                    let win = read_at(&mut self.f, abs, 32 << 20)?;
                    if let Some(end) = jpeg_end(&win) {
                        found.push((abs, win[..end].to_vec()));
                        skip_to = abs + end as u64;
                    }
                }
                o += self.cluster as usize;
            }
            base += step;
        }
        Ok(found)
    }
}

/// Walks the JPEG segment structure (thumbnails inside APPn are skipped by length) to the real EOI.
pub fn jpeg_end(b: &[u8]) -> Option<usize> {
    if b.len() < 4 || b[..3] != [0xFF, 0xD8, 0xFF] {
        return None;
    }
    let mut i = 2;
    loop {
        if i + 2 > b.len() || b[i] != 0xFF {
            return None;
        }
        let m = b[i + 1];
        if m == 0xFF {
            i += 1;
        } else if m == 0xD9 {
            return Some(i + 2);
        } else if m == 0 || m == 1 || (0xD0..=0xD8).contains(&m) {
            i += 2;
        } else {
            if i + 4 > b.len() {
                return None;
            }
            let l = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
            if l < 2 {
                return None;
            }
            i += 2 + l;
            if m == 0xDA {
                // entropy-coded data: FF00 and RSTn are data, any other FFxx is the next marker
                loop {
                    if i + 1 >= b.len() {
                        return None;
                    }
                    if b[i] == 0xFF && b[i + 1] != 0 && !(0xD0..=0xD7).contains(&b[i + 1]) {
                        break;
                    }
                    i += if b[i] == 0xFF { 2 } else { 1 };
                }
            }
        }
    }
}

pub struct Quality {
    pub exact: bool,
    pub match_pct: f64,        // bytes equal to the original, % of original length
    pub first_bad: Option<usize>, // first differing offset
    pub jpeg_ok: bool,
}

pub fn quality(orig: &[u8], got: &[u8]) -> Quality {
    let same = orig.iter().zip(got).filter(|(a, b)| a == b).count();
    Quality {
        exact: orig == got,
        match_pct: if orig.is_empty() { 0.0 } else { same as f64 * 100.0 / orig.len() as f64 },
        first_bad: orig.iter().zip(got).position(|(a, b)| a != b).or((orig.len() != got.len()).then(|| orig.len().min(got.len()))),
        jpeg_ok: jpeg_end(got).is_some(),
    }
}

fn describe(q: &Quality, got: &[u8]) -> String {
    if q.exact {
        return "EXACT COPY of the original".into();
    }
    format!("{:.1}% of bytes match, first damage at byte {}, {}, {} bytes recovered", q.match_pct,
        q.first_bad.map_or("-".into(), |x| x.to_string()), if q.jpeg_ok { "JPEG structure intact" } else { "JPEG structure broken" }, got.len())
}

const MAX_RECOVER: u64 = 1 << 30;

/// `rec<record>_<name>` with characters Windows forbids replaced, short enough for the
/// 255-character limit (NTFS names can be 255 characters before the prefix is added).
fn recovered_name(rec: u64, name: &str) -> String {
    let safe: String = name.chars().take(200).map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c }).collect();
    format!("rec{rec}_{safe}")
}

/// CLI entry: list deleted files that look like `original`, recover them into `out`, grade them.
pub fn run(source: &str, out: &Path, original: Option<&Path>, carve: bool) -> io::Result<()> {
    std::fs::create_dir_all(out)?;
    let orig = original.map(std::fs::read).transpose()?;
    let oname = original.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_lowercase());
    let mut v = Vol::open(source)?;
    let mut shown = 0;
    for e in v.entries()?.iter().filter(|e| e.deleted && !e.dir && e.size > 0) {
        // a shredded file is renamed before deletion, so match by size as well as by name
        let hit = match (&orig, &oname) {
            (Some(o), Some(n)) => e.size == o.len() as u64 || e.name.to_lowercase() == *n,
            _ => true,
        };
        if !hit || shown >= 200 {
            continue;
        }
        shown += 1;
        // the whole file is read into memory: a deleted 30 GB video would abort the run
        // so big files are skipped unless they match the original's size.
        if e.size > MAX_RECOVER && orig.as_ref().is_none_or(|o| o.len() as u64 != e.size) {
            println!("deleted file \"{}\" ({} bytes): skipped, larger than {} MiB", e.name, e.size, MAX_RECOVER >> 20);
            continue;
        }
        let (data, n, reused) = v.recover(e)?;
        let path = out.join(recovered_name(e.rec, &e.name));
        if let Err(err) = std::fs::write(&path, &data) {
            println!("deleted file \"{}\": cannot save to {}: {err}", e.name, path.display());
            continue; // one bad name must not hide the rest
        }
        let mut line = format!("deleted file \"{}\" ({} bytes): ", e.name, e.size);
        if n > 0 && reused > 0 {
            line += &format!("{reused}/{n} clusters already reused by other files; ");
        }
        match &orig {
            Some(o) => line += &describe(&quality(o, &data), &data),
            None => line += &format!("recovered, JPEG structure {}", if jpeg_end(&data).is_some() { "intact" } else { "n/a or broken" }),
        }
        println!("{line}\n  -> {}", path.display());
    }
    if shown == 0 {
        println!("MFT: no matching deleted file record found");
    }
    if carve {
        let c = v.carve_jpegs(500)?;
        println!("carving: {} JPEG(s) found in unallocated space", c.len());
        for (i, (off, d)) in c.iter().enumerate() {
            let path = out.join(format!("carved{i}_at{off}.jpg"));
            std::fs::write(&path, d)?;
            let g = orig.as_ref().map_or(String::new(), |o| format!(" - {}", describe(&quality(o, d), d)));
            println!("  carved {} ({} bytes){g}", path.display(), d.len());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovered_name_is_legal_and_short_enough() {
        let long = "ş".repeat(255);
        let n = recovered_name(123456, &long);
        assert!(n.encode_utf16().count() <= 255);
        assert_eq!(recovered_name(7, "a:b?.txt"), "rec7_a_b_.txt");
        let d = std::env::temp_dir().join(format!("eraseium-recname-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(&n), b"x").unwrap(); // Windows accepts it
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A deleted 1 KiB file record with fixups and a 4-byte resident $DATA.
    fn deleted_record() -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        r[..4].copy_from_slice(b"FILE");
        r[4] = 0x30; // update sequence at 0x30: value + 2 saved words
        r[6] = 3;
        r[0x14] = 0x38; // first attribute; flags at 0x16 stay 0 = deleted file
        let o = 0x38;
        r[o] = 0x80; // $DATA, resident, 0x20 long, 4 bytes of content at +0x18
        r[o + 4] = 0x20;
        r[o + 0x10] = 4;
        r[o + 0x14] = 0x18;
        r[o + 0x20..o + 0x24].copy_from_slice(&[0xFF; 4]); // end marker
        r[0x30] = 7; // update sequence number written at the end of each sector
        r[510] = 7;
        r[1022] = 7;
        r
    }

    #[test]
    fn entries_follow_runs_even_when_a_record_is_split() {
        // 512-byte clusters: record 1 starts in run 1 (clusters 2-4) and ends in run 2 (cluster 10)
        let rec = deleted_record();
        let mut img = vec![0u8; 512 * 12];
        img[512 * 4..512 * 5].copy_from_slice(&rec[..512]);
        img[512 * 10..512 * 11].copy_from_slice(&rec[512..]);
        let p = std::env::temp_dir().join(format!("eraseium-mft-{}", std::process::id()));
        std::fs::write(&p, &img).unwrap();
        let mut v = Vol { f: File::open(&p).unwrap(), cluster: 512, rec: 1024, mft: vec![(Some(2), 3), (Some(10), 1)], mft_size: 2048, total_clusters: 12, bitmap: vec![] };
        let found: Vec<u64> = v.entries().unwrap().iter().map(|e| e.rec).collect();
        drop(v);
        std::fs::remove_file(p).unwrap();
        assert_eq!(found, vec![1]);
    }

    #[test]
    fn bitmap_record_is_found_when_split_across_runs() {
        // 512-byte clusters, 1 KiB records: record 6 (bytes 6144..7168) starts at the end of run 1
        // (clusters 20-32) and ends in run 2 (cluster 40)
        let rec = deleted_record();
        let mut img = vec![0u8; 512 * 41];
        img[512 * 32..512 * 33].copy_from_slice(&rec[..512]);
        img[512 * 40..512 * 41].copy_from_slice(&rec[512..]);
        let p = std::env::temp_dir().join(format!("eraseium-bitmap-{}", std::process::id()));
        std::fs::write(&p, &img).unwrap();
        let mut v = Vol { f: File::open(&p).unwrap(), cluster: 512, rec: 1024, mft: vec![(Some(20), 13), (Some(40), 1)], mft_size: 7168, total_clusters: 41, bitmap: vec![] };
        let bm = v.bitmap_record().unwrap();
        drop(v);
        std::fs::remove_file(p).unwrap();
        assert_eq!(bm.map(|e| (e.rec, e.size)), Some((6, 4)));
    }

    #[test]
    fn damaged_record_does_not_panic() {
        // attribute at the very end of the record claiming 8 bytes: must not read past r's end
        let mut r = vec![0u8; 0x40];
        r[0x14] = 0x38; // first attribute at 0x38
        r[0x38..0x3C].copy_from_slice(&0x80u32.to_le_bytes());
        r[0x3C..0x40].copy_from_slice(&8u32.to_le_bytes());
        let e = parse_record(&r, 1).unwrap();
        assert_eq!(e.size, 0);
    }

    #[test]
    fn runs_with_negative_delta_and_sparse() {
        // run1: len 4 @ lcn 0x100; run2: sparse len 2; run3: len 1 @ lcn 0x100-0x10
        let b = [0x21, 4, 0x00, 0x01, 0x01, 2, 0x11, 1, 0xF0, 0];
        assert_eq!(parse_runs(&b), vec![(Some(0x100), 4), (None, 2), (Some(0xF0), 1)]);
    }

    #[test]
    fn jpeg_walk_skips_thumbnail_eoi_and_detects_truncation() {
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE1, 0, 6, 0xFF, 0xD9, 1, 2]; // APP1 holding a fake FFD9
        j.extend([0xFF, 0xDA, 0, 4, 0, 0, 9, 9, 0xFF, 0x00, 7, 0xFF, 0xD9]);
        assert_eq!(jpeg_end(&j), Some(j.len()));
        assert_eq!(jpeg_end(&j[..j.len() - 4]), None);
    }
}
