//! The plugin ABI: exported symbols, the header and the version constants.
//!
//! A plugin is a shared library exporting:
//!
//! | Symbol | Kind | Content |
//! |---|---|---|
//! | [`HEADER_SYMBOL`] | read-only data, [`Header::SIZE`] bytes | the [`Header`] |
//! | [`PAYLOAD_SYMBOL`] | read-only data | the payload (`docs/plugins.md`): target, ISA features, then per program its name, language version, strict flag, manifest hash, lowered IR, body layouts and table references |
//! | `lsai_body_<p>_<f>` ([`body_symbol`]) | function | the body of function `f` of program `p`, with the C signature of [`leekscript_jit::aot::AotEntry`] |
//!
//! Every integer of the header is little-endian; [`Header`] is `#[repr(C)]` with the same
//! layout on little-endian targets, for C consumers.

/// The first bytes of the header.
pub const MAGIC: [u8; 8] = *b"LSAIPLUG";

/// The ABI version: the header layout, the payload encoding, the body signature, the table
/// layout and the meaning of the helpers. Bumped on any change of one of them.
pub const ABI_VERSION: u32 = 3;

/// The toolchain that writes and reads plugins (the IR and the helpers' semantics belong to
/// it): `leekscript-aot <version>`.
pub const TOOLCHAIN: &str = concat!("leekscript-aot ", env!("CARGO_PKG_VERSION"));

/// The header's symbol.
pub const HEADER_SYMBOL: &str = "lsai_header";

/// The payload's symbol.
pub const PAYLOAD_SYMBOL: &str = "lsai_payload";

/// The symbol of the body of function `func` of program `program`.
pub fn body_symbol(program: usize, func: usize) -> String {
    format!("lsai_body_{program}_{func}")
}

/// The fixed-size header at [`HEADER_SYMBOL`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// [`MAGIC`].
    pub magic: [u8; 8],
    /// [`ABI_VERSION`].
    pub abi_version: u32,
    /// [`Header::SIZE`].
    pub header_size: u32,
    /// [`TOOLCHAIN`], NUL-padded.
    pub toolchain: [u8; 32],
    /// Number of helpers at the start of the bodies' table.
    pub helper_count: u32,
    /// Number of programs.
    pub program_count: u32,
    /// [`leekscript_jit::aot::helper_fingerprint`].
    pub helper_fingerprint: u64,
    /// Size of the payload in bytes.
    pub payload_size: u64,
    /// FNV-1a 64 of the payload.
    pub payload_checksum: u64,
}

impl Header {
    /// Size of the header in bytes.
    pub const SIZE: usize = 80;

    /// The toolchain field of [`TOOLCHAIN`].
    pub fn toolchain_field() -> [u8; 32] {
        let mut t = [0u8; 32];
        let b = TOOLCHAIN.as_bytes();
        let n = b.len().min(32);
        t[..n].copy_from_slice(&b[..n]);
        t
    }

    /// The toolchain field as text.
    pub fn toolchain_name(&self) -> String {
        let end = self.toolchain.iter().position(|&b| b == 0).unwrap_or(32);
        String::from_utf8_lossy(&self.toolchain[..end]).into_owned()
    }

    /// The header's bytes.
    pub fn to_bytes(&self) -> [u8; Header::SIZE] {
        let mut b = [0u8; Header::SIZE];
        b[0..8].copy_from_slice(&self.magic);
        b[8..12].copy_from_slice(&self.abi_version.to_le_bytes());
        b[12..16].copy_from_slice(&self.header_size.to_le_bytes());
        b[16..48].copy_from_slice(&self.toolchain);
        b[48..52].copy_from_slice(&self.helper_count.to_le_bytes());
        b[52..56].copy_from_slice(&self.program_count.to_le_bytes());
        b[56..64].copy_from_slice(&self.helper_fingerprint.to_le_bytes());
        b[64..72].copy_from_slice(&self.payload_size.to_le_bytes());
        b[72..80].copy_from_slice(&self.payload_checksum.to_le_bytes());
        b
    }

    /// Reads a header (`None`: fewer than [`Header::SIZE`] bytes).
    pub fn from_bytes(b: &[u8]) -> Option<Header> {
        let b: &[u8; Header::SIZE] = b.get(..Header::SIZE)?.try_into().ok()?;
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let u64_at = |i: usize| {
            let mut a = [0u8; 8];
            a.copy_from_slice(&b[i..i + 8]);
            u64::from_le_bytes(a)
        };
        let mut magic = [0u8; 8];
        magic.copy_from_slice(&b[0..8]);
        let mut toolchain = [0u8; 32];
        toolchain.copy_from_slice(&b[16..48]);
        Some(Header {
            magic,
            abi_version: u32_at(8),
            header_size: u32_at(12),
            toolchain,
            helper_count: u32_at(48),
            program_count: u32_at(52),
            helper_fingerprint: u64_at(56),
            payload_size: u64_at(64),
            payload_checksum: u64_at(72),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_layout_matches_repr_c() {
        assert_eq!(std::mem::size_of::<Header>(), Header::SIZE);
        let h = Header {
            magic: MAGIC,
            abi_version: ABI_VERSION,
            header_size: Header::SIZE as u32,
            toolchain: Header::toolchain_field(),
            helper_count: 7,
            program_count: 2,
            helper_fingerprint: 0x0102_0304_0506_0708,
            payload_size: 99,
            payload_checksum: u64::MAX,
        };
        assert_eq!(Header::from_bytes(&h.to_bytes()), Some(h));
        assert_eq!(h.toolchain_name(), TOOLCHAIN);
    }
}
