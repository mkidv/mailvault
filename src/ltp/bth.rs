// SPDX-License-Identifier: MIT

//! `[MS-PST] §2.3.2` B-Tree-on-Heap (BTH) reader and writer.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::error::{PstError, PstResult};
use crate::ltp::hn::{CLIENT_SIG_BTH, HN_MAX_ALLOC_SIZE, HeapOnNode, HnBuilder, is_hid};

/// Parsed `BTHHEADER` (8 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BthHeader {
    pub cb_key: u8,
    pub cb_ent: u8,
    pub b_idx_levels: u8,
    pub hid_root: u32,
}

impl BthHeader {
    pub fn parse(data: &[u8]) -> PstResult<Self> {
        if data.len() < 8 {
            return Err(PstError::Corrupted("BTHHEADER too short"));
        }
        if data[0] != CLIENT_SIG_BTH {
            return Err(PstError::Corrupted(
                "invalid BTHHEADER bType (expected 0xB5)",
            ));
        }
        Ok(Self {
            cb_key: data[1],
            cb_ent: data[2],
            b_idx_levels: data[3],
            hid_root: u32::from_le_bytes(data[4..8].try_into().unwrap()),
        })
    }

    pub fn to_bytes(&self) -> [u8; 8] {
        let mut buf = [0u8; 8];
        buf[0] = CLIENT_SIG_BTH;
        buf[1] = self.cb_key;
        buf[2] = self.cb_ent;
        buf[3] = self.b_idx_levels;
        buf[4..8].copy_from_slice(&self.hid_root.to_le_bytes());
        buf
    }
}

/// Maximum BTH tree depth and visited nodes allowed when reading untrusted files.
const MAX_BTH_LEVELS: u8 = 16;
const MAX_BTH_VISITED_NODES: usize = 65_536;

/// Reads all `(key, value)` entries from a BTH rooted at `bth_header_hid` inside `hn`.
pub fn read_bth(hn: &HeapOnNode, bth_header_hid: u32) -> PstResult<Vec<(Vec<u8>, Vec<u8>)>> {
    let hdr_bytes = hn.get(bth_header_hid)?;
    let hdr = BthHeader::parse(hdr_bytes)?;
    if hdr.b_idx_levels > MAX_BTH_LEVELS {
        return Err(PstError::Corrupted("BTH depth exceeds maximum limit"));
    }
    let mut out = Vec::new();
    if hdr.hid_root == 0 {
        return Ok(out);
    }
    let mut visited = 0usize;
    read_bth_level(
        hn,
        &hdr,
        hdr.hid_root,
        hdr.b_idx_levels,
        &mut visited,
        &mut out,
    )?;
    Ok(out)
}

fn read_bth_level(
    hn: &HeapOnNode,
    hdr: &BthHeader,
    hid: u32,
    level: u8,
    visited: &mut usize,
    out: &mut Vec<(Vec<u8>, Vec<u8>)>,
) -> PstResult<()> {
    *visited += 1;
    if *visited > MAX_BTH_VISITED_NODES {
        return Err(PstError::Corrupted(
            "BTH node visit limit exceeded (cycle?)",
        ));
    }
    if !is_hid(hid) {
        return Err(PstError::Corrupted("BTH node HID is invalid"));
    }
    let raw = hn.get(hid)?;
    let cb_key = hdr.cb_key as usize;
    if level == 0 {
        let cb_ent = hdr.cb_ent as usize;
        let rec_size = cb_key + cb_ent;
        if rec_size == 0 || !raw.len().is_multiple_of(rec_size) {
            return Err(PstError::Corrupted("BTH leaf record size mismatch"));
        }
        for chunk in raw.chunks_exact(rec_size) {
            out.push((chunk[..cb_key].to_vec(), chunk[cb_key..].to_vec()));
        }
    } else {
        let rec_size = cb_key + 4;
        if rec_size == 0 || !raw.len().is_multiple_of(rec_size) {
            return Err(PstError::Corrupted("BTH intermediate record size mismatch"));
        }
        for chunk in raw.chunks_exact(rec_size) {
            let child_hid = u32::from_le_bytes(chunk[cb_key..cb_key + 4].try_into().unwrap());
            if child_hid != 0 {
                read_bth_level(hn, hdr, child_hid, level - 1, visited, out)?;
            }
        }
    }
    Ok(())
}

/// Writes a sorted set of `(key, value)` entries into `hn` as a BTH and returns the `BTHHEADER` HID.
///
/// Entries MUST have `key.len() == cb_key` and `val.len() == cb_ent`.
/// Entries are sorted in ascending little-endian key order (matching `[MS-PST]`).
pub fn write_bth(
    hn: &mut HnBuilder,
    cb_key: u8,
    cb_ent: u8,
    entries: &[(Vec<u8>, Vec<u8>)],
) -> PstResult<u32> {
    // Reserve BTHHEADER first so it always lives in block 0 (HID 0x20 when root).
    let hdr_hid = hn.alloc(&[0u8; 8])?;

    if entries.is_empty() {
        let hdr = BthHeader {
            cb_key,
            cb_ent,
            b_idx_levels: 0,
            hid_root: 0,
        };
        hn.update(hdr_hid, &hdr.to_bytes())?;
        return Ok(hdr_hid);
    }

    let klen = cb_key as usize;
    let vlen = cb_ent as usize;
    let leaf_rec = klen + vlen;
    let max_per_leaf = (HN_MAX_ALLOC_SIZE / leaf_rec).max(1);

    let mut level_nodes: Vec<(Vec<u8>, u32)> = Vec::new();
    for chunk in entries.chunks(max_per_leaf) {
        let mut buf = Vec::with_capacity(chunk.len() * leaf_rec);
        for (k, v) in chunk {
            if k.len() != klen || v.len() != vlen {
                return Err(PstError::InvalidOperation("BTH key/value length mismatch"));
            }
            buf.extend_from_slice(k);
            buf.extend_from_slice(v);
        }
        let hid = hn.alloc(&buf)?;
        level_nodes.push((chunk[0].0.clone(), hid));
    }

    let int_rec = klen + 4;
    let max_per_int = (HN_MAX_ALLOC_SIZE / int_rec).max(1);
    let mut b_idx_levels = 0u8;

    while level_nodes.len() > 1 {
        let mut next_level = Vec::new();
        for chunk in level_nodes.chunks(max_per_int) {
            let mut buf = Vec::with_capacity(chunk.len() * int_rec);
            for (k, child_hid) in chunk {
                buf.extend_from_slice(k);
                buf.extend_from_slice(&child_hid.to_le_bytes());
            }
            let hid = hn.alloc(&buf)?;
            next_level.push((chunk[0].0.clone(), hid));
        }
        level_nodes = next_level;
        b_idx_levels += 1;
    }

    let hdr = BthHeader {
        cb_key,
        cb_ent,
        b_idx_levels,
        hid_root: level_nodes[0].1,
    };
    hn.update(hdr_hid, &hdr.to_bytes())?;
    Ok(hdr_hid)
}

/// Convenience helper: writes a `BTreeMap<u16, [u8; 6]>` (Property Context BTH) into `hn`.
pub fn write_pc_bth(hn: &mut HnBuilder, map: &BTreeMap<u16, [u8; 6]>) -> PstResult<u32> {
    let entries: Vec<(Vec<u8>, Vec<u8>)> = map
        .iter()
        .map(|(&k, &v)| (k.to_le_bytes().to_vec(), v.to_vec()))
        .collect();
    write_bth(hn, 2, 6, &entries)
}

/// Convenience helper: writes a `BTreeMap<u32, u32>` (TC RowIndex BTH) into `hn`.
pub fn write_row_index_bth(hn: &mut HnBuilder, map: &BTreeMap<u32, u32>) -> PstResult<u32> {
    let entries: Vec<(Vec<u8>, Vec<u8>)> = map
        .iter()
        .map(|(&k, &v)| (k.to_le_bytes().to_vec(), v.to_le_bytes().to_vec()))
        .collect();
    write_bth(hn, 4, 4, &entries)
}
