// SPDX-License-Identifier: MIT

//! `[MS-PST] §2.2.2.6` Header parsing and serialization.
//!
//! Supports:
//! - Unicode v23 PST/OST (read + write, 512-byte pages)
//! - Unicode v36 OST 2013+ (read-only, 4096-byte pages)

use crate::crc::compute_crc;
use crate::crypt::CryptMethod;
use crate::error::{PstError, PstResult};
use rimio::{RimRead, RimWrite};

/// Magic signature `!BDN` (`0x4E444221` little-endian).
pub const NDB_MAGIC: u32 = 0x4E44_4221;
/// Client magic `SM` (`0x4D53` little-endian) for `.pst` / legacy `.ost`.
pub const CLIENT_MAGIC: u16 = 0x4D53;
/// Client magic `SO` (`0x4F53` little-endian) used by Outlook 2013+ `.ost` (v36).
pub const CLIENT_MAGIC_OST: u16 = 0x4F53;
/// Legacy ANSI PST format versions (Outlook 97–2002).
pub const VER_ANSI_14: u16 = 14;
pub const VER_ANSI_15: u16 = 15;
/// Standard Unicode PST/OST format version (v23).
pub const VER_UNICODE_23: u16 = 23;
/// Outlook 2013+ OST format version (v36).
pub const VER_OST_2013: u16 = 36;
/// Standard Unicode client version.
pub const VER_CLIENT_UNICODE: u16 = 19;
/// Required sentinel byte at header offset 512.
pub const HEADER_SENTINEL: u8 = 0x80;
/// Total header size in bytes (Unicode).
pub const HEADER_SIZE: usize = 564;
/// Offset of the first AMap page in a Unicode PST (`0x4400`).
pub const FIRST_AMAP_OFFSET: u64 = 0x4400;
/// Valid AMap marker for Unicode PSTs (`VALID_AMAP2`).
pub const VALID_AMAP2: u8 = 0x02;

/// Block Reference (`[MS-PST] §2.2.2.4 BREF`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bref {
    pub bid: u64,
    pub ib: u64,
}

impl Bref {
    pub const fn new(bid: u64, ib: u64) -> Self {
        Self { bid, ib }
    }

    pub fn from_bytes(buf: &[u8]) -> Self {
        let bid = u64::from_le_bytes(buf[0..8].try_into().unwrap());
        let ib = u64::from_le_bytes(buf[8..16].try_into().unwrap());
        Self { bid, ib }
    }

    pub fn write_to(&self, buf: &mut [u8]) {
        buf[0..8].copy_from_slice(&self.bid.to_le_bytes());
        buf[8..16].copy_from_slice(&self.ib.to_le_bytes());
    }
}

/// `[MS-PST] §2.2.2.5 ROOT` structure (72 bytes for Unicode).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PstRoot {
    pub dw_reserved: u32,
    pub ib_file_eof: u64,
    pub ib_amap_last: u64,
    pub cb_amap_free: u64,
    pub cb_pmap_free: u64,
    pub bref_nbt: Bref,
    pub bref_bbt: Bref,
    pub f_amap_valid: u8,
    pub b_reserved: u8,
    pub w_reserved: u16,
}

impl PstRoot {
    pub fn from_bytes(buf: &[u8]) -> Self {
        Self {
            dw_reserved: u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            ib_file_eof: u64::from_le_bytes(buf[4..12].try_into().unwrap()),
            ib_amap_last: u64::from_le_bytes(buf[12..20].try_into().unwrap()),
            cb_amap_free: u64::from_le_bytes(buf[20..28].try_into().unwrap()),
            cb_pmap_free: u64::from_le_bytes(buf[28..36].try_into().unwrap()),
            bref_nbt: Bref::from_bytes(&buf[36..52]),
            bref_bbt: Bref::from_bytes(&buf[52..68]),
            f_amap_valid: buf[68],
            b_reserved: buf[69],
            w_reserved: u16::from_le_bytes(buf[70..72].try_into().unwrap()),
        }
    }

    pub fn write_to(&self, buf: &mut [u8]) {
        buf[0..4].copy_from_slice(&self.dw_reserved.to_le_bytes());
        buf[4..12].copy_from_slice(&self.ib_file_eof.to_le_bytes());
        buf[12..20].copy_from_slice(&self.ib_amap_last.to_le_bytes());
        buf[20..28].copy_from_slice(&self.cb_amap_free.to_le_bytes());
        buf[28..36].copy_from_slice(&self.cb_pmap_free.to_le_bytes());
        self.bref_nbt.write_to(&mut buf[36..52]);
        self.bref_bbt.write_to(&mut buf[52..68]);
        buf[68] = self.f_amap_valid;
        buf[69] = self.b_reserved;
        buf[70..72].copy_from_slice(&self.w_reserved.to_le_bytes());
    }
}

/// Format variant derived from `HEADER.wVer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PstFormat {
    /// Legacy ANSI PST (v14/v15, 32-bit offsets/BIDs, 512-byte pages, read-only).
    Ansi14,
    /// Standard Unicode PST/OST (v23, 512-byte pages).
    Unicode23,
    /// Outlook 2013+ OST (v36, 4096-byte pages).
    Ost2013,
}

impl PstFormat {
    #[inline]
    pub const fn page_size(self) -> usize {
        match self {
            Self::Ansi14 | Self::Unicode23 => 512,
            Self::Ost2013 => 4096,
        }
    }

    #[inline]
    pub const fn page_trailer_size(self) -> usize {
        match self {
            Self::Ansi14 => 12,
            Self::Unicode23 => 16,
            Self::Ost2013 => 24,
        }
    }

    #[inline]
    pub const fn block_trailer_size(self) -> usize {
        match self {
            Self::Ansi14 => 12,
            Self::Unicode23 => 16,
            Self::Ost2013 => 24,
        }
    }

    #[inline]
    pub const fn block_alignment(self) -> u64 {
        match self {
            Self::Ansi14 | Self::Unicode23 => 64,
            Self::Ost2013 => 512,
        }
    }

    #[inline]
    pub const fn max_block_payload(self) -> usize {
        match self {
            Self::Ansi14 => 8180,
            Self::Unicode23 => 8176,
            Self::Ost2013 => 65512,
        }
    }

    #[inline]
    pub const fn is_ansi(self) -> bool {
        matches!(self, Self::Ansi14)
    }

    #[inline]
    pub const fn is_ost_2013(self) -> bool {
        matches!(self, Self::Ost2013)
    }
}

/// Parsed `[MS-PST] §2.2.2.6` Unicode Header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstHeader {
    pub dw_magic: u32,
    pub dw_crc_partial: u32,
    pub w_magic_client: u16,
    pub w_ver: u16,
    pub w_ver_client: u16,
    pub b_platform_create: u8,
    pub b_platform_access: u8,
    pub dw_reserved1: u32,
    pub dw_reserved2: u32,
    pub bid_unused: u64,
    pub bid_next_p: u64,
    pub dw_unique: u32,
    pub rgnid: [u32; 32],
    pub qw_unused: u64,
    pub root: PstRoot,
    pub dw_align: u32,
    pub rgb_fm: [u8; 128],
    pub rgb_fp: [u8; 128],
    pub b_sentinel: u8,
    pub b_crypt_method: CryptMethod,
    pub rgb_reserved: [u8; 2],
    pub bid_next_b: u64,
    pub dw_crc_full: u32,
    pub rgb_version_encoded: [u8; 3],
    pub b_lock_semaphore: u8,
    pub rgb_lock: [u8; 32],
}

impl PstHeader {
    /// Creates a brand-new valid Unicode v23 PST header.
    pub fn new_unicode(crypt_method: CryptMethod) -> Self {
        // 0x400 is Outlook's standard base for user-allocated folders/messages/etc., well above all special NIDs.
        let rgnid = [0x400u32; 32];
        Self {
            dw_magic: NDB_MAGIC,
            dw_crc_partial: 0,
            w_magic_client: CLIENT_MAGIC,
            w_ver: VER_UNICODE_23,
            w_ver_client: VER_CLIENT_UNICODE,
            b_platform_create: 0x01,
            b_platform_access: 0x01,
            dw_reserved1: 0,
            dw_reserved2: 0,
            bid_unused: 0,
            bid_next_p: 1,
            dw_unique: 1,
            rgnid,
            qw_unused: 0,
            root: PstRoot {
                dw_reserved: 0,
                ib_file_eof: 0,
                ib_amap_last: FIRST_AMAP_OFFSET,
                cb_amap_free: 0,
                cb_pmap_free: 0,
                bref_nbt: Bref::default(),
                bref_bbt: Bref::default(),
                f_amap_valid: VALID_AMAP2,
                b_reserved: 0,
                w_reserved: 0,
            },
            dw_align: 0,
            rgb_fm: [0xFF; 128],
            rgb_fp: [0xFF; 128],
            b_sentinel: HEADER_SENTINEL,
            b_crypt_method: crypt_method,
            rgb_reserved: [0; 2],
            bid_next_b: 4,
            dw_crc_full: 0,
            rgb_version_encoded: [0; 3],
            b_lock_semaphore: 0,
            rgb_lock: [0; 32],
        }
    }

    /// Returns the detected PST/OST format variant.
    pub fn format(&self) -> PstResult<PstFormat> {
        match self.w_ver {
            VER_ANSI_14 | VER_ANSI_15 => Ok(PstFormat::Ansi14),
            23..=35 => Ok(PstFormat::Unicode23),
            36 => Ok(PstFormat::Ost2013),
            other => Err(PstError::UnsupportedVersion(other)),
        }
    }

    /// Allocates the next page BID (`bidNextP`).
    pub fn alloc_page_bid(&mut self) -> u64 {
        let bid = self.bid_next_p;
        self.bid_next_p += 1;
        bid
    }

    /// Allocates the next data block BID (`bidNextB`, always a multiple of 4).
    /// If `internal` is true, sets bit 1 (`0x02`) as required for XBLOCK/XXBLOCK/SLBLOCK/SIBLOCK.
    pub fn alloc_block_bid(&mut self, internal: bool) -> u64 {
        // Ensure bid_next_b is aligned to 4
        if (self.bid_next_b & 0x03) != 0 {
            self.bid_next_b = (self.bid_next_b + 3) & !0x03;
        }
        if self.bid_next_b == 0 {
            self.bid_next_b = 4;
        }
        let base = self.bid_next_b;
        self.bid_next_b += 4;
        if internal { base | 0x02 } else { base }
    }

    /// Allocates a new NID for the given `nid_type` (`0..32`), updating `rgnid[nid_type]`.
    pub fn alloc_nid(&mut self, nid_type: u8) -> u32 {
        let idx = (nid_type & 0x1F) as usize;
        let nid_index = self.rgnid[idx].max(0x400);
        self.rgnid[idx] = nid_index + 1;
        (nid_index << 5) | (nid_type as u32 & 0x1F)
    }

    /// Reads and validates the header from offset 0 of `io`.
    pub fn read_from<R: RimRead + ?Sized>(io: &mut R) -> PstResult<Self> {
        let mut buf = [0u8; HEADER_SIZE];
        io.read_at(0, &mut buf)?;
        Self::from_bytes(&buf)
    }

    /// Parses and validates a 564-byte Unicode header buffer.
    pub fn from_bytes(buf: &[u8; HEADER_SIZE]) -> PstResult<Self> {
        let dw_magic = u32::from_le_bytes(buf[0..4].try_into().unwrap());
        if dw_magic != NDB_MAGIC {
            return Err(PstError::InvalidHeader("invalid magic (expected !BDN)"));
        }

        let dw_crc_partial = u32::from_le_bytes(buf[4..8].try_into().unwrap());
        let calc_partial = compute_crc(&buf[8..479]);
        if dw_crc_partial != calc_partial {
            return Err(PstError::CrcMismatch {
                context: "header dwCRCPartial",
                expected: dw_crc_partial,
                actual: calc_partial,
            });
        }

        let w_magic_client = u16::from_le_bytes(buf[8..10].try_into().unwrap());
        if w_magic_client != CLIENT_MAGIC && w_magic_client != CLIENT_MAGIC_OST {
            return Err(PstError::InvalidHeader(
                "invalid client magic (expected SM or SO)",
            ));
        }

        let w_ver = u16::from_le_bytes(buf[10..12].try_into().unwrap());
        if w_ver == VER_ANSI_14 || w_ver == VER_ANSI_15 {
            return Self::from_ansi_bytes(buf, dw_magic, dw_crc_partial, w_magic_client, w_ver);
        }
        if w_ver < VER_UNICODE_23 {
            return Err(PstError::UnsupportedVersion(w_ver));
        }

        let b_sentinel = buf[512];
        if b_sentinel != HEADER_SENTINEL {
            return Err(PstError::InvalidHeader("invalid sentinel (expected 0x80)"));
        }

        let dw_crc_full = u32::from_le_bytes(buf[524..528].try_into().unwrap());
        let calc_full = compute_crc(&buf[8..524]);
        if dw_crc_full != calc_full {
            return Err(PstError::CrcMismatch {
                context: "header dwCRCFull",
                expected: dw_crc_full,
                actual: calc_full,
            });
        }

        let mut rgnid = [0u32; 32];
        for (i, slot) in rgnid.iter_mut().enumerate() {
            let off = 44 + i * 4;
            *slot = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        }

        let mut rgb_fm = [0u8; 128];
        rgb_fm.copy_from_slice(&buf[256..384]);
        let mut rgb_fp = [0u8; 128];
        rgb_fp.copy_from_slice(&buf[384..512]);
        let mut rgb_lock = [0u8; 32];
        rgb_lock.copy_from_slice(&buf[532..564]);

        let b_crypt_method = CryptMethod::from_u8(buf[513])?;

        Ok(Self {
            dw_magic,
            dw_crc_partial,
            w_magic_client,
            w_ver,
            w_ver_client: u16::from_le_bytes(buf[12..14].try_into().unwrap()),
            b_platform_create: buf[14],
            b_platform_access: buf[15],
            dw_reserved1: u32::from_le_bytes(buf[16..20].try_into().unwrap()),
            dw_reserved2: u32::from_le_bytes(buf[20..24].try_into().unwrap()),
            bid_unused: u64::from_le_bytes(buf[24..32].try_into().unwrap()),
            bid_next_p: u64::from_le_bytes(buf[32..40].try_into().unwrap()),
            dw_unique: u32::from_le_bytes(buf[40..44].try_into().unwrap()),
            rgnid,
            qw_unused: u64::from_le_bytes(buf[172..180].try_into().unwrap()),
            root: PstRoot::from_bytes(&buf[180..252]),
            dw_align: u32::from_le_bytes(buf[252..256].try_into().unwrap()),
            rgb_fm,
            rgb_fp,
            b_sentinel,
            b_crypt_method,
            rgb_reserved: [buf[514], buf[515]],
            bid_next_b: u64::from_le_bytes(buf[516..524].try_into().unwrap()),
            dw_crc_full,
            rgb_version_encoded: [buf[528], buf[529], buf[530]],
            b_lock_semaphore: buf[531],
            rgb_lock,
        })
    }

    /// Parses and validates an ANSI v14/v15 PST header (`[MS-PST]` §2.2.2.6 ANSI).
    fn from_ansi_bytes(
        buf: &[u8; HEADER_SIZE],
        dw_magic: u32,
        dw_crc_partial: u32,
        w_magic_client: u16,
        w_ver: u16,
    ) -> PstResult<Self> {
        let b_sentinel = buf[460];
        if b_sentinel != HEADER_SENTINEL {
            return Err(PstError::InvalidHeader(
                "invalid ANSI sentinel at offset 460 (expected 0x80)",
            ));
        }
        let b_crypt_method = CryptMethod::from_u8(buf[461])?;
        let mut rgnid = [0u32; 32];
        for (i, slot) in rgnid.iter_mut().enumerate() {
            let off = 36 + i * 4;
            *slot = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        }
        // ANSI ROOT (40 bytes at offset 164..204)
        let r = &buf[164..204];
        let root = PstRoot {
            dw_reserved: u32::from_le_bytes(r[0..4].try_into().unwrap()),
            ib_file_eof: u32::from_le_bytes(r[4..8].try_into().unwrap()) as u64,
            ib_amap_last: u32::from_le_bytes(r[8..12].try_into().unwrap()) as u64,
            cb_amap_free: u32::from_le_bytes(r[12..16].try_into().unwrap()) as u64,
            cb_pmap_free: u32::from_le_bytes(r[16..20].try_into().unwrap()) as u64,
            bref_nbt: Bref::new(
                u32::from_le_bytes(r[20..24].try_into().unwrap()) as u64,
                u32::from_le_bytes(r[24..28].try_into().unwrap()) as u64,
            ),
            bref_bbt: Bref::new(
                u32::from_le_bytes(r[28..32].try_into().unwrap()) as u64,
                u32::from_le_bytes(r[32..36].try_into().unwrap()) as u64,
            ),
            f_amap_valid: r[36],
            b_reserved: r[37],
            w_reserved: u16::from_le_bytes(r[38..40].try_into().unwrap()),
        };
        let mut rgb_fm = [0u8; 128];
        rgb_fm.copy_from_slice(&buf[204..332]);
        let mut rgb_fp = [0u8; 128];
        rgb_fp.copy_from_slice(&buf[332..460]);

        Ok(Self {
            dw_magic,
            dw_crc_partial,
            w_magic_client,
            w_ver,
            w_ver_client: u16::from_le_bytes(buf[12..14].try_into().unwrap()),
            b_platform_create: buf[14],
            b_platform_access: buf[15],
            dw_reserved1: u32::from_le_bytes(buf[16..20].try_into().unwrap()),
            dw_reserved2: u32::from_le_bytes(buf[20..24].try_into().unwrap()),
            bid_unused: 0,
            bid_next_b: u32::from_le_bytes(buf[24..28].try_into().unwrap()) as u64,
            bid_next_p: u32::from_le_bytes(buf[28..32].try_into().unwrap()) as u64,
            dw_unique: u32::from_le_bytes(buf[32..36].try_into().unwrap()),
            rgnid,
            qw_unused: 0,
            root,
            dw_align: 0,
            rgb_fm,
            rgb_fp,
            b_sentinel,
            b_crypt_method,
            rgb_reserved: [buf[462], buf[463]],
            dw_crc_full: 0,
            rgb_version_encoded: [0; 3],
            b_lock_semaphore: 0,
            rgb_lock: [0; 32],
        })
    }

    /// Serializes the header into a 564-byte buffer, recomputing `dwCRCPartial` and `dwCRCFull`.
    pub fn to_bytes(&mut self) -> [u8; HEADER_SIZE] {
        let mut buf = [0u8; HEADER_SIZE];
        buf[0..4].copy_from_slice(&self.dw_magic.to_le_bytes());
        buf[8..10].copy_from_slice(&self.w_magic_client.to_le_bytes());
        buf[10..12].copy_from_slice(&self.w_ver.to_le_bytes());
        buf[12..14].copy_from_slice(&self.w_ver_client.to_le_bytes());
        buf[14] = self.b_platform_create;
        buf[15] = self.b_platform_access;
        buf[16..20].copy_from_slice(&self.dw_reserved1.to_le_bytes());
        buf[20..24].copy_from_slice(&self.dw_reserved2.to_le_bytes());
        buf[24..32].copy_from_slice(&self.bid_unused.to_le_bytes());
        buf[32..40].copy_from_slice(&self.bid_next_p.to_le_bytes());
        buf[40..44].copy_from_slice(&self.dw_unique.to_le_bytes());
        for (i, &val) in self.rgnid.iter().enumerate() {
            let off = 44 + i * 4;
            buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
        buf[172..180].copy_from_slice(&self.qw_unused.to_le_bytes());
        self.root.write_to(&mut buf[180..252]);
        buf[252..256].copy_from_slice(&self.dw_align.to_le_bytes());
        buf[256..384].copy_from_slice(&self.rgb_fm);
        buf[384..512].copy_from_slice(&self.rgb_fp);
        buf[512] = self.b_sentinel;
        buf[513] = self.b_crypt_method as u8;
        buf[514..516].copy_from_slice(&self.rgb_reserved);
        buf[516..524].copy_from_slice(&self.bid_next_b.to_le_bytes());
        buf[528..531].copy_from_slice(&self.rgb_version_encoded);
        buf[531] = self.b_lock_semaphore;
        buf[532..564].copy_from_slice(&self.rgb_lock);

        self.dw_crc_partial = compute_crc(&buf[8..479]);
        buf[4..8].copy_from_slice(&self.dw_crc_partial.to_le_bytes());

        self.dw_crc_full = compute_crc(&buf[8..524]);
        buf[524..528].copy_from_slice(&self.dw_crc_full.to_le_bytes());

        buf
    }

    /// Writes the header to offset 0 of `io`, incrementing `dw_unique`.
    pub fn write_to<W: RimWrite + ?Sized>(&mut self, io: &mut W) -> PstResult<()> {
        self.dw_unique = self.dw_unique.wrapping_add(1).max(1);
        let bytes = self.to_bytes();
        io.write_at(0, &bytes)?;
        Ok(())
    }
}
