//! The manifest content hash (FNV-1a, 128 bits, over a canonical encoding).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{ConstValue, HostManifest};

/// Identity of a manifest's contract: 128-bit FNV-1a over a canonical, order-independent
/// encoding of the functions and constants. Written as 32 lowercase hex digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ManifestHash(pub u128);

impl fmt::Display for ManifestHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl FromStr for ManifestHash {
    type Err = std::num::ParseIntError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        u128::from_str_radix(s, 16).map(ManifestHash)
    }
}

impl TryFrom<String> for ManifestHash {
    type Error = std::num::ParseIntError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<ManifestHash> for String {
    fn from(h: ManifestHash) -> String {
        h.to_string()
    }
}

const OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
const PRIME: u128 = 0x0000000001000000000000000000013b;

struct Fnv(u128);

impl Fnv {
    fn bytes(&mut self, b: &[u8]) {
        for x in b {
            self.0 ^= u128::from(*x);
            self.0 = self.0.wrapping_mul(PRIME);
        }
    }

    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }

    fn str(&mut self, s: &str) {
        self.u64(s.len() as u64);
        self.bytes(s.as_bytes());
    }

    fn opt_u8(&mut self, v: Option<u8>) {
        match v {
            Some(v) => self.bytes(&[1, v]),
            None => self.bytes(&[0]),
        }
    }
}

pub(crate) fn manifest_hash(m: &HostManifest) -> ManifestHash {
    let mut h = Fnv(OFFSET);
    h.str("leekscript-host manifest 1");
    let mut fns: Vec<_> = m.functions.iter().collect();
    fns.sort_by_key(|f| f.id);
    h.u64(fns.len() as u64);
    for f in fns {
        h.bytes(b"F");
        h.u64(u64::from(f.id.0));
        h.str(&f.name);
        h.u64(f.params.len() as u64);
        for p in &f.params {
            h.str(&p.name);
            h.str(&p.ty.to_string());
        }
        h.u64(f.min() as u64);
        h.str(&f.ret.to_string());
        h.u64(f.cost as u64);
        h.bytes(&[f.since]);
        h.opt_u8(f.until);
        h.bytes(&[u8::from(f.deprecated)]);
        match &f.replacement {
            Some(r) => {
                h.bytes(&[1]);
                h.str(r);
            }
            None => h.bytes(&[0]),
        }
    }
    let mut cs: Vec<_> = m.constants.iter().collect();
    cs.sort_by(|a, b| (&a.name, a.since).cmp(&(&b.name, b.since)));
    h.u64(cs.len() as u64);
    for c in cs {
        h.bytes(b"C");
        h.str(&c.name);
        match &c.value {
            ConstValue::Int(i) => {
                h.bytes(b"i");
                h.u64(*i as u64);
            }
            ConstValue::Real(r) => {
                h.bytes(b"r");
                h.u64(r.to_bits());
            }
            ConstValue::String(s) => {
                h.bytes(b"s");
                h.str(s);
            }
        }
        h.bytes(&[c.since]);
        h.opt_u8(c.until);
    }
    ManifestHash(h.0)
}
