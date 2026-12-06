//! Erasure methods as data: a list of passes plus an optional read-back verification.
//! Pass sequences follow the published descriptions of each standard as commonly implemented
//! by shredding tools. `exact: false` marks methods where the usual pass table and the
//! standard's own description disagree.
//! Not a compliance certificate for any standard.

use rand::{RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    Fill(u8),
    /// Repeating multi-byte pattern (continues across chunk boundaries).
    Pattern(&'static [u8]),
    Random,
    /// In-place AES-256-CTR encryption with a one-time key that is never stored.
    Aes256,
}

impl Pass {
    pub fn label(self) -> String {
        match self {
            Pass::Fill(b) => format!("0x{b:02X}"),
            Pass::Pattern(p) => format!("0x{}", p.iter().map(|b| format!("{b:02X}")).collect::<String>()),
            Pass::Random => "random data".into(),
            Pass::Aes256 => "AES-256 encryption (one-time key)".into(),
        }
    }
}

type Aes256Ctr = ctr::Ctr128BE<aes::Aes256>;

/// Produces the bytes of one pass. Random and AES passes are replayable from the same seed.
/// `Aes256` XORs a one-time AES-256-CTR keystream into `buf`, so give it the current data to
/// encrypt in place (or zeros for a pure keystream). The key lives only in this struct.
pub(crate) struct PassGen {
    pass: Pass,
    rng: ChaCha8Rng,
    aes: Option<Aes256Ctr>,
}

impl PassGen {
    pub(crate) fn new(pass: Pass, seed: [u8; 32]) -> Self {
        let mut rng = ChaCha8Rng::from_seed(seed);
        let aes = (pass == Pass::Aes256).then(|| {
            use ctr::cipher::KeyIvInit;
            let (mut key, mut iv) = ([0u8; 32], [0u8; 16]);
            rng.fill_bytes(&mut key);
            rng.fill_bytes(&mut iv);
            Aes256Ctr::new(&key.into(), &iv.into())
        });
        PassGen { pass, rng, aes }
    }

    /// Fill `buf` with the bytes of this pass that belong at file offset `offset`.
    pub(crate) fn fill(&mut self, buf: &mut [u8], offset: u64) {
        match self.pass {
            Pass::Fill(b) => buf.fill(b),
            Pass::Pattern(p) => {
                let mut k = (offset % p.len() as u64) as usize;
                for x in buf.iter_mut() {
                    *x = p[k];
                    k += 1;
                    if k == p.len() {
                        k = 0;
                    }
                }
            }
            Pass::Random => self.rng.fill_bytes(buf),
            Pass::Aes256 => {
                use ctr::cipher::{StreamCipher, StreamCipherSeek};
                let c = self.aes.as_mut().expect("aes state");
                c.seek(offset);
                c.apply_keystream(buf);
            }
        }
    }

    /// True when `fill` needs the existing bytes in `buf` (in-place encryption).
    pub(crate) fn in_place(&self) -> bool {
        self.pass == Pass::Aes256
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Nist,
    Random,
    SsdFf,
    Ism,
    Gost,
    Dod,
    Itsg06,
    Hmg5,
    Afssi5020,
    Ar380,
    NavsoMfm,
    NavsoRll,
    Ncsc,
    DodEce,
    Nato,
    Rcmp,
    Gutmann,
    Bsi2011,
    BsiTl03423,
    DodSsd,
    Nzsit402,
    Schneier,
    Special,
}

/// Where a method belongs in the picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Own,
    Everyday,
    Flash,
    Compliance,
    High,
    Legacy,
}

impl Group {
    pub const ALL: [Group; 6] = [Group::Own, Group::Everyday, Group::Flash, Group::Compliance, Group::High, Group::Legacy];
    pub fn title(self) -> &'static str {
        match self {
            Group::Own => "Eraseium own method",
            Group::Everyday => "Everyday (1 pass)",
            Group::Flash => "SSD / flash media",
            Group::Compliance => "Compliance and government (2-5 passes)",
            Group::High => "High security (7-8 passes)",
            Group::Legacy => "Legacy / maximum",
        }
    }
}

pub struct Spec {
    pub method: Method,
    pub id: &'static str,
    pub title: &'static str,
    pub group: Group,
    pub passes: &'static [Pass],
    /// Read the last pass back and compare.
    pub verify: bool,
    /// false = the reference table and its own description disagree.
    pub exact: bool,
    /// When to pick it, in one or two sentences.
    pub use_case: &'static str,
}

impl Spec {
    /// Rough time cost relative to a single write pass (a verify read counts as ~1 pass).
    pub fn relative_cost(&self) -> usize {
        self.passes.len() + self.verify as usize
    }
}

use Pass::{Fill as F, Pattern as P, Random as R};
const Z: Pass = F(0x00);
const O: Pass = F(0xFF);
const ONE: Pass = F(0x01); // common tools use 0x01 (not 0xFF) as the "complement" byte in DoD-style methods

const DOD_E: [Pass; 3] = [Z, ONE, R];
const DOD_ECE: [Pass; 7] = [Z, ONE, R, R, Z, ONE, R];
const NATO7: [Pass; 7] = [Z, O, Z, O, Z, O, R];
const RCMP7: [Pass; 7] = [Z, ONE, Z, ONE, Z, ONE, R];
const HMG: [Pass; 3] = [Z, O, R];
const ITSG: [Pass; 3] = [O, Z, R];
const SPECIAL: [Pass; 3] = [Pass::Aes256, O, R];
const GUTMANN: [Pass; 35] = [
    R, R, R, R,
    P(&[0x55; 3]), P(&[0xAA; 3]), P(&[0x92, 0x49, 0x24]), P(&[0x49, 0x24, 0x92]), P(&[0x24, 0x92, 0x49]),
    P(&[0x00; 3]), P(&[0x11; 3]), P(&[0x22; 3]), P(&[0x33; 3]), P(&[0x44; 3]), P(&[0x55; 3]), P(&[0x66; 3]),
    P(&[0x77; 3]), P(&[0x88; 3]), P(&[0x99; 3]), P(&[0xAA; 3]), P(&[0xBB; 3]), P(&[0xCC; 3]), P(&[0xDD; 3]),
    P(&[0xEE; 3]), P(&[0xFF; 3]),
    P(&[0x92, 0x49, 0x24]), P(&[0x49, 0x24, 0x92]), P(&[0x24, 0x92, 0x49]),
    P(&[0x6D, 0xB6, 0xDB]), P(&[0xB6, 0xDB, 0x6D]), P(&[0xDB, 0x6D, 0xB6]),
    R, R, R, R,
];

macro_rules! spec {
    ($m:ident, $id:expr, $title:expr, $group:ident, $passes:expr, $verify:expr, $exact:expr, $use:expr) => {
        Spec { method: Method::$m, id: $id, title: $title, group: Group::$group, passes: &$passes, verify: $verify, exact: $exact, use_case: $use }
    };
}

pub static SPECS: &[Spec] = &[
    spec!(Special, "special", "Eraseium Special", Own, SPECIAL, true, true,
        "Our own mix: the data is first encrypted in place with a one-time AES-256 key that is never stored, then overwritten with 0xFF, then with random data that is read back and verified. For people who want a cipher step as well; no standard requires it and it is not safer than NIST on a modern drive."),
    spec!(Nist, "nist", "NIST SP 800-88 Rev. 2", Everyday, [R], true, true,
        "Default. Selling, giving away or recycling a drive, or deleting sensitive files. One random pass plus a read-back check; NIST considers this enough for modern media."),
    spec!(Random, "random", "Random values", Everyday, [R], false, true,
        "Fastest. Routine cleanup of files where the read-back check is not needed."),
    spec!(Ism, "ism", "Australian ISM 6.2.92", Everyday, [R], false, true,
        "One random pass, as the Australian Information Security Manual describes it. Pick it when a policy names ISM 6.2.92."),
    spec!(Nzsit402, "nzsit402", "NZSIT 402", Everyday, [R], false, true,
        "One random pass, New Zealand NZSIT 402. Pick it when a policy names it."),
    spec!(SsdFf, "ssd-ff", "0xFF for SSD / flash", Flash, [O], false, true,
        "USB sticks, SD cards and SSDs: one quick pass of 0xFF. Overwriting flash is best effort (wear leveling), so prefer encryption plus key destruction or the vendor's secure erase."),
    spec!(DodSsd, "dod-ssd", "DoD 5220.22-M for SSD / flash", Flash, [O, F(0xAA), F(0x55), R], false, true,
        "Flash media when a policy asks for DoD-style multi-pass. Four passes touch more cells, but still cannot reach spare blocks."),
    spec!(Gost, "gost", "GOST R 50739-95", Compliance, [Z, R], false, true,
        "Russian standard: zeros, then random. Pick it when a policy names GOST."),
    spec!(Dod, "dod", "DoD 5220.22-M (E)", Compliance, DOD_E, true, true,
        "The well-known \"DoD 3-pass\" (0x00, 0x01, random + verify). Common on compliance forms; slower than NIST and no better on modern drives."),
    spec!(Itsg06, "itsg06", "CSEC ITSG-06", Compliance, ITSG, true, true,
        "Canadian government (CSEC) three-pass method with verification."),
    spec!(Hmg5, "hmg5", "HMG InfoSec No. 5 Enhanced", Compliance, HMG, true, true,
        "UK government enhanced level (zeros, ones, random + verify), also recognised by NATO."),
    spec!(Afssi5020, "afssi5020", "AFSSI-5020", Compliance, DOD_E, true, true,
        "US Air Force variant of the DoD three-pass method."),
    spec!(Ar380, "ar380", "US Army AR380-19", Compliance, DOD_E, true, false,
        "US Army method. The reference table (0x00, 0x01, random) and its description (random first) disagree; check your policy."),
    spec!(Ncsc, "ncsc", "NCSC-TG-025", Compliance, DOD_E, false, true,
        "Old US NCSC \"Forest Green Book\" guideline (three passes). Mostly of historical interest."),
    spec!(NavsoMfm, "navso-mfm", "NAVSO P-5239-26 (MFM)", Compliance, [P(&[0xFF; 4]), P(&[0xBF, 0xFF, 0xFF, 0xFF]), R], true, true,
        "US Navy method for old MFM-encoded drives. Only for compliance with that standard."),
    spec!(NavsoRll, "navso-rll", "NAVSO P-5239-26 (RLL)", Compliance, [P(&[0xFF; 4]), P(&[0x27, 0xFF, 0xFF, 0xFF]), R], true, true,
        "US Navy method for RLL-encoded drives (SCSI/IDE era). Only for compliance with that standard."),
    spec!(Bsi2011, "bsi2011", "BSI-2011-VS", Compliance, [R, R, O, Z, Z], false, true,
        "German BSI method for classified material, five steps."),
    spec!(DodEce, "dod-ece", "DoD 5220.22-M (ECE)", High, DOD_ECE, true, false,
        "Extended 7-pass DoD variant (E, random, E). The reference table uses seven random passes while its text says E+random+E; this follows the text."),
    spec!(Nato, "nato", "NATO standard", High, NATO7, false, true,
        "Seven passes: 0x00 and 0xFF alternating, then random. For NATO-style policies."),
    spec!(Rcmp, "rcmp", "RCMP TSSIT OPS-II", High, RCMP7, true, true,
        "Canadian police standard: seven alternating passes (0x00 / 0x01) ending in random, with verification."),
    spec!(BsiTl03423, "bsi-tl03423", "BSI TL-03423", High, [O, Z, R, O, R, Z, O, F(0xAA)], true, true,
        "German BSI technical guideline, eight steps including a verification pass."),
    spec!(Schneier, "schneier", "Bruce Schneier", High, [ONE, Z, R, R, R, R, R], false, true,
        "Ones, zeros, then five random passes. Mainly of interest if you distrust single-pass erasure."),
    spec!(Gutmann, "gutmann", "Gutmann", Legacy, GUTMANN, false, true,
        "35 passes designed for 1990s MFM/RLL disks. Pointless on modern drives and 35 times slower; only if something demands it."),
];

impl Method {
    pub fn spec(self) -> &'static Spec {
        SPECS.iter().find(|s| s.method == self).expect("every Method has a Spec")
    }
    pub fn passes(self) -> &'static [Pass] {
        self.spec().passes
    }
    pub fn group(self) -> Group {
        self.spec().group
    }
    pub fn verify(self) -> bool {
        self.spec().verify
    }
    pub fn from_id(id: &str) -> Option<Method> {
        SPECS.iter().find(|s| s.id.eq_ignore_ascii_case(id)).map(|s| s.method)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_method_has_one_spec_and_unique_id() {
        for s in SPECS {
            assert_eq!(s.method.spec().id, s.id);
            assert_eq!(Method::from_id(s.id), Some(s.method));
        }
        let mut ids: Vec<_> = SPECS.iter().map(|s| s.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), SPECS.len());
        assert_eq!(Method::Gutmann.passes().len(), 35);
        assert_eq!(Method::DodEce.passes().len(), 7);
        assert_eq!(Method::from_id("nope"), None);
        for s in SPECS {
            assert!(s.use_case.len() > 20, "{} needs a use case", s.id);
        }
        for g in Group::ALL {
            assert!(SPECS.iter().any(|s| s.group == g), "{:?} is empty", g);
        }
    }

    #[test]
    fn pattern_continues_across_chunks() {
        let mut g = PassGen::new(Pass::Pattern(&[1, 2, 3]), [0; 32]);
        let (mut a, mut b) = ([0u8; 5], [0u8; 5]);
        g.fill(&mut a, 0);
        g.fill(&mut b, 5);
        assert_eq!([a, b].concat(), [1, 2, 3, 1, 2, 3, 1, 2, 3, 1]);
    }
}
