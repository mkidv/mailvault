// SPDX-License-Identifier: MIT

//! `[MS-PST] §2.2.2.7.7` BBT (Block B-Tree) and NBT (Node B-Tree) page reading and CoW writing.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use crate::crc::{compute_crc, compute_sig};
use crate::error::{PstError, PstResult};
use crate::ndb::amap::AMapManager;
use crate::ndb::header::{Bref, PstFormat, PstHeader};
use rimio::{RimIO, RimRead};

/// Page type for BBT pages (`ptypeBBT`).
pub const PTYPE_BBT: u8 = 0x80;
/// Page type for NBT pages (`ptypeNBT`).
pub const PTYPE_NBT: u8 = 0x81;

/// Unicode v23 B-Tree page size.
pub const BTPAGE_SIZE_V23: usize = 512;
/// Usable entry area in a v23 BTPAGE.
pub const BTPAGE_ENTRIES_BYTES_V23: usize = 488;

/// Entry size for intermediate `BTENTRY` (Unicode).
pub const BTENTRY_SIZE: usize = 24;
/// Entry size for leaf `BBTENTRY` (Unicode).
pub const BBTENTRY_SIZE: usize = 24;
/// Entry size for leaf `NBTENTRY` (Unicode).
pub const NBTENTRY_SIZE: usize = 32;

/// Leaf entry in the Block B-Tree (`[MS-PST] §2.2.2.7.7.3 BBTENTRY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BbtEntry {
    pub bref: Bref,
    pub cb: u16,
    pub c_ref: u16,
}

/// Leaf entry in the Node B-Tree (`[MS-PST] §2.2.2.7.7.4 NBTENTRY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NbtEntry {
    pub nid: u32,
    pub bid_data: u64,
    pub bid_sub: u64,
    pub nid_parent: u32,
}

/// Intermediate entry in BBT/NBT (`[MS-PST] §2.2.2.7.7.2 BTENTRY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BtEntry {
    pub bt_key: u64,
    pub bref: Bref,
}

/// Reads and validates a B-Tree page (supports both v23 512-byte and v36 4096-byte OST pages).
fn read_btpage<R: RimRead + ?Sized>(
    io: &mut R,
    bref: Bref,
    expected_ptype: u8,
    format: PstFormat,
) -> PstResult<(Vec<u8>, usize, usize, u8)> {
    let page_size = format.page_size();
    let trailer_size = format.page_trailer_size();
    let mut buf = vec![0u8; page_size];
    io.read_at(bref.ib, &mut buf)?;

    let trailer_off = page_size - trailer_size;
    let ptype = buf[trailer_off];
    let ptype_repeat = buf[trailer_off + 1];
    if ptype != expected_ptype || ptype_repeat != expected_ptype {
        return Err(PstError::Corrupted("BTPAGE ptype mismatch"));
    }

    let (w_sig, dw_crc, trailer_bid, crc_len) = if format.is_ansi() {
        // ANSI PAGETRAILER (12 bytes at 500..512): ptype(1), ptypeRepeat(1), wSig(2), bid(4), dwCRC(4)
        let w_sig = u16::from_le_bytes(buf[trailer_off + 2..trailer_off + 4].try_into().unwrap());
        let bid =
            u32::from_le_bytes(buf[trailer_off + 4..trailer_off + 8].try_into().unwrap()) as u64;
        let dw_crc = u32::from_le_bytes(buf[trailer_off + 8..trailer_off + 12].try_into().unwrap());
        (w_sig, dw_crc, bid, 500usize)
    } else {
        let w_sig = u16::from_le_bytes(buf[trailer_off + 2..trailer_off + 4].try_into().unwrap());
        let dw_crc = u32::from_le_bytes(buf[trailer_off + 4..trailer_off + 8].try_into().unwrap());
        let bid = u64::from_le_bytes(buf[trailer_off + 8..trailer_off + 16].try_into().unwrap());
        let crc_len = if format.is_ost_2013() {
            trailer_off
        } else {
            496
        };
        (w_sig, dw_crc, bid, crc_len)
    };

    let expected_sig = compute_sig(bref.ib, trailer_bid);
    if w_sig != expected_sig {
        return Err(PstError::SigMismatch {
            context: "BTPAGE trailer",
            expected: expected_sig,
            actual: w_sig,
        });
    }

    let actual_crc = compute_crc(&buf[..crc_len]);
    if dw_crc != actual_crc {
        return Err(PstError::CrcMismatch {
            context: "BTPAGE",
            expected: dw_crc,
            actual: actual_crc,
        });
    }

    let (c_ent, cb_ent, c_level, entry_area_len) = if format.is_ost_2013() {
        // OST 2013 (v36, 4096-byte page):
        // entries: 0..4056, cEnt: u16 @ 4056, cEntMax: u16 @ 4058, cbEnt: u8 @ 4060, cLevel: u8 @ 4061
        let c_ent = u16::from_le_bytes(buf[4056..4058].try_into().unwrap()) as usize;
        let cb_ent = buf[4060] as usize;
        let c_level = buf[4061];
        (c_ent, cb_ent, c_level, 4056usize)
    } else if format.is_ansi() {
        // ANSI (v14/v15, 512-byte page):
        // entries: 0..496, cEnt: u8 @ 496, cEntMax: u8 @ 497, cbEnt: u8 @ 498, cLevel: u8 @ 499
        let c_ent = buf[496] as usize;
        let cb_ent = buf[498] as usize;
        let c_level = buf[499];
        (c_ent, cb_ent, c_level, 496usize)
    } else {
        // Unicode v23 (512-byte page):
        // entries: 0..488, cEnt: u8 @ 488, cEntMax: u8 @ 489, cbEnt: u8 @ 490, cLevel: u8 @ 491
        let c_ent = buf[488] as usize;
        let cb_ent = buf[490] as usize;
        let c_level = buf[491];
        (c_ent, cb_ent, c_level, 488usize)
    };

    if c_ent
        .checked_mul(cb_ent)
        .is_none_or(|total| total > entry_area_len)
    {
        return Err(PstError::Corrupted("BTPAGE cEnt * cbEnt exceeds page area"));
    }

    Ok((buf, c_ent, cb_ent, c_level))
}

/// Loads the entire BBT into an in-memory `BTreeMap<u64, BbtEntry>` (keyed by normalized BID).
pub fn load_bbt<R: RimRead + ?Sized>(
    io: &mut R,
    root_bref: Bref,
    format: PstFormat,
) -> PstResult<BTreeMap<u64, BbtEntry>> {
    let mut map = BTreeMap::new();
    if root_bref.ib == 0 {
        return Ok(map);
    }
    load_bbt_recursive(io, root_bref, format, &mut map, 0)?;
    Ok(map)
}

fn load_bbt_recursive<R: RimRead + ?Sized>(
    io: &mut R,
    bref: Bref,
    format: PstFormat,
    out: &mut BTreeMap<u64, BbtEntry>,
    depth: u8,
) -> PstResult<()> {
    if depth > 16 {
        return Err(PstError::Corrupted("BBT depth exceeded limit"));
    }
    let (buf, c_ent, cb_ent, c_level) = read_btpage(io, bref, PTYPE_BBT, format)?;
    if c_level == 0 {
        let min_cb = if format.is_ansi() { 12 } else { BBTENTRY_SIZE };
        if cb_ent < min_cb {
            return Err(PstError::Corrupted("invalid BBT leaf cbEnt"));
        }
        for i in 0..c_ent {
            let off = i * cb_ent;
            let (entry_bref, cb, c_ref) = if format.is_ansi() {
                let bid = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as u64;
                let ib = u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()) as u64;
                let cb = u16::from_le_bytes(buf[off + 8..off + 10].try_into().unwrap());
                let c_ref = u16::from_le_bytes(buf[off + 10..off + 12].try_into().unwrap());
                (Bref::new(bid, ib), cb, c_ref)
            } else {
                let entry_bref = Bref::from_bytes(&buf[off..off + 16]);
                let cb = u16::from_le_bytes(buf[off + 16..off + 18].try_into().unwrap());
                let c_ref = u16::from_le_bytes(buf[off + 18..off + 20].try_into().unwrap());
                (entry_bref, cb, c_ref)
            };
            let key = entry_bref.bid & !1;
            out.insert(
                key,
                BbtEntry {
                    bref: entry_bref,
                    cb,
                    c_ref,
                },
            );
        }
    } else {
        let min_cb = if format.is_ansi() { 12 } else { BTENTRY_SIZE };
        if cb_ent < min_cb {
            return Err(PstError::Corrupted("invalid BBT intermediate cbEnt"));
        }
        for i in 0..c_ent {
            let off = i * cb_ent;
            let child_bref = if format.is_ansi() {
                Bref::new(
                    u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()) as u64,
                    u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()) as u64,
                )
            } else {
                Bref::from_bytes(&buf[off + 8..off + 24])
            };
            load_bbt_recursive(io, child_bref, format, out, depth + 1)?;
        }
    }
    Ok(())
}

/// Loads the entire NBT into an in-memory `BTreeMap<u32, NbtEntry>` (keyed by NID).
pub fn load_nbt<R: RimRead + ?Sized>(
    io: &mut R,
    root_bref: Bref,
    format: PstFormat,
) -> PstResult<BTreeMap<u32, NbtEntry>> {
    let mut map = BTreeMap::new();
    if root_bref.ib == 0 {
        return Ok(map);
    }
    load_nbt_recursive(io, root_bref, format, &mut map, 0)?;
    Ok(map)
}

fn load_nbt_recursive<R: RimRead + ?Sized>(
    io: &mut R,
    bref: Bref,
    format: PstFormat,
    out: &mut BTreeMap<u32, NbtEntry>,
    depth: u8,
) -> PstResult<()> {
    if depth > 16 {
        return Err(PstError::Corrupted("NBT depth exceeded limit"));
    }
    let (buf, c_ent, cb_ent, c_level) = read_btpage(io, bref, PTYPE_NBT, format)?;
    if c_level == 0 {
        let min_cb = if format.is_ansi() { 16 } else { NBTENTRY_SIZE };
        if cb_ent < min_cb {
            return Err(PstError::Corrupted("invalid NBT leaf cbEnt"));
        }
        for i in 0..c_ent {
            let off = i * cb_ent;
            let (nid, bid_data, bid_sub, nid_parent) = if format.is_ansi() {
                (
                    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()),
                    u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()) as u64,
                    u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()) as u64,
                    u32::from_le_bytes(buf[off + 12..off + 16].try_into().unwrap()),
                )
            } else {
                (
                    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap()) as u32,
                    u64::from_le_bytes(buf[off + 8..off + 16].try_into().unwrap()),
                    u64::from_le_bytes(buf[off + 16..off + 24].try_into().unwrap()),
                    u32::from_le_bytes(buf[off + 24..off + 28].try_into().unwrap()),
                )
            };
            out.insert(
                nid,
                NbtEntry {
                    nid,
                    bid_data,
                    bid_sub,
                    nid_parent,
                },
            );
        }
    } else {
        let min_cb = if format.is_ansi() { 12 } else { BTENTRY_SIZE };
        if cb_ent < min_cb {
            return Err(PstError::Corrupted("invalid NBT intermediate cbEnt"));
        }
        for i in 0..c_ent {
            let off = i * cb_ent;
            let child_bref = if format.is_ansi() {
                Bref::new(
                    u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()) as u64,
                    u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()) as u64,
                )
            } else {
                Bref::from_bytes(&buf[off + 8..off + 24])
            };
            load_nbt_recursive(io, child_bref, format, out, depth + 1)?;
        }
    }
    Ok(())
}

/// Serializes a single 512-byte v23 BTPAGE and writes it to `io` at `bref.ib`.
#[allow(clippy::too_many_arguments)]
fn write_btpage_v23<IO: RimIO + ?Sized>(
    io: &mut IO,
    bref: Bref,
    ptype: u8,
    entries_raw: &[u8],
    c_ent: u8,
    c_ent_max: u8,
    cb_ent: u8,
    c_level: u8,
) -> PstResult<()> {
    let mut page = [0u8; BTPAGE_SIZE_V23];
    page[..entries_raw.len()].copy_from_slice(entries_raw);
    page[488] = c_ent;
    page[489] = c_ent_max;
    page[490] = cb_ent;
    page[491] = c_level;
    // 492..496 = dwPadding (0)

    // PAGETRAILER at 496..512
    page[496] = ptype;
    page[497] = ptype;
    let w_sig = compute_sig(bref.ib, bref.bid);
    page[498..500].copy_from_slice(&w_sig.to_le_bytes());
    let crc = compute_crc(&page[..496]);
    page[500..504].copy_from_slice(&crc.to_le_bytes());
    page[504..512].copy_from_slice(&bref.bid.to_le_bytes());

    io.write_at(bref.ib, &page)?;
    Ok(())
}

/// Writes an entire sorted BBT as a balanced multi-level B-Tree (v23 512-byte pages).
/// Returns the new root `Bref`.
pub fn write_bbt<IO: RimIO + ?Sized>(
    io: &mut IO,
    header: &mut PstHeader,
    amap: &mut AMapManager,
    bbt: &BTreeMap<u64, BbtEntry>,
) -> PstResult<Bref> {
    const LEAF_MAX: usize = BTPAGE_ENTRIES_BYTES_V23 / BBTENTRY_SIZE; // 20
    let items: Vec<&BbtEntry> = bbt.values().collect();

    if items.is_empty() {
        let ib = amap.alloc_page()?;
        let bid = header.alloc_page_bid();
        let bref = Bref::new(bid, ib);
        write_btpage_v23(
            io,
            bref,
            PTYPE_BBT,
            &[],
            0,
            LEAF_MAX as u8,
            BBTENTRY_SIZE as u8,
            0,
        )?;
        return Ok(bref);
    }

    let mut level_nodes: Vec<BtEntry> = Vec::new();
    for chunk in items.chunks(LEAF_MAX) {
        let mut raw = Vec::with_capacity(chunk.len() * BBTENTRY_SIZE);
        for e in chunk {
            let mut slot = [0u8; BBTENTRY_SIZE];
            e.bref.write_to(&mut slot[0..16]);
            slot[16..18].copy_from_slice(&e.cb.to_le_bytes());
            slot[18..20].copy_from_slice(&e.c_ref.to_le_bytes());
            // 20..24 = dwPadding (0)
            raw.extend_from_slice(&slot);
        }
        let ib = amap.alloc_page()?;
        let bid = header.alloc_page_bid();
        let bref = Bref::new(bid, ib);
        write_btpage_v23(
            io,
            bref,
            PTYPE_BBT,
            &raw,
            chunk.len() as u8,
            LEAF_MAX as u8,
            BBTENTRY_SIZE as u8,
            0,
        )?;
        level_nodes.push(BtEntry {
            bt_key: chunk[0].bref.bid & !1,
            bref,
        });
    }

    build_intermediate_levels(io, header, amap, PTYPE_BBT, level_nodes)
}

/// Writes an entire sorted NBT as a balanced multi-level B-Tree (v23 512-byte pages).
/// Returns the new root `Bref`.
pub fn write_nbt<IO: RimIO + ?Sized>(
    io: &mut IO,
    header: &mut PstHeader,
    amap: &mut AMapManager,
    nbt: &BTreeMap<u32, NbtEntry>,
) -> PstResult<Bref> {
    const LEAF_MAX: usize = BTPAGE_ENTRIES_BYTES_V23 / NBTENTRY_SIZE; // 15
    let items: Vec<&NbtEntry> = nbt.values().collect();

    if items.is_empty() {
        let ib = amap.alloc_page()?;
        let bid = header.alloc_page_bid();
        let bref = Bref::new(bid, ib);
        write_btpage_v23(
            io,
            bref,
            PTYPE_NBT,
            &[],
            0,
            LEAF_MAX as u8,
            NBTENTRY_SIZE as u8,
            0,
        )?;
        return Ok(bref);
    }

    let mut level_nodes: Vec<BtEntry> = Vec::new();
    for chunk in items.chunks(LEAF_MAX) {
        let mut raw = Vec::with_capacity(chunk.len() * NBTENTRY_SIZE);
        for e in chunk {
            let mut slot = [0u8; NBTENTRY_SIZE];
            slot[0..8].copy_from_slice(&(e.nid as u64).to_le_bytes());
            slot[8..16].copy_from_slice(&e.bid_data.to_le_bytes());
            slot[16..24].copy_from_slice(&e.bid_sub.to_le_bytes());
            slot[24..28].copy_from_slice(&e.nid_parent.to_le_bytes());
            // 28..32 = dwPadding (0)
            raw.extend_from_slice(&slot);
        }
        let ib = amap.alloc_page()?;
        let bid = header.alloc_page_bid();
        let bref = Bref::new(bid, ib);
        write_btpage_v23(
            io,
            bref,
            PTYPE_NBT,
            &raw,
            chunk.len() as u8,
            LEAF_MAX as u8,
            NBTENTRY_SIZE as u8,
            0,
        )?;
        level_nodes.push(BtEntry {
            bt_key: chunk[0].nid as u64,
            bref,
        });
    }

    build_intermediate_levels(io, header, amap, PTYPE_NBT, level_nodes)
}

fn build_intermediate_levels<IO: RimIO + ?Sized>(
    io: &mut IO,
    header: &mut PstHeader,
    amap: &mut AMapManager,
    ptype: u8,
    mut level_nodes: Vec<BtEntry>,
) -> PstResult<Bref> {
    const INT_MAX: usize = BTPAGE_ENTRIES_BYTES_V23 / BTENTRY_SIZE; // 20
    let mut c_level = 1u8;

    while level_nodes.len() > 1 {
        let mut next_level = Vec::new();
        for chunk in level_nodes.chunks(INT_MAX) {
            let mut raw = Vec::with_capacity(chunk.len() * BTENTRY_SIZE);
            for e in chunk {
                let mut slot = [0u8; BTENTRY_SIZE];
                slot[0..8].copy_from_slice(&e.bt_key.to_le_bytes());
                e.bref.write_to(&mut slot[8..24]);
                raw.extend_from_slice(&slot);
            }
            let ib = amap.alloc_page()?;
            let bid = header.alloc_page_bid();
            let bref = Bref::new(bid, ib);
            write_btpage_v23(
                io,
                bref,
                ptype,
                &raw,
                chunk.len() as u8,
                INT_MAX as u8,
                BTENTRY_SIZE as u8,
                c_level,
            )?;
            next_level.push(BtEntry {
                bt_key: chunk[0].bt_key,
                bref,
            });
        }
        level_nodes = next_level;
        c_level += 1;
    }

    Ok(level_nodes[0].bref)
}

/// Collects all page offsets (`ib`) currently occupied by a B-Tree (used for freeing old CoW pages on append/flush).
pub fn collect_btree_page_offsets<R: RimRead + ?Sized>(
    io: &mut R,
    root_bref: Bref,
    expected_ptype: u8,
    format: PstFormat,
) -> PstResult<Vec<u64>> {
    let mut offsets = Vec::new();
    if root_bref.ib == 0 {
        return Ok(offsets);
    }
    collect_recursive(io, root_bref, expected_ptype, format, &mut offsets, 0)?;
    Ok(offsets)
}

fn collect_recursive<R: RimRead + ?Sized>(
    io: &mut R,
    bref: Bref,
    expected_ptype: u8,
    format: PstFormat,
    out: &mut Vec<u64>,
    depth: u8,
) -> PstResult<()> {
    if depth > 16 {
        return Err(PstError::Corrupted("B-Tree depth exceeded limit"));
    }
    out.push(bref.ib);
    let (buf, c_ent, cb_ent, c_level) = read_btpage(io, bref, expected_ptype, format)?;
    if c_level > 0 {
        for i in 0..c_ent {
            let off = i * cb_ent;
            let child_bref = Bref::from_bytes(&buf[off + 8..off + 24]);
            collect_recursive(io, child_bref, expected_ptype, format, out, depth + 1)?;
        }
    }
    Ok(())
}
