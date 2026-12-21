// SPDX-License-Identifier: MIT

//! `[MS-PST] §2.3.4` Table Context (TC) reader and writer.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use crate::error::{PstError, PstResult};
use crate::ltp::bth::{read_bth, write_row_index_bth};
use crate::ltp::hn::{CLIENT_SIG_TC, HN_MAX_ALLOC_SIZE, HeapOnNode, HnBuilder, is_hid};
use crate::ltp::pc::{RawProp, fixed_prop_size};
use crate::ndb::{MAX_BLOCK_PAYLOAD, NdbReader, NdbStore, SlEntry};
use rimio::{RimIO, RimRead};

/// Column descriptor (`[MS-PST] §2.3.4.2 TCOLDESC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcColDesc {
    /// Property tag: `(prop_id << 16) | prop_type`.
    pub tag: u32,
    /// Byte offset of this column in a row.
    pub ib_data: u16,
    /// Size of this column in a row (1, 2, 4, or 8 bytes; variable columns store a 4-byte HNID).
    pub cb_data: u8,
    /// Bit index in the row's Cell Existence Block (CEB).
    pub i_bit: u8,
}

impl TcColDesc {
    #[inline]
    pub const fn prop_id(self) -> u16 {
        (self.tag >> 16) as u16
    }

    #[inline]
    pub const fn prop_type(self) -> u16 {
        (self.tag & 0xFFFF) as u16
    }

    pub const fn new(prop_id: u16, prop_type: u16) -> Self {
        Self {
            tag: ((prop_id as u32) << 16) | (prop_type as u32),
            ib_data: 0,
            cb_data: 0,
            i_bit: 0,
        }
    }
}

/// Single row in a Table Context.
#[derive(Debug, Clone)]
pub struct TcRow {
    pub row_id: u32,
    pub cols: BTreeMap<u16, RawProp>,
}

impl TcRow {
    pub fn new(row_id: u32) -> Self {
        Self {
            row_id,
            cols: BTreeMap::new(),
        }
    }

    pub fn set(&mut self, prop_id: u16, prop_type: u16, data: Vec<u8>) {
        self.cols.insert(prop_id, RawProp { prop_type, data });
    }

    pub fn get_u32(&self, prop_id: u16) -> Option<u32> {
        let p = self.cols.get(&prop_id)?;
        if p.data.len() >= 4 {
            Some(u32::from_le_bytes(p.data[0..4].try_into().unwrap()))
        } else {
            None
        }
    }
}

/// Decoded Table Context.
#[derive(Debug, Clone, Default)]
pub struct TableContext {
    pub columns: Vec<TcColDesc>,
    pub rows: Vec<TcRow>,
}

impl TableContext {
    pub fn new(columns: Vec<TcColDesc>) -> Self {
        Self {
            columns,
            rows: Vec::new(),
        }
    }

    /// Reads a Table Context from an `NdbReader` given `(bid_data, bid_sub)`.
    pub fn read_from_reader<R: RimRead + ?Sized>(
        ndb: &mut NdbReader<'_, R>,
        bid_data: u64,
        bid_sub: u64,
    ) -> PstResult<Self> {
        let format = ndb.format;
        let blocks = ndb.read_data_blocks(bid_data)?;
        let subnodes = ndb.read_subnodes(bid_sub)?;
        Self::parse_with_subnodes(blocks, format, &subnodes, |bid| ndb.read_data_blocks(bid))
    }

    /// Reads a Table Context from an `NdbStore` given `(bid_data, bid_sub)`.
    pub fn read_from_store<IO: RimIO + ?Sized>(
        ndb: &mut NdbStore<'_, IO>,
        bid_data: u64,
        bid_sub: u64,
    ) -> PstResult<Self> {
        let blocks = ndb.read_data_blocks(bid_data)?;
        let subnodes = ndb.read_subnodes(bid_sub)?;
        Self::parse_with_subnodes(blocks, crate::ndb::PstFormat::Unicode23, &subnodes, |bid| {
            ndb.read_data_blocks(bid)
        })
    }

    fn parse_with_subnodes<F>(
        blocks: Vec<Vec<u8>>,
        format: crate::ndb::PstFormat,
        subnodes: &BTreeMap<u32, SlEntry>,
        mut read_blocks: F,
    ) -> PstResult<Self>
    where
        F: FnMut(u64) -> PstResult<Vec<Vec<u8>>>,
    {
        let hn = HeapOnNode::parse_for(blocks, format)?;
        if hn.client_sig != CLIENT_SIG_TC {
            return Err(PstError::Corrupted("expected TC clientSig 0x7C"));
        }
        let tcinfo = hn.get(hn.hid_user_root)?;
        if tcinfo.len() < 22 {
            return Err(PstError::Corrupted("TCINFO too short"));
        }
        if tcinfo[0] != CLIENT_SIG_TC {
            return Err(PstError::Corrupted("invalid TCINFO bType"));
        }
        let c_cols = tcinfo[1] as usize;
        let rgib = [
            u16::from_le_bytes(tcinfo[2..4].try_into().unwrap()) as usize,
            u16::from_le_bytes(tcinfo[4..6].try_into().unwrap()) as usize,
            u16::from_le_bytes(tcinfo[6..8].try_into().unwrap()) as usize,
            u16::from_le_bytes(tcinfo[8..10].try_into().unwrap()) as usize,
        ];
        let hid_row_index = u32::from_le_bytes(tcinfo[10..14].try_into().unwrap());
        let hnid_rows = u32::from_le_bytes(tcinfo[14..18].try_into().unwrap());

        let row_size = rgib[3]; // TCI_bm = total row size
        let ceb_offset = rgib[2]; // TCI_1b = start of CEB

        if tcinfo.len() < 22 + c_cols * 8 {
            return Err(PstError::Corrupted("TCINFO columns truncated"));
        }
        let mut columns = Vec::with_capacity(c_cols);
        for i in 0..c_cols {
            let off = 22 + i * 8;
            columns.push(TcColDesc {
                tag: u32::from_le_bytes(tcinfo[off..off + 4].try_into().unwrap()),
                ib_data: u16::from_le_bytes(tcinfo[off + 4..off + 6].try_into().unwrap()),
                cb_data: tcinfo[off + 6],
                i_bit: tcinfo[off + 7],
            });
        }

        // Read RowIndex BTH (dwRowID -> dwRowIndex)
        let row_index_entries = if hid_row_index != 0 {
            read_bth(&hn, hid_row_index)?
        } else {
            Vec::new()
        };
        let mut index_to_id: BTreeMap<usize, u32> = BTreeMap::new();
        for (k, v) in row_index_entries {
            if k.len() >= 4 && v.len() >= 4 {
                let row_id = u32::from_le_bytes(k[0..4].try_into().unwrap());
                let row_idx = u32::from_le_bytes(v[0..4].try_into().unwrap()) as usize;
                index_to_id.insert(row_idx, row_id);
            }
        }

        if hnid_rows == 0 || row_size == 0 {
            return Ok(Self {
                columns,
                rows: Vec::new(),
            });
        }

        // Extract raw row slices respecting block boundaries for subnode row matrices
        let row_chunks: Vec<Vec<u8>> = if is_hid(hnid_rows) {
            let raw = hn.get(hnid_rows)?;
            raw.chunks_exact(row_size).map(|c| c.to_vec()).collect()
        } else if let Some(sl) = subnodes.get(&hnid_rows) {
            let matrix_blocks = read_blocks(sl.bid_data)?;
            let mut rows_raw = Vec::new();
            for blk in matrix_blocks {
                let n = blk.len() / row_size;
                for i in 0..n {
                    rows_raw.push(blk[i * row_size..(i + 1) * row_size].to_vec());
                }
            }
            rows_raw
        } else {
            Vec::new()
        };

        let mut rows = Vec::with_capacity(row_chunks.len());
        for (row_idx, row_buf) in row_chunks.iter().enumerate() {
            // If RowIndex BTH exists and doesn't contain this row_idx, skip unused tail slots
            if !index_to_id.is_empty() && !index_to_id.contains_key(&row_idx) {
                continue;
            }
            let row_id = index_to_id
                .get(&row_idx)
                .copied()
                .unwrap_or_else(|| u32::from_le_bytes(row_buf[0..4].try_into().unwrap()));
            let ceb = if ceb_offset <= row_buf.len() {
                &row_buf[ceb_offset..]
            } else {
                &[]
            };

            let mut row = TcRow::new(row_id);
            for col in &columns {
                // Check CEB bit (MSB-first)
                let byte_i = (col.i_bit as usize) / 8;
                let bit_i = 7 - ((col.i_bit as usize) % 8);
                let exists = ceb
                    .get(byte_i)
                    .map(|&b| (b & (1 << bit_i)) != 0)
                    .unwrap_or(false);
                if !exists {
                    continue;
                }

                let start = col.ib_data as usize;
                let len = col.cb_data as usize;
                if start + len > row_buf.len() {
                    continue;
                }
                let cell = &row_buf[start..start + len];
                let prop_type = col.prop_type();

                let data = match fixed_prop_size(prop_type) {
                    Some(sz) if sz <= 8 => cell.to_vec(),
                    _ => {
                        // Variable-length or 16-byte CLSID: cell holds a 4-byte HNID
                        if cell.len() < 4 {
                            Vec::new()
                        } else {
                            let hnid = u32::from_le_bytes(cell[0..4].try_into().unwrap());
                            if hnid == 0 {
                                Vec::new()
                            } else if is_hid(hnid) {
                                hn.get(hnid)?.to_vec()
                            } else if let Some(sl) = subnodes.get(&hnid) {
                                let chunks = read_blocks(sl.bid_data)?;
                                chunks.into_iter().flatten().collect()
                            } else {
                                Vec::new()
                            }
                        }
                    }
                };
                row.cols.insert(col.prop_id(), RawProp { prop_type, data });
            }
            rows.push(row);
        }

        Ok(Self { columns, rows })
    }

    /// Serializes this Table Context into HN blocks and merges any subnodes into `subnodes`.
    ///
    /// Automatically computes optimal `rgib` layout (`8/4-byte -> 2-byte -> 1-byte -> CEB`),
    /// sorts `TCOLDESC` by `tag` ascending (required by `[MS-PST] §2.3.4.2`),
    /// and spills the row matrix into a subnode if it exceeds `HN_MAX_ALLOC_SIZE`.
    pub fn write_to_store<IO: RimIO + ?Sized>(
        &self,
        ndb: &mut NdbStore<'_, IO>,
        subnodes: &mut BTreeMap<u32, SlEntry>,
    ) -> PstResult<Vec<Vec<u8>>> {
        let mut hn = HnBuilder::new(CLIENT_SIG_TC);

        // Ensure PidTagLtpRowId (0x67F2, PT_LONG) is always column 0 at offset 0 if present,
        // and lay out columns in 4/8-byte, 2-byte, 1-byte groups per [MS-PST] §2.3.4.1.
        let mut cols = self.columns.clone();
        // Sort by tag ascending (required by [MS-PST] §2.3.4.2)
        cols.sort_by_key(|c| c.tag);
        cols.dedup_by_key(|c| c.tag);

        // Assign cb_data, i_bit, and ib_data grouped by alignment:
        // [MS-PST] §2.3.4.1 strict requirements:
        // - PidTagLtpRowId  (0x67F2, PT_LONG) MUST have ib_data = 0, i_bit = 0
        // - PidTagLtpRowVer (0x67F3, PT_LONG) MUST have ib_data = 4, i_bit = 1
        let mut g48: Vec<usize> = Vec::new();
        let mut g2: Vec<usize> = Vec::new();
        let mut g1: Vec<usize> = Vec::new();

        let has_row_id = cols.iter().any(|c| c.tag == 0x67F2_0003);
        let has_row_ver = cols.iter().any(|c| c.tag == 0x67F3_0003);
        let mut next_ibit = u8::from(has_row_id) + u8::from(has_row_ver);

        for (i, c) in cols.iter_mut().enumerate() {
            if c.tag == 0x67F2_0003 {
                c.i_bit = 0;
            } else if c.tag == 0x67F3_0003 {
                c.i_bit = if has_row_id { 1 } else { 0 };
            } else {
                c.i_bit = next_ibit;
                next_ibit += 1;
            }
            let sz = match fixed_prop_size(c.prop_type()) {
                Some(1) => 1u8,
                Some(2) => 2u8,
                Some(4) => 4u8,
                Some(8) => 8u8,
                _ => 4u8, // HNID
            };
            c.cb_data = sz;
            match sz {
                1 => g1.push(i),
                2 => g2.push(i),
                _ => g48.push(i),
            }
        }

        // Put PidTagLtpRowId at offset 0 and PidTagLtpRowVer at offset 4
        let mut offset = 0u16;
        if let Some(pos) = g48.iter().position(|&idx| cols[idx].tag == 0x67F2_0003) {
            let idx = g48.remove(pos);
            cols[idx].ib_data = 0;
            offset += 4;
        }
        if let Some(pos) = g48.iter().position(|&idx| cols[idx].tag == 0x67F3_0003) {
            let idx = g48.remove(pos);
            cols[idx].ib_data = offset;
            offset += 4;
        }
        for idx in g48 {
            cols[idx].ib_data = offset;
            offset += cols[idx].cb_data as u16;
        }
        let tci_4b = offset;
        for idx in g2 {
            cols[idx].ib_data = offset;
            offset += 2;
        }
        let tci_2b = offset;
        for idx in g1 {
            cols[idx].ib_data = offset;
            offset += 1;
        }
        let tci_1b = offset;
        let ceb_size = cols.len().div_ceil(8) as u16;
        let row_size = (tci_1b + ceb_size) as usize;
        let tci_bm = row_size as u16;

        // Reserve TCINFO first so it ALWAYS lives at HID 0x20 in block 0 (required by Outlook Classic!)
        let tcinfo_len = 22 + cols.len() * 8;
        let tcinfo_hid = hn.alloc(&vec![0u8; tcinfo_len])?;
        hn.set_user_root(tcinfo_hid);

        // Build row buffers & RowIndex BTH
        let mut row_buffers: Vec<Vec<u8>> = Vec::with_capacity(self.rows.len());
        let mut row_index_map: BTreeMap<u32, u32> = BTreeMap::new();

        for (row_idx, row) in self.rows.iter().enumerate() {
            row_index_map.insert(row.row_id, row_idx as u32);
            let mut buf = vec![0u8; row_size];

            for col in &cols {
                let prop_id = col.prop_id();
                let raw_opt = row.cols.get(&prop_id);

                // Special case: PidTagLtpRowId defaults to row.row_id if not explicitly set
                let val_data: Option<Vec<u8>> = if let Some(r) = raw_opt {
                    Some(r.data.clone())
                } else if prop_id == 0x67F2 {
                    Some(row.row_id.to_le_bytes().to_vec())
                } else {
                    None
                };

                let Some(data) = val_data else {
                    continue;
                };

                // Set CEB bit (MSB-first)
                let byte_i = (tci_1b as usize) + (col.i_bit as usize) / 8;
                let bit_i = 7 - ((col.i_bit as usize) % 8);
                buf[byte_i] |= 1 << bit_i;

                let start = col.ib_data as usize;
                let prop_type = col.prop_type();
                match fixed_prop_size(prop_type) {
                    Some(sz) if sz <= 8 => {
                        let copy_len = data.len().min(sz);
                        buf[start..start + copy_len].copy_from_slice(&data[..copy_len]);
                    }
                    _ => {
                        let hnid: u32 = if data.is_empty() {
                            0
                        } else if data.len() <= HN_MAX_ALLOC_SIZE {
                            hn.alloc(&data)?
                        } else {
                            let snid = ndb.alloc_nid(0x1F);
                            let bid = ndb.write_data_tree(&data)?;
                            subnodes.insert(
                                snid,
                                SlEntry {
                                    nid: snid,
                                    bid_data: bid,
                                    bid_sub: 0,
                                },
                            );
                            snid
                        };
                        buf[start..start + 4].copy_from_slice(&hnid.to_le_bytes());
                    }
                }
            }

            row_buffers.push(buf);
        }

        // Store Row Matrix: inline in HN if <= HN_MAX_ALLOC_SIZE, else in a subnode with block-aligned rows
        let hnid_rows: u32 = if row_buffers.is_empty() || row_size == 0 {
            0
        } else {
            let total_bytes = row_buffers.len() * row_size;
            if total_bytes <= HN_MAX_ALLOC_SIZE {
                let mut flat = Vec::with_capacity(total_bytes);
                for rb in &row_buffers {
                    flat.extend_from_slice(rb);
                }
                hn.alloc(&flat)?
            } else {
                // Pack rows into blocks of <= MAX_BLOCK_PAYLOAD without splitting any row across blocks.
                let rows_per_block = (MAX_BLOCK_PAYLOAD / row_size).max(1);
                let mut blocks: Vec<Vec<u8>> = Vec::new();
                for chunk in row_buffers.chunks(rows_per_block) {
                    let mut blk = Vec::with_capacity(chunk.len() * row_size);
                    for rb in chunk {
                        blk.extend_from_slice(rb);
                    }
                    blocks.push(blk);
                }
                crate::ndb::pad_xblock_leaves(&mut blocks);
                let bid = ndb.write_data_blocks(&blocks)?;
                let snid = ndb.alloc_nid(0x1F);
                subnodes.insert(
                    snid,
                    SlEntry {
                        nid: snid,
                        bid_data: bid,
                        bid_sub: 0,
                    },
                );
                snid
            }
        };

        // Write RowIndex BTH
        let hid_row_index = write_row_index_bth(&mut hn, &row_index_map)?;

        // Build TCINFO
        let mut tcinfo = Vec::with_capacity(22 + cols.len() * 8);
        tcinfo.push(CLIENT_SIG_TC);
        tcinfo.push(cols.len() as u8);
        tcinfo.extend_from_slice(&tci_4b.to_le_bytes());
        tcinfo.extend_from_slice(&tci_2b.to_le_bytes());
        tcinfo.extend_from_slice(&tci_1b.to_le_bytes());
        tcinfo.extend_from_slice(&tci_bm.to_le_bytes());
        tcinfo.extend_from_slice(&hid_row_index.to_le_bytes());
        tcinfo.extend_from_slice(&hnid_rows.to_le_bytes());
        tcinfo.extend_from_slice(&0u32.to_le_bytes()); // hidIndex (deprecated)
        for col in &cols {
            tcinfo.extend_from_slice(&col.tag.to_le_bytes());
            tcinfo.extend_from_slice(&col.ib_data.to_le_bytes());
            tcinfo.push(col.cb_data);
            tcinfo.push(col.i_bit);
        }

        hn.update(tcinfo_hid, &tcinfo)?;
        Ok(hn.finish())
    }
}
