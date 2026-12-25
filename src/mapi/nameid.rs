// SPDX-License-Identifier: MIT

//! `[MS-PST]` §2.4.7 Named Property Lookup Map (`NID_NAME_TO_ID_MAP`, `0x0061`)
//! parser, serializer, merger, and message property ID remapper.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::crc::compute_crc;
use crate::ltp::{
    PT_BINARY, PT_LONG, PT_UNICODE, PropertyContext, decode_prop_string, encode_utf16le,
};
use crate::mapi::props::*;
use crate::mapi::types::MapiMessage;

/// Property set GUID selector in a `[MS-PST]` `NAMEID` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NamedPropGuid {
    /// `NAMEID_GUID_NONE` (`wGuid == 0`).
    None,
    /// `PS_MAPI` (`wGuid == 1`).
    PsMapi,
    /// `PS_PUBLIC_STRINGS` (`wGuid == 2`).
    PsPublicStrings,
    /// Custom 16-byte GUID stored in `PR_NAMEID_STREAM_GUID` (`wGuid >= 3`).
    Custom([u8; 16]),
}

/// Named property identifier: either a 32-bit numerical DISPID or a Unicode string name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum NamedPropKind {
    Numerical(u32),
    String(String),
}

/// Canonical identity of a MAPI Named Property independent of store-local `0x8000+` IDs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NamedPropKey {
    pub guid: NamedPropGuid,
    pub kind: NamedPropKind,
}

/// Parsed representation of `NID_NAME_TO_ID_MAP` (`0x0061`) supporting lossless merging
/// and property ID remapping across distinct PST/OST stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameIdMap {
    pub bucket_count: u32,
    by_key: BTreeMap<NamedPropKey, u16>,
    by_id: BTreeMap<u16, NamedPropKey>,
}

impl Default for NameIdMap {
    fn default() -> Self {
        Self::new()
    }
}

impl NameIdMap {
    /// Creates an empty `NameIdMap` with the standard 251 hash buckets.
    pub fn new() -> Self {
        Self {
            bucket_count: 251,
            by_key: BTreeMap::new(),
            by_id: BTreeMap::new(),
        }
    }

    /// Number of mapped named properties.
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Returns `true` if no named properties are mapped.
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// Looks up the canonical key for a store-local property ID (`0x8000..=0xFFFE`).
    pub fn get_key(&self, prop_id: u16) -> Option<&NamedPropKey> {
        self.by_id.get(&prop_id)
    }

    /// Looks up the store-local property ID (`0x8000..=0xFFFE`) for a canonical key.
    pub fn get_id(&self, key: &NamedPropKey) -> Option<u16> {
        self.by_key.get(key).copied()
    }

    /// Inserts or returns the existing property ID (`0x8000..=0xFFFE`) for `key`.
    pub fn get_or_insert(&mut self, key: NamedPropKey) -> u16 {
        if let Some(&id) = self.by_key.get(&key) {
            return id;
        }
        let id = self.next_free_id(0x8000);
        self.by_id.insert(id, key.clone());
        self.by_key.insert(key, id);
        id
    }

    /// Inserts `key` at an explicit `prop_id` (`>= 0x8000`), replacing any previous mapping at that ID.
    pub fn insert_with_id(&mut self, prop_id: u16, key: NamedPropKey) {
        if prop_id < 0x8000 {
            return;
        }
        if let Some(old_key) = self.by_id.insert(prop_id, key.clone()) {
            self.by_key.remove(&old_key);
        }
        self.by_key.insert(key, prop_id);
    }

    /// Parses a `NameIdMap` from the `NID_NAME_TO_ID_MAP` (`0x0061`) Property Context.
    pub fn from_pc(pc: &PropertyContext) -> Self {
        let bucket_count = pc.get_u32(PR_NAMEID_BUCKET_COUNT).unwrap_or(251).max(1);
        let guid_stream = pc.get_binary(PR_NAMEID_STREAM_GUID).unwrap_or(&[]);
        let entry_stream = pc.get_binary(PR_NAMEID_STREAM_ENTRY).unwrap_or(&[]);
        let string_stream = pc.get_binary(PR_NAMEID_STREAM_STRING).unwrap_or(&[]);

        let mut map = Self {
            bucket_count,
            by_key: BTreeMap::new(),
            by_id: BTreeMap::new(),
        };

        for chunk in entry_stream.chunks_exact(8) {
            let dw_prop_id = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
            let w_guid_and_n = u16::from_le_bytes(chunk[4..6].try_into().unwrap());
            let w_prop_idx = u16::from_le_bytes(chunk[6..8].try_into().unwrap());

            let is_string = (w_guid_and_n & 1) != 0;
            let w_guid = w_guid_and_n >> 1;
            let prop_id = 0x8000u16.wrapping_add(w_prop_idx);
            if prop_id < 0x8000 {
                continue;
            }

            let guid = match w_guid {
                0 => NamedPropGuid::None,
                1 => NamedPropGuid::PsMapi,
                2 => NamedPropGuid::PsPublicStrings,
                idx => {
                    let off = (idx as usize - 3) * 16;
                    if off + 16 > guid_stream.len() {
                        continue;
                    }
                    let mut g = [0u8; 16];
                    g.copy_from_slice(&guid_stream[off..off + 16]);
                    NamedPropGuid::Custom(g)
                }
            };

            let kind = if is_string {
                let off = dw_prop_id as usize;
                if off + 4 > string_stream.len() {
                    continue;
                }
                let cb =
                    u32::from_le_bytes(string_stream[off..off + 4].try_into().unwrap()) as usize;
                if off + 4 + cb > string_stream.len() {
                    continue;
                }
                let name = decode_prop_string(PT_UNICODE, &string_stream[off + 4..off + 4 + cb])
                    .unwrap_or_default();
                NamedPropKind::String(name)
            } else {
                NamedPropKind::Numerical(dw_prop_id)
            };

            let key = NamedPropKey { guid, kind };
            map.by_key.entry(key.clone()).or_insert(prop_id);
            map.by_id.entry(prop_id).or_insert(key);
        }

        map
    }

    /// Serializes this `NameIdMap` into a `[MS-PST]`-compliant `NID_NAME_TO_ID_MAP` Property Context,
    /// including the GUID, Entry, String, and Hash Bucket (`0x1000+`) streams.
    pub fn to_pc(&self) -> PropertyContext {
        let bucket_count = self.bucket_count.max(1);
        let mut guid_index: BTreeMap<[u8; 16], u16> = BTreeMap::new();
        let mut guid_stream: Vec<u8> = Vec::new();
        let mut string_stream: Vec<u8> = Vec::new();
        let mut entry_stream: Vec<u8> = Vec::with_capacity(self.by_id.len() * 8);
        let mut buckets: BTreeMap<u16, Vec<u8>> = BTreeMap::new();

        for (&prop_id, key) in &self.by_id {
            if prop_id < 0x8000 {
                continue;
            }
            let w_prop_idx = prop_id - 0x8000;
            let w_guid: u16 = match key.guid {
                NamedPropGuid::None => 0,
                NamedPropGuid::PsMapi => 1,
                NamedPropGuid::PsPublicStrings => 2,
                NamedPropGuid::Custom(g) => {
                    if let Some(&idx) = guid_index.get(&g) {
                        idx
                    } else {
                        let idx = 3 + (guid_stream.len() / 16) as u16;
                        guid_stream.extend_from_slice(&g);
                        guid_index.insert(g, idx);
                        idx
                    }
                }
            };

            let (dw_prop_id, n_bit, hash_base) = match &key.kind {
                NamedPropKind::Numerical(dispid) => (*dispid, 0u16, *dispid),
                NamedPropKind::String(s) => {
                    let off = string_stream.len() as u32;
                    let utf16 = encode_utf16le(s);
                    let cb = utf16.len() as u32;
                    string_stream.extend_from_slice(&cb.to_le_bytes());
                    string_stream.extend_from_slice(&utf16);
                    while !string_stream.len().is_multiple_of(4) {
                        string_stream.push(0);
                    }
                    (off, 1u16, compute_crc(&utf16))
                }
            };

            let w_guid_and_n = (w_guid << 1) | n_bit;
            let mut raw_entry = [0u8; 8];
            raw_entry[0..4].copy_from_slice(&dw_prop_id.to_le_bytes());
            raw_entry[4..6].copy_from_slice(&w_guid_and_n.to_le_bytes());
            raw_entry[6..8].copy_from_slice(&w_prop_idx.to_le_bytes());
            entry_stream.extend_from_slice(&raw_entry);

            // [MS-PST] §2.4.7.6: Hash bucket entries store the CRC-32 of the UTF-16LE name
            // (hash_base) in dwPropertyID for string-named properties, while the Entry Stream
            // stores the byte offset into PR_NAMEID_STREAM_STRING.
            let mut bucket_entry = raw_entry;
            bucket_entry[0..4].copy_from_slice(&hash_base.to_le_bytes());
            let bucket_idx = ((hash_base ^ (w_guid_and_n as u32)) % bucket_count) as u16;
            buckets
                .entry(0x1000u16.wrapping_add(bucket_idx))
                .or_default()
                .extend_from_slice(&bucket_entry);
        }

        let mut pc = PropertyContext::new();
        pc.set(
            PR_NAMEID_BUCKET_COUNT,
            PT_LONG,
            bucket_count.to_le_bytes().to_vec(),
        );
        pc.set(PR_NAMEID_STREAM_GUID, PT_BINARY, guid_stream);
        pc.set(PR_NAMEID_STREAM_ENTRY, PT_BINARY, entry_stream);
        pc.set(PR_NAMEID_STREAM_STRING, PT_BINARY, string_stream);
        for (bucket_pid, data) in buckets {
            pc.set(bucket_pid, PT_BINARY, data);
        }
        pc
    }

    /// Merges all entries from `other` into `self` by canonical `(GUID, kind)` identity.
    ///
    /// Returns a remapping table `src_prop_id -> dst_prop_id` for every property whose
    /// numeric ID changed during the merge.
    pub fn merge_from(&mut self, other: &NameIdMap) -> BTreeMap<u16, u16> {
        let mut remap = BTreeMap::new();
        for (&src_pid, key) in &other.by_id {
            if let Some(&dst_pid) = self.by_key.get(key) {
                if dst_pid != src_pid {
                    remap.insert(src_pid, dst_pid);
                }
            } else {
                let dst_pid = if !self.by_id.contains_key(&src_pid) && src_pid >= 0x8000 {
                    src_pid
                } else {
                    self.next_free_id(0x8000)
                };
                self.by_id.insert(dst_pid, key.clone());
                self.by_key.insert(key.clone(), dst_pid);
                if dst_pid != src_pid {
                    remap.insert(src_pid, dst_pid);
                }
            }
        }
        remap
    }

    fn next_free_id(&self, start: u16) -> u16 {
        let mut cand = start.max(0x8000);
        while self.by_id.contains_key(&cand) && cand < 0xFFFE {
            cand += 1;
        }
        cand
    }
}

/// Remaps all Named Property IDs (`>= 0x8000`) inside `msg.extra_props` and any nested
/// embedded messages according to `remap`.
pub fn remap_message_props(msg: &mut MapiMessage, remap: &BTreeMap<u16, u16>) {
    if remap.is_empty() {
        return;
    }
    if !msg.extra_props.is_empty() {
        let old = core::mem::take(&mut msg.extra_props);
        for (pid, val) in old {
            let new_pid = if pid >= 0x8000 {
                remap.get(&pid).copied().unwrap_or(pid)
            } else {
                pid
            };
            msg.extra_props.insert(new_pid, val);
        }
    }
    for att in &mut msg.attachments {
        if let Some(emb) = att.embedded_message.as_mut() {
            remap_message_props(emb, remap);
        }
    }
}

/// Remaps all Named Property IDs (`>= 0x8000`) inside a [`crate::mapi::MapiMessageLazy`] and any
/// nested embedded messages according to `remap`.
pub fn remap_lazy_message_props(
    msg: &mut crate::mapi::MapiMessageLazy,
    remap: &BTreeMap<u16, u16>,
) {
    if remap.is_empty() {
        return;
    }
    if !msg.extra_props.is_empty() {
        let old = core::mem::take(&mut msg.extra_props);
        for (pid, val) in old {
            let new_pid = if pid >= 0x8000 {
                remap.get(&pid).copied().unwrap_or(pid)
            } else {
                pid
            };
            msg.extra_props.insert(new_pid, val);
        }
    }
    for att in &mut msg.attachments {
        if let crate::mapi::AttachmentDataRef::Embedded(emb) = &mut att.data {
            remap_message_props(emb, remap);
        }
    }
}
