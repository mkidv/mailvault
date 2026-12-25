// SPDX-License-Identifier: MIT

//! `[MS-PST] §2.2.2.8` Data blocks, `XBLOCK` / `XXBLOCK`, and Subnode B-Trees (`SLBLOCK` / `SIBLOCK`).

use alloc::vec;
use alloc::vec::Vec;

use crate::crc::{compute_crc, compute_sig};
use crate::crypt::{CryptMethod, decode_block, encode_block};
use crate::error::{PstError, PstResult};
use crate::ndb::amap::{align64, align512};
use crate::ndb::header::PstFormat;
use rimio::{RimRead, RimWrite};

/// Maximum unaligned payload bytes in a single Unicode v23 data block (`8192 - 16`).
pub const MAX_BLOCK_PAYLOAD: usize = 8176;
/// Maximum unaligned payload bytes in a single OST 2013+ (v36) data block (`65536 - 16`).
pub const MAX_BLOCK_PAYLOAD_V36: usize = 65520;
/// Maximum aligned block size on disk (including 16-byte trailer).
pub const MAX_BLOCK_DISK_SIZE: usize = 8192;
/// Size of a Unicode `BLOCKTRAILER`.
pub const BLOCK_TRAILER_SIZE: usize = 16;

/// `btype` for `XBLOCK` and `XXBLOCK`.
pub const BTYPE_XBLOCK: u8 = 0x01;
/// `btype` for `SLBLOCK` and `SIBLOCK`.
pub const BTYPE_SUBNODE: u8 = 0x02;

/// Returns `true` if `bid` refers to an internal block (`XBLOCK`, `XXBLOCK`, `SLBLOCK`, `SIBLOCK`).
#[inline]
pub const fn is_internal_bid(bid: u64) -> bool {
    (bid & 0x02) != 0
}

/// Normalizes a BID for BBT lookup (clears reserved bit 0).
#[inline]
pub const fn normalize_bid(bid: u64) -> u64 {
    bid & !0x01
}

/// Computes the total aligned disk size for a Unicode v23 data block of `cb` payload bytes.
#[inline]
pub const fn block_disk_size(cb: usize) -> usize {
    align64((cb + BLOCK_TRAILER_SIZE) as u64) as usize
}

/// Computes the total aligned disk size for a data block of `cb` payload bytes for `format`.
/// - ANSI v14/v15: 12-byte trailer, 64-byte alignment
/// - Unicode v23: 16-byte trailer, 64-byte alignment
/// - OST 2013+ (v36): 24-byte trailer, 512-byte alignment
#[inline]
pub const fn block_disk_size_for(cb: usize, format: PstFormat) -> usize {
    let raw = (cb + format.block_trailer_size()) as u64;
    match format {
        PstFormat::Ansi14 | PstFormat::Unicode23 => align64(raw) as usize,
        PstFormat::Ost2013 => align512(raw) as usize,
    }
}

/// Parsed `BLOCKTRAILER` (Unicode, 16 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockTrailer {
    pub cb: u16,
    pub w_sig: u16,
    pub dw_crc: u32,
    pub bid: u64,
}

impl BlockTrailer {
    pub fn from_bytes(buf: &[u8]) -> Self {
        Self {
            cb: u16::from_le_bytes(buf[0..2].try_into().unwrap()),
            w_sig: u16::from_le_bytes(buf[2..4].try_into().unwrap()),
            dw_crc: u32::from_le_bytes(buf[4..8].try_into().unwrap()),
            bid: u64::from_le_bytes(buf[8..16].try_into().unwrap()),
        }
    }

    pub fn write_to(&self, buf: &mut [u8]) {
        buf[0..2].copy_from_slice(&self.cb.to_le_bytes());
        buf[2..4].copy_from_slice(&self.w_sig.to_le_bytes());
        buf[4..8].copy_from_slice(&self.dw_crc.to_le_bytes());
        buf[8..16].copy_from_slice(&self.bid.to_le_bytes());
    }
}

/// Reads and verifies a single raw block at `(ib, cb, expected_bid)`, returning decoded payload bytes.
pub fn read_raw_block<R: RimRead + ?Sized>(
    io: &mut R,
    ib: u64,
    cb: u16,
    expected_bid: u64,
    crypt: CryptMethod,
    format: PstFormat,
) -> PstResult<Vec<u8>> {
    let payload_len = cb as usize;
    if payload_len > format.max_block_payload() {
        return Err(PstError::Corrupted("data block payload exceeds format max"));
    }
    let disk_size = block_disk_size_for(payload_len, format);
    let mut raw = vec![0u8; disk_size];
    io.read_at(ib, &mut raw)?;

    let trailer_off = disk_size - format.block_trailer_size();
    let trailer = if format.is_ansi() {
        let t = &raw[trailer_off..trailer_off + 12];
        BlockTrailer {
            cb: u16::from_le_bytes(t[0..2].try_into().unwrap()),
            w_sig: u16::from_le_bytes(t[2..4].try_into().unwrap()),
            bid: u32::from_le_bytes(t[4..8].try_into().unwrap()) as u64,
            dw_crc: u32::from_le_bytes(t[8..12].try_into().unwrap()),
        }
    } else {
        BlockTrailer::from_bytes(&raw[trailer_off..trailer_off + BLOCK_TRAILER_SIZE])
    };
    if trailer.cb != cb {
        return Err(PstError::Corrupted("block trailer cb mismatch"));
    }
    let expected_sig = compute_sig(ib, trailer.bid);
    if trailer.w_sig != expected_sig {
        return Err(PstError::SigMismatch {
            context: "data block trailer",
            expected: expected_sig,
            actual: trailer.w_sig,
        });
    }
    let calc_crc = compute_crc(&raw[..payload_len]);
    if trailer.dw_crc != calc_crc {
        return Err(PstError::CrcMismatch {
            context: "data block",
            expected: trailer.dw_crc,
            actual: calc_crc,
        });
    }

    let mut payload = raw[..payload_len].to_vec();
    if !is_internal_bid(expected_bid) {
        decode_block(crypt, expected_bid, &mut payload);
    }

    // OST 2013+ (v36) blocks may be zlib-compressed when cb_inflated > cb in the 24-byte trailer.
    if format.is_ost_2013() && trailer_off + 20 <= disk_size {
        let cb_inflated =
            u16::from_le_bytes(raw[trailer_off + 18..trailer_off + 20].try_into().unwrap())
                as usize;
        if cb_inflated > payload.len() && payload.first() == Some(&0x78) {
            payload =
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&payload, 1024 * 1024)
                    .map_err(|_| PstError::Corrupted("OST v36 zlib block decompression failed"))?;
        }
    }

    Ok(payload)
}

/// Encodes (if external), appends `BLOCKTRAILER`, and writes a single data block at `ib`.
/// Returns the total aligned disk size written.
pub fn write_raw_block<W: RimWrite + ?Sized>(
    io: &mut W,
    ib: u64,
    bid: u64,
    data: &[u8],
    crypt: CryptMethod,
) -> PstResult<usize> {
    if data.len() > MAX_BLOCK_PAYLOAD {
        return Err(PstError::InvalidOperation(
            "single block payload exceeds 8176 bytes",
        ));
    }
    let disk_size = block_disk_size(data.len());
    let mut raw = vec![0u8; disk_size];
    raw[..data.len()].copy_from_slice(data);

    if !is_internal_bid(bid) {
        encode_block(crypt, bid, &mut raw[..data.len()]);
    }

    let crc = compute_crc(&raw[..data.len()]);
    let trailer = BlockTrailer {
        cb: data.len() as u16,
        w_sig: compute_sig(ib, bid),
        dw_crc: crc,
        bid,
    };
    trailer.write_to(&mut raw[disk_size - BLOCK_TRAILER_SIZE..]);
    io.write_at(ib, &raw)?;
    Ok(disk_size)
}

/// Subnode leaf entry (`[MS-PST] §2.2.2.8.3.3.1.1 SLENTRY`, 24 bytes Unicode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlEntry {
    pub nid: u32,
    pub bid_data: u64,
    pub bid_sub: u64,
}

/// Subnode intermediate entry (`[MS-PST] §2.2.2.8.3.3.2.1 SIENTRY`, 16 bytes Unicode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SiEntry {
    pub nid: u32,
    pub bid: u64,
}

/// Parses an `XBLOCK` (`cLevel = 1`) or `XXBLOCK` (`cLevel = 2`) payload (Unicode 8-byte BIDs).
pub fn parse_xblock(data: &[u8]) -> PstResult<(u8, u32, Vec<u64>)> {
    parse_xblock_for(data, PstFormat::Unicode23)
}

/// Parses an `XBLOCK` / `XXBLOCK` payload for `format` (4-byte BIDs for ANSI, 8-byte for Unicode/OST).
pub fn parse_xblock_for(data: &[u8], format: PstFormat) -> PstResult<(u8, u32, Vec<u64>)> {
    if data.len() < 8 {
        return Err(PstError::Corrupted("XBLOCK too short"));
    }
    if data[0] != BTYPE_XBLOCK {
        return Err(PstError::Corrupted("invalid XBLOCK btype"));
    }
    let c_level = data[1];
    if c_level != 1 && c_level != 2 {
        return Err(PstError::Corrupted("invalid XBLOCK cLevel"));
    }
    let c_ent = u16::from_le_bytes(data[2..4].try_into().unwrap()) as usize;
    let lcb_total = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let stride = if format.is_ansi() { 4 } else { 8 };
    let needed = 8 + c_ent * stride;
    if data.len() < needed {
        return Err(PstError::Corrupted("XBLOCK truncated"));
    }
    let mut bids = Vec::with_capacity(c_ent);
    for i in 0..c_ent {
        let off = 8 + i * stride;
        let bid = if format.is_ansi() {
            u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as u64
        } else {
            u64::from_le_bytes(data[off..off + 8].try_into().unwrap())
        };
        bids.push(bid);
    }
    Ok((c_level, lcb_total, bids))
}

/// Serializes an `XBLOCK` (`cLevel = 1`) or `XXBLOCK` (`cLevel = 2`) payload.
pub fn serialize_xblock(c_level: u8, lcb_total: u32, bids: &[u64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + bids.len() * 8);
    out.push(BTYPE_XBLOCK);
    out.push(c_level);
    out.extend_from_slice(&(bids.len() as u16).to_le_bytes());
    out.extend_from_slice(&lcb_total.to_le_bytes());
    for &bid in bids {
        out.extend_from_slice(&bid.to_le_bytes());
    }
    out
}

/// Pads every non-final leaf block of a multi-block payload (`HN`, `TC` row matrix, etc.)
/// to exact `MAX_BLOCK_PAYLOAD` (`8176` bytes), as required by `[MS-PST] §2.2.2.8.3.2`.
pub fn pad_xblock_leaves(blocks: &mut [Vec<u8>]) {
    if blocks.len() > 1 {
        let last = blocks.len() - 1;
        for blk in &mut blocks[..last] {
            if blk.len() < MAX_BLOCK_PAYLOAD {
                blk.resize(MAX_BLOCK_PAYLOAD, 0);
            }
        }
    }
}

/// Parsed subnode block (either `SLBLOCK` leaf or `SIBLOCK` intermediate).
#[derive(Debug, Clone)]
pub enum SubnodeBlock {
    Leaf(Vec<SlEntry>),
    Intermediate(Vec<SiEntry>),
}

/// Parses an `SLBLOCK` (`cLevel = 0`) or `SIBLOCK` (`cLevel = 1`) payload (Unicode).
pub fn parse_subnode_block(data: &[u8]) -> PstResult<SubnodeBlock> {
    parse_subnode_block_for(data, PstFormat::Unicode23)
}

/// Parses an `SLBLOCK` or `SIBLOCK` payload for `format` (ANSI 12B/8B entries or Unicode 24B/16B entries).
pub fn parse_subnode_block_for(data: &[u8], format: PstFormat) -> PstResult<SubnodeBlock> {
    let hdr_len = if format.is_ansi() { 4 } else { 8 };
    if data.len() < hdr_len {
        return Err(PstError::Corrupted("subnode block too short"));
    }
    if data[0] != BTYPE_SUBNODE {
        return Err(PstError::Corrupted("invalid subnode block btype"));
    }
    let c_level = data[1];
    let c_ent = u16::from_le_bytes(data[2..4].try_into().unwrap()) as usize;
    match c_level {
        0 => {
            if format.is_ansi() {
                let needed = 4 + c_ent * 12;
                if data.len() < needed {
                    return Err(PstError::Corrupted("ANSI SLBLOCK truncated"));
                }
                let mut entries = Vec::with_capacity(c_ent);
                for i in 0..c_ent {
                    let off = 4 + i * 12;
                    let nid = u32::from_le_bytes(data[off..off + 4].try_into().unwrap());
                    let bid_data =
                        u32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()) as u64;
                    let bid_sub =
                        u32::from_le_bytes(data[off + 8..off + 12].try_into().unwrap()) as u64;
                    entries.push(SlEntry {
                        nid,
                        bid_data,
                        bid_sub,
                    });
                }
                Ok(SubnodeBlock::Leaf(entries))
            } else {
                let needed = 8 + c_ent * 24;
                if data.len() < needed {
                    return Err(PstError::Corrupted("SLBLOCK truncated"));
                }
                let mut entries = Vec::with_capacity(c_ent);
                for i in 0..c_ent {
                    let off = 8 + i * 24;
                    let nid = u64::from_le_bytes(data[off..off + 8].try_into().unwrap()) as u32;
                    let bid_data = u64::from_le_bytes(data[off + 8..off + 16].try_into().unwrap());
                    let bid_sub = u64::from_le_bytes(data[off + 16..off + 24].try_into().unwrap());
                    entries.push(SlEntry {
                        nid,
                        bid_data,
                        bid_sub,
                    });
                }
                Ok(SubnodeBlock::Leaf(entries))
            }
        }
        1 => {
            if format.is_ansi() {
                let needed = 4 + c_ent * 8;
                if data.len() < needed {
                    return Err(PstError::Corrupted("ANSI SIBLOCK truncated"));
                }
                let mut entries = Vec::with_capacity(c_ent);
                for i in 0..c_ent {
                    let off = 4 + i * 8;
                    let nid = u32::from_le_bytes(data[off..off + 4].try_into().unwrap());
                    let bid = u32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()) as u64;
                    entries.push(SiEntry { nid, bid });
                }
                Ok(SubnodeBlock::Intermediate(entries))
            } else {
                let needed = 8 + c_ent * 16;
                if data.len() < needed {
                    return Err(PstError::Corrupted("SIBLOCK truncated"));
                }
                let mut entries = Vec::with_capacity(c_ent);
                for i in 0..c_ent {
                    let off = 8 + i * 16;
                    let nid = u64::from_le_bytes(data[off..off + 8].try_into().unwrap()) as u32;
                    let bid = u64::from_le_bytes(data[off + 8..off + 16].try_into().unwrap());
                    entries.push(SiEntry { nid, bid });
                }
                Ok(SubnodeBlock::Intermediate(entries))
            }
        }
        _ => Err(PstError::Corrupted("invalid subnode block cLevel")),
    }
}

/// Serializes an `SLBLOCK` (`cLevel = 0`) from sorted `SlEntry` items.
pub fn serialize_slblock(entries: &[SlEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + entries.len() * 24);
    out.push(BTYPE_SUBNODE);
    out.push(0); // cLevel = 0
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // dwPadding
    for e in entries {
        out.extend_from_slice(&(e.nid as u64).to_le_bytes());
        out.extend_from_slice(&e.bid_data.to_le_bytes());
        out.extend_from_slice(&e.bid_sub.to_le_bytes());
    }
    out
}

/// Serializes an `SIBLOCK` (`cLevel = 1`) from sorted `SiEntry` items.
pub fn serialize_siblock(entries: &[SiEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + entries.len() * 16);
    out.push(BTYPE_SUBNODE);
    out.push(1); // cLevel = 1
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // dwPadding
    for e in entries {
        out.extend_from_slice(&(e.nid as u64).to_le_bytes());
        out.extend_from_slice(&e.bid.to_le_bytes());
    }
    out
}
