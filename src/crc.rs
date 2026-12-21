// SPDX-License-Identifier: MIT

//! `[MS-PST]` CRC-32 (§5.3) and Block/Page Signature (§5.5) computation.
//!
//! Note: PST CRC-32 uses the standard IEEE polynomial `0xEDB88320` (reflected),
//! with an initial value of `0x00000000` and **no final XOR**.

/// Precomputed CRC-32 lookup table for polynomial `0xEDB88320`.
const fn make_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = make_crc_table();

/// Computes the `[MS-PST] §5.3` CRC-32 over `data`.
#[inline]
pub fn compute_crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc = (crc >> 8) ^ CRC_TABLE[((crc ^ (b as u32)) & 0xFF) as usize];
    }
    crc
}

/// Computes the `[MS-PST] §5.5` 16-bit block/page signature from `(ib, bid)`.
///
/// Both `ib` and `bid` are truncated to 32-bit `DWORD`s as required by the spec.
#[inline]
pub const fn compute_sig(ib: u64, bid: u64) -> u16 {
    let x = (ib as u32) ^ (bid as u32);
    ((x >> 16) ^ (x & 0xFFFF)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_crc_empty_and_known() {
        assert_eq!(compute_crc(&[]), 0);
        // Verified against [MS-PST] §5.3 algorithm:
        // single byte 0x01 -> CRC_TABLE[1] = 0x77073096
        assert_eq!(compute_crc(&[0x01]), 0x7707_3096);
    }

    #[test]
    fn test_compute_sig() {
        assert_eq!(compute_sig(0, 0), 0);
        assert_eq!(compute_sig(0x0001_0002, 0x0003_0004), 0x0002 ^ 0x0006);
        // Upper 32 bits must be ignored
        assert_eq!(
            compute_sig(0xDEAD_BEEF_0001_0002, 0xCAFE_BABE_0003_0004),
            compute_sig(0x0001_0002, 0x0003_0004)
        );
    }
}
