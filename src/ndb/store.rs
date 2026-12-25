// SPDX-License-Identifier: MIT

//! `NdbStore`: High-level Node Database (NDB) reader, creator, and incremental appender.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::crypt::CryptMethod;
use crate::error::{PstError, PstResult};
use crate::ndb::amap::{AMAP_PAGE_SIZE, AMapManager};
use crate::ndb::block::{
    MAX_BLOCK_PAYLOAD, SlEntry, SubnodeBlock, block_disk_size, is_internal_bid, normalize_bid,
    parse_subnode_block, parse_subnode_block_for, parse_xblock, parse_xblock_for, read_raw_block,
    serialize_siblock, serialize_slblock, serialize_xblock, write_raw_block,
};
use crate::ndb::btree::{
    BbtEntry, NbtEntry, PTYPE_BBT, PTYPE_NBT, collect_btree_page_offsets, load_bbt, load_nbt,
    write_bbt, write_nbt,
};
use crate::ndb::header::{Bref, PstFormat, PstHeader, VALID_AMAP2};
use rimio::{RimIO, RimRead};

/// Maximum entries in a single `XBLOCK` (`(8176 - 8) / 8 = 1021`).
const MAX_XBLOCK_ENTRIES: usize = (MAX_BLOCK_PAYLOAD - 8) / 8;
/// Maximum entries in a single `SLBLOCK` (`(8176 - 8) / 24 = 340`).
const MAX_SLBLOCK_ENTRIES: usize = (MAX_BLOCK_PAYLOAD - 8) / 24;

/// Read-only NDB store (supports Unicode v23 PST/OST, ANSI v14/v15 PST, and v36 OST 2013+).
///
/// Accepts either an owned `RimRead` (e.g. `ReadOnlyFileRimIO`) or a mutable borrow (`&mut R`).
pub struct NdbReader<R: RimRead> {
    io: R,
    pub header: PstHeader,
    pub format: PstFormat,
    pub bbt: BTreeMap<u64, BbtEntry>,
    pub nbt: BTreeMap<u32, NbtEntry>,
}

impl<R: RimRead> NdbReader<R> {
    /// Opens an existing `.pst` or `.ost` file for reading.
    pub fn open(mut io: R) -> PstResult<Self> {
        let header = PstHeader::read_from(&mut io)?;
        let format = header.format()?;
        let bbt = load_bbt(&mut io, header.root.bref_bbt, format)?;
        let nbt = load_nbt(&mut io, header.root.bref_nbt, format)?;
        Ok(Self {
            io,
            header,
            format,
            bbt,
            nbt,
        })
    }

    /// Consumes this reader and returns the underlying `RimRead` storage.
    pub fn into_inner(self) -> R {
        self.io
    }

    /// Returns a shared reference to the underlying `RimRead` storage.
    pub fn io(&self) -> &R {
        &self.io
    }

    /// Returns a mutable reference to the underlying `RimRead` storage.
    pub fn io_mut(&mut self) -> &mut R {
        &mut self.io
    }

    /// Returns the NBT entry for `nid`, if present.
    #[inline]
    pub fn get_node(&self, nid: u32) -> Option<&NbtEntry> {
        self.nbt.get(&nid)
    }

    /// Reads the complete data stream of a block tree rooted at `bid` (handles single block, `XBLOCK`, and `XXBLOCK`).
    pub fn read_data_tree(&mut self, bid: u64) -> PstResult<Vec<u8>> {
        if bid == 0 {
            return Ok(Vec::new());
        }
        read_data_tree_impl(
            &mut self.io,
            &self.bbt,
            self.header.b_crypt_method,
            self.format,
            bid,
            0,
        )
    }

    /// Reads the individual leaf data blocks of a block tree rooted at `bid`.
    /// Required by Heap-on-Node (HN) and multi-block TC row matrices where block boundaries matter.
    pub fn read_data_blocks(&mut self, bid: u64) -> PstResult<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        if bid == 0 {
            return Ok(out);
        }
        read_data_blocks_impl(
            &mut self.io,
            &self.bbt,
            self.header.b_crypt_method,
            self.format,
            bid,
            &mut out,
            0,
        )?;
        Ok(out)
    }

    /// Reads the complete data stream of node `nid`.
    pub fn read_node_data(&mut self, nid: u32) -> PstResult<Vec<u8>> {
        let entry = *self.nbt.get(&nid).ok_or(PstError::NotFound("NID in NBT"))?;
        self.read_data_tree(entry.bid_data)
    }

    /// Reads the subnode table for `bid_sub` into a map `sub_nid -> SlEntry`.
    pub fn read_subnodes(&mut self, bid_sub: u64) -> PstResult<BTreeMap<u32, SlEntry>> {
        let mut map = BTreeMap::new();
        if bid_sub == 0 {
            return Ok(map);
        }
        read_subnodes_impl(
            &mut self.io,
            &self.bbt,
            self.header.b_crypt_method,
            self.format,
            bid_sub,
            &mut map,
            0,
        )?;
        Ok(map)
    }

    /// Reads the subnode table of node `nid`.
    pub fn read_node_subnodes(&mut self, nid: u32) -> PstResult<BTreeMap<u32, SlEntry>> {
        let entry = *self.nbt.get(&nid).ok_or(PstError::NotFound("NID in NBT"))?;
        self.read_subnodes(entry.bid_sub)
    }

    /// Opens a bounded-memory streaming [`crate::io_ext::PstBlockRimRead`] over the NDB block tree rooted at `bid`.
    /// Only one leaf block is decoded at a time on demand.
    pub fn open_data_stream(
        &mut self,
        bid: u64,
    ) -> PstResult<crate::io_ext::PstBlockRimRead<'_, R>> {
        let mut leaves = Vec::new();
        let mut cursor = 0u64;
        if bid != 0 {
            collect_stream_leaves(
                &mut self.io,
                &self.bbt,
                self.header.b_crypt_method,
                self.format,
                bid,
                &mut leaves,
                &mut cursor,
                0,
            )?;
        }
        Ok(crate::io_ext::PstBlockRimRead::from_parts(
            &mut self.io,
            self.header.b_crypt_method,
            self.format,
            leaves,
            cursor,
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_stream_leaves<R: RimRead + ?Sized>(
    io: &mut R,
    bbt: &BTreeMap<u64, BbtEntry>,
    crypt: CryptMethod,
    format: PstFormat,
    bid: u64,
    out: &mut Vec<(u64, u16, u64, u64, usize)>,
    cursor: &mut u64,
    depth: u8,
) -> PstResult<()> {
    if depth > 4 {
        return Err(PstError::Corrupted("XBLOCK nesting too deep"));
    }
    let key = normalize_bid(bid);
    let bbt_entry = bbt.get(&key).ok_or(PstError::NotFound("BID in BBT"))?;
    if !is_internal_bid(bid) {
        let len = bbt_entry.cb as usize;
        out.push((bbt_entry.bref.ib, bbt_entry.cb, bid, *cursor, len));
        *cursor += len as u64;
        return Ok(());
    }
    let raw = read_raw_block(io, bbt_entry.bref.ib, bbt_entry.cb, bid, crypt, format)?;
    let (_lvl, _tot, children) = parse_xblock_for(&raw, format)?;
    for cbid in children {
        if cbid != 0 {
            collect_stream_leaves(io, bbt, crypt, format, cbid, out, cursor, depth + 1)?;
        }
    }
    Ok(())
}

/// Read-Write NDB store for creating new Unicode v23 PSTs and incrementally appending to existing ones.
pub struct NdbStore<'a, IO: RimIO + ?Sized> {
    io: &'a mut IO,
    pub header: PstHeader,
    pub amap: AMapManager,
    pub bbt: BTreeMap<u64, BbtEntry>,
    pub nbt: BTreeMap<u32, NbtEntry>,
    /// Old B-Tree page offsets from the last committed snapshot (reclaimed only after next Header commit).
    old_btree_pages: Vec<u64>,
    /// Data/subnode block regions released during the current transaction (reclaimed only after Header commit).
    deferred_free_regions: Vec<(u64, usize)>,
    dirty: bool,
}

impl<'a, IO: RimIO + ?Sized> NdbStore<'a, IO> {
    /// Creates a brand-new empty Unicode v23 PST in `io`.
    pub fn create(io: &'a mut IO, crypt: CryptMethod) -> PstResult<Self> {
        let header = PstHeader::new_unicode(crypt);
        let amap = AMapManager::new();
        let eof = amap.file_eof();
        if io.total_size().unwrap_or(0) < eof {
            io.write_at(eof - 1, &[0])?;
        }
        // Zero header & reserved region before first AMap
        io.zero_at(0, crate::ndb::header::FIRST_AMAP_OFFSET)?;
        Ok(Self {
            io,
            header,
            amap,
            bbt: BTreeMap::new(),
            nbt: BTreeMap::new(),
            old_btree_pages: Vec::new(),
            deferred_free_regions: Vec::new(),
            dirty: true,
        })
    }

    /// Opens an existing Unicode v23 PST for reading and incremental append/modification.
    pub fn open_rw(io: &'a mut IO) -> PstResult<Self> {
        let header = PstHeader::read_from(io)?;
        let format = header.format()?;
        if format != PstFormat::Unicode23 {
            return Err(PstError::UnsupportedVersion(header.w_ver));
        }
        let amap = AMapManager::load(io, header.root.ib_file_eof)?;
        let bbt = load_bbt(io, header.root.bref_bbt, format)?;
        let nbt = load_nbt(io, header.root.bref_nbt, format)?;

        let mut old_btree_pages =
            collect_btree_page_offsets(io, header.root.bref_bbt, PTYPE_BBT, format)?;
        old_btree_pages.extend(collect_btree_page_offsets(
            io,
            header.root.bref_nbt,
            PTYPE_NBT,
            format,
        )?);

        Ok(Self {
            io,
            header,
            amap,
            bbt,
            nbt,
            old_btree_pages,
            deferred_free_regions: Vec::new(),
            dirty: false,
        })
    }

    /// Records `nid` in `header.rgnid[nid_type]` so NID high-water marks always satisfy `SCANPST.EXE`.
    #[inline]
    pub fn record_nid_high_water(&mut self, nid: u32) {
        let ntype = (nid & 0x1F) as usize;
        let next_idx = (nid >> 5).saturating_add(1);
        if next_idx > self.header.rgnid[ntype] {
            self.header.rgnid[ntype] = next_idx;
        }
    }

    /// Allocates a new NID of `nid_type` (`0..32`).
    pub fn alloc_nid(&mut self, nid_type: u8) -> u32 {
        loop {
            let nid = self.header.alloc_nid(nid_type);
            if !self.nbt.contains_key(&nid) {
                return nid;
            }
        }
    }

    /// Reads the data stream of a block tree rooted at `bid`.
    pub fn read_data_tree(&mut self, bid: u64) -> PstResult<Vec<u8>> {
        if bid == 0 {
            return Ok(Vec::new());
        }
        read_data_tree_impl(
            self.io,
            &self.bbt,
            self.header.b_crypt_method,
            PstFormat::Unicode23,
            bid,
            0,
        )
    }

    /// Reads the individual leaf data blocks of a block tree rooted at `bid`.
    pub fn read_data_blocks(&mut self, bid: u64) -> PstResult<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        if bid == 0 {
            return Ok(out);
        }
        read_data_blocks_impl(
            self.io,
            &self.bbt,
            self.header.b_crypt_method,
            PstFormat::Unicode23,
            bid,
            &mut out,
            0,
        )?;
        Ok(out)
    }

    /// Reads the data stream of node `nid`.
    pub fn read_node_data(&mut self, nid: u32) -> PstResult<Vec<u8>> {
        let entry = *self.nbt.get(&nid).ok_or(PstError::NotFound("NID in NBT"))?;
        self.read_data_tree(entry.bid_data)
    }

    /// Reads the subnode table rooted at `bid_sub`.
    pub fn read_subnodes(&mut self, bid_sub: u64) -> PstResult<BTreeMap<u32, SlEntry>> {
        let mut map = BTreeMap::new();
        if bid_sub == 0 {
            return Ok(map);
        }
        read_subnodes_impl(
            self.io,
            &self.bbt,
            self.header.b_crypt_method,
            PstFormat::Unicode23,
            bid_sub,
            &mut map,
            0,
        )?;
        Ok(map)
    }

    /// Writes a single raw block (internal or external) and registers it in the BBT.
    fn write_single_block(&mut self, data: &[u8], internal: bool) -> PstResult<u64> {
        let disk_size = block_disk_size(data.len());
        let ib = self.amap.alloc_block(disk_size)?;
        let eof = self.amap.file_eof();
        if self.io.total_size().unwrap_or(0) < eof {
            self.io.write_at(eof - 1, &[0])?;
        }
        let bid = self.header.alloc_block_bid(internal);
        write_raw_block(self.io, ib, bid, data, self.header.b_crypt_method)?;
        let key = normalize_bid(bid);
        self.bbt.insert(
            key,
            BbtEntry {
                bref: Bref::new(bid, ib),
                cb: data.len() as u16,
                c_ref: 2, // 1 for BBT + 1 for referencing node/block
            },
        );
        self.dirty = true;
        Ok(bid)
    }

    /// Writes an arbitrary-length data buffer, automatically using a single block, `XBLOCK`, or `XXBLOCK`.
    /// Returns the root `bidData` (`0` if `data` is empty).
    pub fn write_data_tree(&mut self, data: &[u8]) -> PstResult<u64> {
        if data.is_empty() {
            return Ok(0);
        }
        if data.len() <= MAX_BLOCK_PAYLOAD {
            return self.write_single_block(data, false);
        }

        let mut leaf_bids = Vec::new();
        for chunk in data.chunks(MAX_BLOCK_PAYLOAD) {
            let bid = self.write_single_block(chunk, false)?;
            leaf_bids.push(bid);
        }

        let total_len = u32::try_from(data.len())
            .map_err(|_| PstError::InvalidOperation("data stream exceeds 4 GiB"))?;

        if leaf_bids.len() <= MAX_XBLOCK_ENTRIES {
            let xblock_bytes = serialize_xblock(1, total_len, &leaf_bids);
            return self.write_single_block(&xblock_bytes, true);
        }

        let mut xblock_bids = Vec::new();
        for chunk in leaf_bids.chunks(MAX_XBLOCK_ENTRIES) {
            let chunk_total: u32 = chunk
                .iter()
                .map(|b| {
                    self.bbt
                        .get(&normalize_bid(*b))
                        .map(|e| e.cb as u32)
                        .unwrap_or(0)
                })
                .sum();
            let xb = serialize_xblock(1, chunk_total, chunk);
            xblock_bids.push(self.write_single_block(&xb, true)?);
        }
        let xxblock_bytes = serialize_xblock(2, total_len, &xblock_bids);
        self.write_single_block(&xxblock_bytes, true)
    }

    /// Streams `len` bytes directly from `src` (`RimRead`) into NDB blocks using a fixed
    /// `8176`-byte scratch buffer (no full-blob allocation in RAM).
    pub fn write_data_tree_from_reader<R: RimRead + ?Sized>(
        &mut self,
        src: &mut R,
        len: u64,
    ) -> PstResult<u64> {
        if len == 0 {
            return Ok(0);
        }
        let total_len = u32::try_from(len)
            .map_err(|_| PstError::InvalidOperation("data stream exceeds 4 GiB"))?;
        let mut buf = [0u8; MAX_BLOCK_PAYLOAD];

        if len <= MAX_BLOCK_PAYLOAD as u64 {
            let n = len as usize;
            src.read_at(0, &mut buf[..n])?;
            return self.write_single_block(&buf[..n], false);
        }

        let mut leaf_bids = Vec::new();
        let mut off = 0u64;
        while off < len {
            let n = (len - off).min(MAX_BLOCK_PAYLOAD as u64) as usize;
            src.read_at(off, &mut buf[..n])?;
            let bid = self.write_single_block(&buf[..n], false)?;
            leaf_bids.push(bid);
            off += n as u64;
        }

        if leaf_bids.len() <= MAX_XBLOCK_ENTRIES {
            let xblock_bytes = serialize_xblock(1, total_len, &leaf_bids);
            return self.write_single_block(&xblock_bytes, true);
        }

        let mut xblock_bids = Vec::new();
        for chunk in leaf_bids.chunks(MAX_XBLOCK_ENTRIES) {
            let chunk_total: u32 = chunk
                .iter()
                .map(|b| {
                    self.bbt
                        .get(&normalize_bid(*b))
                        .map(|e| e.cb as u32)
                        .unwrap_or(0)
                })
                .sum();
            let xb = serialize_xblock(1, chunk_total, chunk);
            xblock_bids.push(self.write_single_block(&xb, true)?);
        }
        let xxblock_bytes = serialize_xblock(2, total_len, &xblock_bids);
        self.write_single_block(&xxblock_bytes, true)
    }

    /// Writes explicit per-block payloads (preserving exact block boundaries for multi-block HN / TC row matrices).
    pub fn write_data_blocks(&mut self, blocks: &[Vec<u8>]) -> PstResult<u64> {
        if blocks.is_empty() {
            return Ok(0);
        }
        if blocks.len() == 1 {
            return self.write_single_block(&blocks[0], false);
        }
        let mut leaf_bids = Vec::with_capacity(blocks.len());
        let mut total_len = 0u32;
        let last_idx = blocks.len() - 1;
        for (i, blk) in blocks.iter().enumerate() {
            if i < last_idx && blk.len() != MAX_BLOCK_PAYLOAD {
                return Err(PstError::InvalidOperation(
                    "non-final XBLOCK leaf block must be exact MAX_BLOCK_PAYLOAD (8176) bytes",
                ));
            }
            let bid = self.write_single_block(blk, false)?;
            leaf_bids.push(bid);
            total_len = total_len
                .checked_add(blk.len() as u32)
                .ok_or(PstError::InvalidOperation("data stream exceeds 4 GiB"))?;
        }
        if leaf_bids.len() <= MAX_XBLOCK_ENTRIES {
            let xb = serialize_xblock(1, total_len, &leaf_bids);
            return self.write_single_block(&xb, true);
        }
        let mut xblock_bids = Vec::new();
        for chunk in leaf_bids.chunks(MAX_XBLOCK_ENTRIES) {
            let chunk_total: u32 = chunk
                .iter()
                .map(|b| {
                    self.bbt
                        .get(&normalize_bid(*b))
                        .map(|e| e.cb as u32)
                        .unwrap_or(0)
                })
                .sum();
            let xb = serialize_xblock(1, chunk_total, chunk);
            xblock_bids.push(self.write_single_block(&xb, true)?);
        }
        let xx = serialize_xblock(2, total_len, &xblock_bids);
        self.write_single_block(&xx, true)
    }

    /// Writes a subnode tree (`SLBLOCK` or `SIBLOCK` + `SLBLOCK`s) from a map of `SlEntry`.
    /// Returns the root `bidSub` (`0` if empty).
    pub fn write_subnodes(&mut self, subnodes: &BTreeMap<u32, SlEntry>) -> PstResult<u64> {
        if subnodes.is_empty() {
            return Ok(0);
        }
        let entries: Vec<SlEntry> = subnodes.values().copied().collect();
        if entries.len() <= MAX_SLBLOCK_ENTRIES {
            let sl = serialize_slblock(&entries);
            return self.write_single_block(&sl, true);
        }
        let mut si_entries = Vec::new();
        for chunk in entries.chunks(MAX_SLBLOCK_ENTRIES) {
            let sl = serialize_slblock(chunk);
            let bid = self.write_single_block(&sl, true)?;
            si_entries.push(crate::ndb::block::SiEntry {
                nid: chunk[0].nid,
                bid,
            });
        }
        let si = serialize_siblock(&si_entries);
        self.write_single_block(&si, true)
    }

    /// Creates or replaces a node in the NBT with the given `data`, `subnodes`, and `nid_parent`.
    pub fn put_node(
        &mut self,
        nid: u32,
        nid_parent: u32,
        data: &[u8],
        subnodes: &BTreeMap<u32, SlEntry>,
    ) -> PstResult<NbtEntry> {
        let bid_data = self.write_data_tree(data)?;
        let bid_sub = self.write_subnodes(subnodes)?;
        let entry = NbtEntry {
            nid,
            bid_data,
            bid_sub,
            nid_parent,
        };
        self.nbt.insert(nid, entry);
        self.dirty = true;
        Ok(entry)
    }

    /// Inserts or updates a raw `NbtEntry` directly, garbage-collecting any replaced blocks
    /// from BBT and AMap so no orphan blocks remain for `scanpst.exe`.
    pub fn put_node_raw(&mut self, entry: NbtEntry) {
        self.record_nid_high_water(entry.nid);
        if let Some(old) = self.nbt.insert(entry.nid, entry) {
            if old.bid_data != 0 && old.bid_data != entry.bid_data {
                self.release_data_tree(old.bid_data, 0);
            }
            if old.bid_sub != 0 && old.bid_sub != entry.bid_sub {
                self.release_subnode_tree(old.bid_sub, 0);
            }
        }
        self.dirty = true;
    }

    /// Removes a node from the NBT and releases its owned data and subnode blocks.
    pub fn remove_node(&mut self, nid: u32) -> Option<NbtEntry> {
        let old = self.nbt.remove(&nid)?;
        if old.bid_data != 0 {
            self.release_data_tree(old.bid_data, 0);
        }
        if old.bid_sub != 0 {
            self.release_subnode_tree(old.bid_sub, 0);
        }
        self.dirty = true;
        Some(old)
    }

    fn release_single_block(&mut self, bid: u64) {
        let key = normalize_bid(bid);
        let should_free = if let Some(e) = self.bbt.get_mut(&key) {
            if e.c_ref <= 2 {
                true
            } else {
                e.c_ref -= 1;
                false
            }
        } else {
            false
        };
        if should_free && let Some(removed) = self.bbt.remove(&key) {
            let disk_size = block_disk_size(removed.cb as usize);
            // Defer AMap release until after the new Header is durably committed (true CoW)
            self.deferred_free_regions
                .push((removed.bref.ib, disk_size));
        }
    }

    fn release_data_tree(&mut self, bid: u64, depth: u8) {
        if bid == 0 || depth > 4 {
            return;
        }
        if is_internal_bid(bid) {
            let key = normalize_bid(bid);
            if let Some(&bbt_entry) = self.bbt.get(&key)
                && let Ok(raw) = read_raw_block(
                    self.io,
                    bbt_entry.bref.ib,
                    bbt_entry.cb,
                    bid,
                    self.header.b_crypt_method,
                    PstFormat::Unicode23,
                )
                && let Ok((_lvl, _tot, children)) = parse_xblock(&raw)
            {
                for child in children {
                    self.release_data_tree(child, depth + 1);
                }
            }
        }
        self.release_single_block(bid);
    }

    fn release_subnode_tree(&mut self, bid: u64, depth: u8) {
        if bid == 0 || depth > 4 {
            return;
        }
        let key = normalize_bid(bid);
        if let Some(&bbt_entry) = self.bbt.get(&key)
            && let Ok(raw) = read_raw_block(
                self.io,
                bbt_entry.bref.ib,
                bbt_entry.cb,
                bid,
                self.header.b_crypt_method,
                PstFormat::Unicode23,
            )
            && let Ok(sb) = parse_subnode_block(&raw)
        {
            match sb {
                SubnodeBlock::Leaf(entries) => {
                    for e in entries {
                        self.release_data_tree(e.bid_data, 0);
                        self.release_subnode_tree(e.bid_sub, depth + 1);
                    }
                }
                SubnodeBlock::Intermediate(entries) => {
                    for e in entries {
                        self.release_subnode_tree(e.bid, depth + 1);
                    }
                }
            }
        }
        self.release_single_block(bid);
    }

    /// Flushes all pending changes with Copy-on-Write crash safety:
    /// 1. Writes new balanced BBT and NBT trees onto disjoint offsets (never overwriting old roots).
    /// 2. Frees previous B-Tree pages in AMap only *after* new trees are written.
    /// 3. Flushes all dirty AMap/PMap/FMap/FPMap pages.
    /// 4. Updates `ROOT` (`ibFileEof`, `ibAMapLast`, `cbAMapFree`, `brefNBT`, `brefBBT`, `fAMapValid = 2`)
    ///    and atomically commits the Header with recomputed `dwCRCPartial` and `dwCRCFull`.
    pub fn flush(&mut self) -> PstResult<()> {
        if !self.dirty {
            return Ok(());
        }

        // Ensure storage covers current AMap before writing new B-Tree pages
        let eof = self.amap.file_eof();
        if self.io.total_size().unwrap_or(0) < eof {
            self.io.write_at(eof - 1, &[0])?;
        }

        // Write new BBT/NBT trees while old B-Tree pages are STILL marked allocated (true CoW)
        let bref_bbt = write_bbt(self.io, &mut self.header, &mut self.amap, &self.bbt)?;
        let bref_nbt = write_nbt(self.io, &mut self.header, &mut self.amap, &self.nbt)?;

        // Collect the new B-Tree pages so a subsequent flush can reclaim them
        let mut new_pages =
            collect_btree_page_offsets(self.io, bref_bbt, PTYPE_BBT, PstFormat::Unicode23)?;
        new_pages.extend(collect_btree_page_offsets(
            self.io,
            bref_nbt,
            PTYPE_NBT,
            PstFormat::Unicode23,
        )?);

        // Flush all AMap/PMap/FMap/FPMap pages BEFORE header commit while old roots & blocks
        // remain marked allocated (so a crash before header commit leaves the old snapshot 100% intact).
        self.amap.flush(self.io)?;

        // Update inline HEADER.rgbFM and ROOT, then atomically commit Header
        self.header.rgb_fm = self.amap.build_header_rgb_fm();
        self.header.root.ib_file_eof = self.amap.file_eof();
        self.header.root.ib_amap_last = self.amap.ib_amap_last();
        self.header.root.cb_amap_free = self.amap.total_free_bytes();
        self.header.root.cb_pmap_free = 0;
        self.header.root.bref_nbt = bref_nbt;
        self.header.root.bref_bbt = bref_bbt;
        self.header.root.f_amap_valid = VALID_AMAP2;

        self.header.write_to(self.io)?;
        self.io.flush()?;

        // Only AFTER the new Header is durably committed, reclaim old B-Tree pages & released blocks
        // in AMap for subsequent transactions.
        let old_pages = core::mem::replace(&mut self.old_btree_pages, new_pages);
        for ib in old_pages {
            self.amap.free_region(ib, AMAP_PAGE_SIZE);
        }
        for (ib, sz) in core::mem::take(&mut self.deferred_free_regions) {
            self.amap.free_region(ib, sz);
        }

        self.dirty = false;
        Ok(())
    }
}

fn read_data_tree_impl<R: RimRead + ?Sized>(
    io: &mut R,
    bbt: &BTreeMap<u64, BbtEntry>,
    crypt: CryptMethod,
    format: PstFormat,
    bid: u64,
    depth: u8,
) -> PstResult<Vec<u8>> {
    if depth > 4 {
        return Err(PstError::Corrupted("XBLOCK nesting too deep"));
    }
    let key = normalize_bid(bid);
    let bbt_entry = bbt.get(&key).ok_or(PstError::NotFound("BID in BBT"))?;
    let raw = read_raw_block(io, bbt_entry.bref.ib, bbt_entry.cb, bid, crypt, format)?;

    if !is_internal_bid(bid) {
        return Ok(raw);
    }

    let (_c_level, lcb_total, child_bids) = parse_xblock_for(&raw, format)?;
    // Cap initial pre-allocation to avoid OOM on corrupted lcbTotal headers
    let mut out = Vec::with_capacity((lcb_total as usize).min(1024 * 1024));
    for child_bid in child_bids {
        if child_bid == 0 {
            continue;
        }
        let chunk = read_data_tree_impl(io, bbt, crypt, format, child_bid, depth + 1)?;
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn read_data_blocks_impl<R: RimRead + ?Sized>(
    io: &mut R,
    bbt: &BTreeMap<u64, BbtEntry>,
    crypt: CryptMethod,
    format: PstFormat,
    bid: u64,
    out: &mut Vec<Vec<u8>>,
    depth: u8,
) -> PstResult<()> {
    if depth > 4 {
        return Err(PstError::Corrupted("XBLOCK nesting too deep"));
    }
    let key = normalize_bid(bid);
    let bbt_entry = bbt.get(&key).ok_or(PstError::NotFound("BID in BBT"))?;
    let raw = read_raw_block(io, bbt_entry.bref.ib, bbt_entry.cb, bid, crypt, format)?;

    if !is_internal_bid(bid) {
        out.push(raw);
        return Ok(());
    }

    let (_c_level, _lcb_total, child_bids) = parse_xblock_for(&raw, format)?;
    for child_bid in child_bids {
        if child_bid == 0 {
            continue;
        }
        read_data_blocks_impl(io, bbt, crypt, format, child_bid, out, depth + 1)?;
    }
    Ok(())
}

fn read_subnodes_impl<R: RimRead + ?Sized>(
    io: &mut R,
    bbt: &BTreeMap<u64, BbtEntry>,
    crypt: CryptMethod,
    format: PstFormat,
    bid: u64,
    out: &mut BTreeMap<u32, SlEntry>,
    depth: u8,
) -> PstResult<()> {
    if depth > 4 {
        return Err(PstError::Corrupted("subnode tree nesting too deep"));
    }
    let key = normalize_bid(bid);
    let bbt_entry = bbt
        .get(&key)
        .ok_or(PstError::NotFound("subnode BID in BBT"))?;
    let raw = read_raw_block(io, bbt_entry.bref.ib, bbt_entry.cb, bid, crypt, format)?;

    match parse_subnode_block_for(&raw, format)? {
        SubnodeBlock::Leaf(entries) => {
            for e in entries {
                out.insert(e.nid, e);
            }
        }
        SubnodeBlock::Intermediate(entries) => {
            for e in entries {
                read_subnodes_impl(io, bbt, crypt, format, e.bid, out, depth + 1)?;
            }
        }
    }
    Ok(())
}
