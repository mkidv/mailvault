// SPDX-License-Identifier: MIT

//! `[MS-PST] §2.3.1` Heap-on-Node (HN) reader and builder.

use alloc::vec;
use alloc::vec::Vec;

use crate::error::{PstError, PstResult};
use crate::ndb::MAX_BLOCK_PAYLOAD;

/// Required `bSig` byte in `HNHDR`.
pub const HN_SIG: u8 = 0xEC;

/// Client signatures (`HNHDR.bClientSig`).
pub const CLIENT_SIG_BTH: u8 = 0xB5;
pub const CLIENT_SIG_PC: u8 = 0xBC;
pub const CLIENT_SIG_TC: u8 = 0x7C;

/// Maximum single allocation size inside an HN block (`[MS-PST] §2.3.1`: 3580 bytes).
pub const HN_MAX_ALLOC_SIZE: usize = 3580;

/// Returns `true` if `hnid` is a non-zero Heap ID (HID) rather than a subnode NID.
#[inline]
pub const fn is_hid(hnid: u32) -> bool {
    hnid != 0 && (hnid & 0x1F) == 0
}

/// Constructs a 32-bit HID from 0-based `block_index` and 1-based `item_index`.
#[inline]
pub const fn make_hid(block_index: u16, item_index: u16) -> u32 {
    ((block_index as u32) << 16) | (((item_index as u32) & 0x07FF) << 5)
}

/// Extracts `(block_index, 1-based item_index)` from an HID.
#[inline]
pub const fn split_hid(hid: u32) -> (usize, usize) {
    let block_idx = (hid >> 16) as usize;
    let item_idx = ((hid >> 5) & 0x07FF) as usize;
    (block_idx, item_idx)
}

/// Read-only view over a Heap-on-Node composed of 1 or more NDB data blocks.
#[derive(Debug, Clone)]
pub struct HeapOnNode {
    blocks: Vec<Vec<u8>>,
    pub client_sig: u8,
    pub hid_user_root: u32,
    /// OST 2013+ (v36) uses 64 KiB blocks with 14-bit item index (bits 5..18) and 13-bit block index (bits 19..31).
    pub is_ost_2013: bool,
}

impl HeapOnNode {
    /// Parses a Unicode v23 Heap-on-Node from its NDB data blocks.
    pub fn parse(blocks: Vec<Vec<u8>>) -> PstResult<Self> {
        Self::parse_for(blocks, crate::ndb::PstFormat::Unicode23)
    }

    /// Parses a Heap-on-Node from its NDB data blocks for the given `PstFormat` (v23 or OST v36).
    pub fn parse_for(blocks: Vec<Vec<u8>>, format: crate::ndb::PstFormat) -> PstResult<Self> {
        if blocks.is_empty() || blocks[0].len() < 12 {
            return Err(PstError::Corrupted("HN block 0 too short"));
        }
        let b0 = &blocks[0];
        if b0[2] != HN_SIG {
            return Err(PstError::Corrupted("invalid HN bSig (expected 0xEC)"));
        }
        let client_sig = b0[3];
        let hid_user_root = u32::from_le_bytes(b0[4..8].try_into().unwrap());
        Ok(Self {
            blocks,
            client_sig,
            hid_user_root,
            is_ost_2013: format.is_ost_2013(),
        })
    }

    /// Reads the byte slice allocated at `hid`.
    pub fn get(&self, hid: u32) -> PstResult<&[u8]> {
        if !is_hid(hid) {
            return Err(PstError::Corrupted("invalid HID"));
        }
        let (block_idx, item_idx) = if self.is_ost_2013 {
            ((hid >> 19) as usize, ((hid >> 5) & 0x3FFF) as usize)
        } else {
            split_hid(hid)
        };
        if item_idx == 0 {
            return Err(PstError::Corrupted("HID item index is 0"));
        }
        let blk = self
            .blocks
            .get(block_idx)
            .ok_or(PstError::Corrupted("HID block index out of bounds"))?;
        if blk.len() < 2 {
            return Err(PstError::Corrupted("HN block too short"));
        }
        let ib_hnpm = u16::from_le_bytes(blk[0..2].try_into().unwrap()) as usize;
        if ib_hnpm + 4 > blk.len() {
            return Err(PstError::Corrupted("HNPAGEMAP offset out of bounds"));
        }
        let c_alloc = u16::from_le_bytes(blk[ib_hnpm..ib_hnpm + 2].try_into().unwrap()) as usize;
        let slot = item_idx - 1;
        if slot >= c_alloc {
            return Err(PstError::Corrupted("HID index exceeds cAlloc"));
        }
        let rgib_off = ib_hnpm + 4;
        let off_entry = rgib_off + slot * 2;
        if off_entry + 4 > blk.len() {
            return Err(PstError::Corrupted("HNPAGEMAP rgibAlloc truncated"));
        }
        let start = u16::from_le_bytes(blk[off_entry..off_entry + 2].try_into().unwrap()) as usize;
        let end =
            u16::from_le_bytes(blk[off_entry + 2..off_entry + 4].try_into().unwrap()) as usize;
        if start > end || end > blk.len() {
            return Err(PstError::Corrupted("HNPAGEMAP allocation bounds invalid"));
        }
        Ok(&blk[start..end])
    }
}

/// Single block under construction inside `HnBuilder`.
struct HnBlockBuilder {
    data: Vec<u8>,
    /// Start offsets of each allocation (relative to block start).
    offsets: Vec<u16>,
}

impl HnBlockBuilder {
    fn new(block_idx: usize) -> Self {
        let header_size = if block_idx == 0 {
            12 // HNHDR
        } else if block_idx % 128 == 8 {
            66 // HNBITMAPHDR
        } else {
            2 // HNPAGEHDR
        };
        Self {
            data: vec![0u8; header_size],
            offsets: Vec::new(),
        }
    }

    /// Remaining free space if we add an allocation of `len` bytes + its 2-byte `rgibAlloc` entry.
    fn can_fit(&self, len: usize) -> bool {
        let new_data_len = self.data.len() + len;
        let aligned_hnpm = (new_data_len + 1) & !1; // 2-byte align HNPAGEMAP
        let new_c_alloc = self.offsets.len() + 1;
        if new_c_alloc >= 0x07FF {
            return false;
        }
        let hnpm_size = 4 + (new_c_alloc + 1) * 2;
        aligned_hnpm + hnpm_size <= MAX_BLOCK_PAYLOAD
    }

    fn alloc(&mut self, bytes: &[u8]) -> u16 {
        let start = self.data.len() as u16;
        self.data.extend_from_slice(bytes);
        self.offsets.push(start);
        self.offsets.len() as u16 // 1-based item_index
    }

    /// Computes `[MS-PST] §2.3.1.2` fill level nibble (0..15).
    fn fill_level(&self) -> u8 {
        let free = MAX_BLOCK_PAYLOAD.saturating_sub(self.serialized_len());
        if free >= 3584 {
            0x00
        } else if free >= 2560 {
            0x01
        } else if free >= 2048 {
            0x02
        } else if free >= 1792 {
            0x03
        } else if free >= 1536 {
            0x04
        } else if free >= 1280 {
            0x05
        } else if free >= 1024 {
            0x06
        } else if free >= 768 {
            0x07
        } else if free >= 512 {
            0x08
        } else if free >= 256 {
            0x09
        } else if free >= 128 {
            0x0A
        } else if free >= 64 {
            0x0B
        } else if free >= 32 {
            0x0C
        } else if free >= 16 {
            0x0D
        } else if free >= 8 {
            0x0E
        } else {
            0x0F
        }
    }

    fn serialized_len(&self) -> usize {
        let aligned_hnpm = (self.data.len() + 1) & !1;
        aligned_hnpm + 4 + (self.offsets.len() + 1) * 2
    }

    fn finish(&self) -> Vec<u8> {
        let end_of_data = self.data.len() as u16;
        let ib_hnpm = ((self.data.len() + 1) & !1) as u16;
        let mut out = self.data.clone();
        if out.len() < ib_hnpm as usize {
            out.push(0);
        }
        // Write ibHnpm at offset 0..2
        out[0..2].copy_from_slice(&ib_hnpm.to_le_bytes());

        // Write HNPAGEMAP
        let c_alloc = self.offsets.len() as u16;
        out.extend_from_slice(&c_alloc.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // cFree = 0
        for &off in &self.offsets {
            out.extend_from_slice(&off.to_le_bytes());
        }
        out.extend_from_slice(&end_of_data.to_le_bytes());
        out
    }
}

/// Builder for constructing a valid single- or multi-block Heap-on-Node.
pub struct HnBuilder {
    client_sig: u8,
    hid_user_root: u32,
    blocks: Vec<HnBlockBuilder>,
}

impl HnBuilder {
    pub fn new(client_sig: u8) -> Self {
        Self {
            client_sig,
            hid_user_root: 0,
            blocks: vec![HnBlockBuilder::new(0)],
        }
    }

    pub fn set_user_root(&mut self, hid: u32) {
        self.hid_user_root = hid;
    }

    /// Allocates `bytes` in the heap and returns its `HID`.
    pub fn alloc(&mut self, bytes: &[u8]) -> PstResult<u32> {
        if bytes.len() > HN_MAX_ALLOC_SIZE {
            return Err(PstError::InvalidOperation(
                "HN allocation exceeds 3580 bytes; use a subnode instead",
            ));
        }
        for (idx, blk) in self.blocks.iter_mut().enumerate() {
            if blk.can_fit(bytes.len()) {
                let item_idx = blk.alloc(bytes);
                return Ok(make_hid(idx as u16, item_idx));
            }
        }
        let next_idx = self.blocks.len();
        let mut blk = HnBlockBuilder::new(next_idx);
        let item_idx = blk.alloc(bytes);
        self.blocks.push(blk);
        Ok(make_hid(next_idx as u16, item_idx))
    }

    /// Overwrites an existing allocation at `hid` with `bytes` (must have exact same length).
    pub fn update(&mut self, hid: u32, bytes: &[u8]) -> PstResult<()> {
        let (block_idx, item_idx) = split_hid(hid);
        let blk = self
            .blocks
            .get_mut(block_idx)
            .ok_or(PstError::Corrupted("HID block out of bounds"))?;
        let slot = item_idx
            .checked_sub(1)
            .ok_or(PstError::Corrupted("HID item index 0"))?;
        let start = *blk
            .offsets
            .get(slot)
            .ok_or(PstError::Corrupted("HID slot out of bounds"))? as usize;
        let end = blk
            .offsets
            .get(slot + 1)
            .map(|&v| v as usize)
            .unwrap_or(blk.data.len());
        if end - start != bytes.len() {
            return Err(PstError::InvalidOperation("HN update length mismatch"));
        }
        blk.data[start..end].copy_from_slice(bytes);
        Ok(())
    }

    /// Finalizes all HN blocks (writing `HNHDR`, `rgbFillLevel` nibbles, and `HNPAGEMAP`s).
    pub fn finish(self) -> Vec<Vec<u8>> {
        let fill_levels: Vec<u8> = self.blocks.iter().map(|b| b.fill_level()).collect();
        let mut out: Vec<Vec<u8>> = self.blocks.iter().map(|b| b.finish()).collect();

        // Populate HNHDR in block 0
        if let Some(b0) = out.get_mut(0) {
            b0[2] = HN_SIG;
            b0[3] = self.client_sig;
            b0[4..8].copy_from_slice(&self.hid_user_root.to_le_bytes());
            // rgbFillLevel for blocks 0..8 (4 bytes, 2 nibbles per byte: low nibble = even, high nibble = odd)
            for i in 0..8 {
                let lvl = fill_levels.get(i).copied().unwrap_or(0);
                let byte_idx = 8 + i / 2;
                if i % 2 == 0 {
                    b0[byte_idx] = (b0[byte_idx] & 0xF0) | (lvl & 0x0F);
                } else {
                    b0[byte_idx] = (b0[byte_idx] & 0x0F) | ((lvl & 0x0F) << 4);
                }
            }
        }

        // Populate HNBITMAPHDR for blocks where idx % 128 == 8
        for (idx, blk) in out.iter_mut().enumerate() {
            if idx >= 8 && idx % 128 == 8 {
                for j in 0..128 {
                    let lvl = fill_levels.get(idx + j).copied().unwrap_or(0);
                    let byte_idx = 2 + j / 2;
                    if j % 2 == 0 {
                        blk[byte_idx] = (blk[byte_idx] & 0xF0) | (lvl & 0x0F);
                    } else {
                        blk[byte_idx] = (blk[byte_idx] & 0x0F) | ((lvl & 0x0F) << 4);
                    }
                }
            }
        }

        crate::ndb::pad_xblock_leaves(&mut out);

        out
    }
}
