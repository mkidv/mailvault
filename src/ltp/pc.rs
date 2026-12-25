// SPDX-License-Identifier: MIT

//! `[MS-PST] §2.3.3` Property Context (PC) reader and writer.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::error::{PstError, PstResult};
use crate::ltp::bth::{read_bth, write_pc_bth};
use crate::ltp::hn::{CLIENT_SIG_PC, HN_MAX_ALLOC_SIZE, HeapOnNode, HnBuilder, is_hid};
use crate::ndb::{NdbReader, NdbStore, SlEntry};
use rimio::{RimIO, RimRead};

/// MAPI Property Types (`[MS-OXCDATA] §2.11.1`).
pub const PT_SHORT: u16 = 0x0002;
pub const PT_LONG: u16 = 0x0003;
pub const PT_FLOAT: u16 = 0x0004;
pub const PT_DOUBLE: u16 = 0x0005;
pub const PT_CURRENCY: u16 = 0x0006;
pub const PT_APPTIME: u16 = 0x0007;
pub const PT_ERROR: u16 = 0x000A;
pub const PT_BOOLEAN: u16 = 0x000B;
pub const PT_OBJECT: u16 = 0x000D;
pub const PT_I8: u16 = 0x0014;
pub const PT_STRING8: u16 = 0x001E;
pub const PT_UNICODE: u16 = 0x001F;
pub const PT_SYSTIME: u16 = 0x0040;
pub const PT_CLSID: u16 = 0x0048;
pub const PT_BINARY: u16 = 0x0102;
pub const PT_MV_LONG: u16 = 0x1003;
pub const PT_MV_STRING8: u16 = 0x101E;
pub const PT_MV_UNICODE: u16 = 0x101F;
pub const PT_MV_BINARY: u16 = 0x1102;

/// Returns `true` if `prop_type` is stored inline in the 4-byte `dwValueHnid` field of a PC entry.
#[inline]
pub const fn is_inline_pc_type(prop_type: u16) -> bool {
    matches!(
        prop_type,
        PT_SHORT | PT_LONG | PT_FLOAT | PT_ERROR | PT_BOOLEAN
    )
}

/// Returns the fixed byte size of `prop_type` in a TC row or inline value, or `None` if variable-length.
#[inline]
pub const fn fixed_prop_size(prop_type: u16) -> Option<usize> {
    match prop_type {
        PT_BOOLEAN => Some(1),
        PT_SHORT => Some(2),
        PT_LONG | PT_FLOAT | PT_ERROR => Some(4),
        PT_DOUBLE | PT_CURRENCY | PT_APPTIME | PT_I8 | PT_SYSTIME => Some(8),
        PT_CLSID => Some(16),
        _ => None,
    }
}

/// Raw property value stored in a Property Context (`prop_type`, raw bytes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawProp {
    pub prop_type: u16,
    pub data: Vec<u8>,
}

impl RawProp {
    #[inline]
    pub fn new(prop_type: u16, data: Vec<u8>) -> Self {
        Self { prop_type, data }
    }
}

/// Decoded Property Context mapping `prop_id (u16) -> RawProp`.
#[derive(Debug, Clone, Default)]
pub struct PropertyContext {
    pub props: BTreeMap<u16, RawProp>,
}

impl PropertyContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, prop_id: u16, prop_type: u16, data: Vec<u8>) {
        self.props.insert(prop_id, RawProp { prop_type, data });
    }

    pub fn get(&self, prop_id: u16) -> Option<&RawProp> {
        self.props.get(&prop_id)
    }

    pub fn get_u32(&self, prop_id: u16) -> Option<u32> {
        let p = self.props.get(&prop_id)?;
        if p.data.len() >= 4 {
            Some(u32::from_le_bytes(p.data[0..4].try_into().unwrap()))
        } else {
            None
        }
    }

    pub fn get_i32(&self, prop_id: u16) -> Option<i32> {
        self.get_u32(prop_id).map(|v| v as i32)
    }

    pub fn get_u64(&self, prop_id: u16) -> Option<u64> {
        let p = self.props.get(&prop_id)?;
        if p.data.len() >= 8 {
            Some(u64::from_le_bytes(p.data[0..8].try_into().unwrap()))
        } else {
            None
        }
    }

    pub fn get_bool(&self, prop_id: u16) -> Option<bool> {
        let p = self.props.get(&prop_id)?;
        p.data.first().map(|&b| b != 0)
    }

    pub fn get_string(&self, prop_id: u16) -> Option<alloc::string::String> {
        let p = self.props.get(&prop_id)?;
        decode_prop_string(p.prop_type, &p.data)
    }

    pub fn get_binary(&self, prop_id: u16) -> Option<&[u8]> {
        self.props.get(&prop_id).map(|p| p.data.as_slice())
    }

    pub fn get_mv_string(&self, prop_id: u16) -> Option<Vec<alloc::string::String>> {
        let p = self.props.get(&prop_id)?;
        match p.prop_type {
            PT_MV_UNICODE => Some(decode_mv_unicode(&p.data)),
            PT_MV_STRING8 => Some(decode_mv_string8(&p.data)),
            _ => None,
        }
    }

    pub fn set_mv_string(&mut self, prop_id: u16, values: &[alloc::string::String]) {
        self.set(prop_id, PT_MV_UNICODE, encode_mv_unicode(values));
    }

    /// Reads a Property Context from an `NdbReader` given the node's `(bid_data, bid_sub)`.
    pub fn read_from_reader<R: RimRead>(
        ndb: &mut NdbReader<R>,
        bid_data: u64,
        bid_sub: u64,
    ) -> PstResult<Self> {
        let (pc, _) = Self::read_from_reader_deferring(ndb, bid_data, bid_sub, None)?;
        Ok(pc)
    }

    /// Reads a Property Context from an `NdbReader`, optionally deferring a subnode-backed
    /// binary property (`defer_prop_id`) so callers can stream it via `NdbReader::open_data_stream`
    /// without loading multi-megabyte payloads into RAM.
    pub fn read_from_reader_deferring<R: RimRead>(
        ndb: &mut NdbReader<R>,
        bid_data: u64,
        bid_sub: u64,
        defer_prop_id: Option<u16>,
    ) -> PstResult<(Self, Option<u64>)> {
        let format = ndb.format;
        let blocks = ndb.read_data_blocks(bid_data)?;
        let subnodes = ndb.read_subnodes(bid_sub)?;
        Self::parse_with_subnodes(blocks, format, &subnodes, defer_prop_id, |bid| {
            ndb.read_data_tree(bid)
        })
    }

    /// Reads a Property Context from an `NdbStore` given the node's `(bid_data, bid_sub)`.
    pub fn read_from_store<IO: RimIO + ?Sized>(
        ndb: &mut NdbStore<'_, IO>,
        bid_data: u64,
        bid_sub: u64,
    ) -> PstResult<Self> {
        let blocks = ndb.read_data_blocks(bid_data)?;
        let subnodes = ndb.read_subnodes(bid_sub)?;
        let (pc, _) = Self::parse_with_subnodes(
            blocks,
            crate::ndb::PstFormat::Unicode23,
            &subnodes,
            None,
            |bid| ndb.read_data_tree(bid),
        )?;
        Ok(pc)
    }

    fn parse_with_subnodes<F>(
        blocks: Vec<Vec<u8>>,
        format: crate::ndb::PstFormat,
        subnodes: &BTreeMap<u32, SlEntry>,
        defer_prop_id: Option<u16>,
        mut read_block_tree: F,
    ) -> PstResult<(Self, Option<u64>)>
    where
        F: FnMut(u64) -> PstResult<Vec<u8>>,
    {
        let hn = HeapOnNode::parse_for(blocks, format)?;
        if hn.client_sig != CLIENT_SIG_PC {
            return Err(PstError::Corrupted("expected PC clientSig 0xBC"));
        }
        let entries = read_bth(&hn, hn.hid_user_root)?;
        let mut pc = PropertyContext::new();
        let mut deferred_bid = None;

        for (k, v) in entries {
            if k.len() != 2 || v.len() != 6 {
                return Err(PstError::Corrupted("invalid PC BTH entry size"));
            }
            let prop_id = u16::from_le_bytes(k[0..2].try_into().unwrap());
            let prop_type = u16::from_le_bytes(v[0..2].try_into().unwrap());
            let dw_value_hnid = u32::from_le_bytes(v[2..6].try_into().unwrap());

            if defer_prop_id == Some(prop_id)
                && !is_inline_pc_type(prop_type)
                && dw_value_hnid != 0
                && !is_hid(dw_value_hnid)
                && let Some(sl) = subnodes.get(&dw_value_hnid)
            {
                deferred_bid = Some(sl.bid_data);
                continue;
            }

            let data = if is_inline_pc_type(prop_type) {
                match prop_type {
                    PT_BOOLEAN => alloc::vec![(dw_value_hnid & 0xFF) as u8],
                    PT_SHORT => (dw_value_hnid as u16).to_le_bytes().to_vec(),
                    _ => dw_value_hnid.to_le_bytes().to_vec(),
                }
            } else if dw_value_hnid == 0 {
                Vec::new()
            } else if is_hid(dw_value_hnid) {
                hn.get(dw_value_hnid)?.to_vec()
            } else if let Some(sl) = subnodes.get(&dw_value_hnid) {
                read_block_tree(sl.bid_data)?
            } else {
                // Tolerate missing optional subnode (some real-world PSTs have dangling zeroed refs)
                Vec::new()
            };

            pc.props.insert(prop_id, RawProp { prop_type, data });
        }

        Ok((pc, deferred_bid))
    }

    /// Serializes this Property Context into HN blocks and merges any overflow subnodes into `subnodes`.
    /// Returns the HN data blocks ready for `NdbStore::write_data_blocks`.
    pub fn write_to_store<IO: RimIO + ?Sized>(
        &self,
        ndb: &mut NdbStore<'_, IO>,
        subnodes: &mut BTreeMap<u32, SlEntry>,
    ) -> PstResult<Vec<Vec<u8>>> {
        self.write_to_store_with_external_props(ndb, subnodes, &[])
    }

    /// Serializes this Property Context into HN blocks, attaching pre-written subnode-backed
    /// properties (`(prop_id, prop_type, bid_data)`) without buffering their bytes in RAM.
    pub fn write_to_store_with_external_props<IO: RimIO + ?Sized>(
        &self,
        ndb: &mut NdbStore<'_, IO>,
        subnodes: &mut BTreeMap<u32, SlEntry>,
        external_props: &[(u16, u16, u64)],
    ) -> PstResult<Vec<Vec<u8>>> {
        let mut hn = HnBuilder::new(CLIENT_SIG_PC);
        let mut bth_map: BTreeMap<u16, [u8; 6]> = BTreeMap::new();

        for &(prop_id, prop_type, bid_data) in external_props {
            let sub_nid = ndb.alloc_nid(0x1F);
            subnodes.insert(
                sub_nid,
                SlEntry {
                    nid: sub_nid,
                    bid_data,
                    bid_sub: 0,
                },
            );
            let mut val_bytes = [0u8; 6];
            val_bytes[0..2].copy_from_slice(&prop_type.to_le_bytes());
            val_bytes[2..6].copy_from_slice(&sub_nid.to_le_bytes());
            bth_map.insert(prop_id, val_bytes);
        }

        for (&prop_id, raw) in &self.props {
            let mut val_bytes = [0u8; 6];
            val_bytes[0..2].copy_from_slice(&raw.prop_type.to_le_bytes());

            let dw_value_hnid: u32 = if is_inline_pc_type(raw.prop_type) {
                match raw.prop_type {
                    PT_BOOLEAN => raw.data.first().copied().unwrap_or(0) as u32,
                    PT_SHORT => {
                        if raw.data.len() >= 2 {
                            u16::from_le_bytes(raw.data[0..2].try_into().unwrap()) as u32
                        } else {
                            0
                        }
                    }
                    _ => {
                        if raw.data.len() >= 4 {
                            u32::from_le_bytes(raw.data[0..4].try_into().unwrap())
                        } else {
                            0
                        }
                    }
                }
            } else if raw.data.is_empty() {
                0
            } else if raw.data.len() <= HN_MAX_ALLOC_SIZE {
                hn.alloc(&raw.data)?
            } else {
                // Store large property (> 3580 bytes) in a subnode with NID_TYPE_LTP (0x1F)
                let sub_nid = ndb.alloc_nid(0x1F);
                let bid_data = ndb.write_data_tree(&raw.data)?;
                subnodes.insert(
                    sub_nid,
                    SlEntry {
                        nid: sub_nid,
                        bid_data,
                        bid_sub: 0,
                    },
                );
                sub_nid
            };

            val_bytes[2..6].copy_from_slice(&dw_value_hnid.to_le_bytes());
            bth_map.insert(prop_id, val_bytes);
        }

        let bth_hid = write_pc_bth(&mut hn, &bth_map)?;
        hn.set_user_root(bth_hid);
        Ok(hn.finish())
    }
}

/// Decodes a `PT_UNICODE` (UTF-16LE) or `PT_STRING8` (Windows-1252/UTF-8) property payload into a Rust `String`.
pub fn decode_prop_string(prop_type: u16, data: &[u8]) -> Option<alloc::string::String> {
    match prop_type {
        PT_UNICODE => {
            let mut u16s = Vec::with_capacity(data.len() / 2);
            for chunk in data.chunks_exact(2) {
                let code = u16::from_le_bytes([chunk[0], chunk[1]]);
                u16s.push(code);
            }
            while u16s.last() == Some(&0) {
                u16s.pop();
            }
            Some(alloc::string::String::from_utf16_lossy(&u16s))
        }
        PT_STRING8 => {
            let trimmed = match data.iter().position(|&b| b == 0) {
                Some(pos) => &data[..pos],
                None => data,
            };
            match core::str::from_utf8(trimmed) {
                Ok(s) => Some(alloc::string::String::from(s)),
                Err(_) => {
                    // Fallback: ISO-8859-1 / Windows-1252 byte-to-char mapping
                    Some(trimmed.iter().map(|&b| b as char).collect())
                }
            }
        }
        _ => None,
    }
}

/// Encodes a Rust `&str` into UTF-16LE bytes (without NUL terminator, per `[MS-PST]` Unicode convention).
pub fn encode_utf16le(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Decodes a `[MS-PST] §2.3.3.4.2` `PT_MV_UNICODE` payload into a `Vec<String>`.
pub fn decode_mv_unicode(data: &[u8]) -> Vec<alloc::string::String> {
    if data.len() < 4 {
        return Vec::new();
    }
    let count = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let Some(header_bytes) = count.checked_mul(4).and_then(|n| n.checked_add(4)) else {
        return Vec::new();
    };
    if data.len() < header_bytes {
        return Vec::new();
    }
    let mut offsets = Vec::with_capacity(count);
    for i in 0..count {
        let off = 4 + i * 4;
        offsets.push(u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize);
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let start = offsets[i];
        let end = if i + 1 < count {
            offsets[i + 1]
        } else {
            data.len()
        };
        if start <= end
            && end <= data.len()
            && let Some(s) = decode_prop_string(PT_UNICODE, &data[start..end])
        {
            out.push(s);
        }
    }
    out
}

/// Decodes a `[MS-PST] §2.3.3.4.2` `PT_MV_STRING8` payload into a `Vec<String>`.
pub fn decode_mv_string8(data: &[u8]) -> Vec<alloc::string::String> {
    if data.len() < 4 {
        return Vec::new();
    }
    let count = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let Some(header_bytes) = count.checked_mul(4).and_then(|n| n.checked_add(4)) else {
        return Vec::new();
    };
    if data.len() < header_bytes {
        return Vec::new();
    }
    let mut offsets = Vec::with_capacity(count);
    for i in 0..count {
        let off = 4 + i * 4;
        offsets.push(u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize);
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let start = offsets[i];
        let end = if i + 1 < count {
            offsets[i + 1]
        } else {
            data.len()
        };
        if start <= end
            && end <= data.len()
            && let Some(s) = decode_prop_string(PT_STRING8, &data[start..end])
        {
            out.push(s);
        }
    }
    out
}

/// Encodes a slice of strings into a `[MS-PST] §2.3.3.4.2` `PT_MV_UNICODE` buffer.
pub fn encode_mv_unicode(values: &[alloc::string::String]) -> Vec<u8> {
    let count = values.len();
    let encoded: Vec<Vec<u8>> = values.iter().map(|s| encode_utf16le(s)).collect();
    let header_len = 4 + count * 4;
    let total_len: usize = header_len + encoded.iter().map(|v| v.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&(count as u32).to_le_bytes());
    let mut cursor = header_len as u32;
    for v in &encoded {
        out.extend_from_slice(&cursor.to_le_bytes());
        cursor += v.len() as u32;
    }
    for v in &encoded {
        out.extend_from_slice(v);
    }
    out
}

/// Decodes a `PT_MV_LONG` payload into a `Vec<u32>`.
pub fn decode_mv_u32(data: &[u8]) -> Vec<u32> {
    data.chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}

/// Encodes a slice of `u32` into a `PT_MV_LONG` buffer.
pub fn encode_mv_u32(values: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 4);
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}
