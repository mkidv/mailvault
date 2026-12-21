// SPDX-License-Identifier: MIT

//! `PstChecker`: Standalone `[MS-PST]` integrity verifier producing a [`CheckReport`].

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::error::PstResult;
use crate::ltp::{PropertyContext, TableContext};
use crate::mapi::props::*;
use crate::ndb::NdbReader;
use crate::ndb::amap::{
    AMapManager, PTYPE_AMAP, PTYPE_FMAP, PTYPE_FPMAP, amap_has_fmap, amap_has_fpmap,
    verify_map_page,
};
use crate::ndb::block::{
    BTYPE_XBLOCK, block_disk_size_for, is_internal_bid, normalize_bid, parse_xblock, read_raw_block,
};
use crate::ndb::btree::{BbtEntry, NbtEntry, load_bbt, load_nbt};
use crate::ndb::header::{PstFormat, PstHeader, VALID_AMAP2};
use rimio::RimRead;

/// Severity level of an integrity finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckSeverity {
    Info,
    Warning,
    Error,
}

/// Single diagnostic finding emitted by [`PstChecker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckFinding {
    pub severity: CheckSeverity,
    pub code: &'static str,
    pub message: &'static str,
}

impl CheckFinding {
    pub const fn err(code: &'static str, message: &'static str) -> Self {
        Self {
            severity: CheckSeverity::Error,
            code,
            message,
        }
    }

    pub const fn warn(code: &'static str, message: &'static str) -> Self {
        Self {
            severity: CheckSeverity::Warning,
            code,
            message,
        }
    }
}

/// Full integrity verification report returned by [`PstChecker::check`].
#[derive(Debug, Clone, Default)]
pub struct CheckReport {
    pub findings: Vec<CheckFinding>,
}

impl CheckReport {
    pub fn push(&mut self, finding: CheckFinding) {
        self.findings.push(finding);
    }

    pub fn has_errors(&self) -> bool {
        self.findings
            .iter()
            .any(|f| f.severity == CheckSeverity::Error)
    }

    pub fn error_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == CheckSeverity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == CheckSeverity::Warning)
            .count()
    }

    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }
}

/// Configuration options for [`PstChecker`].
#[derive(Debug, Clone)]
pub struct PstCheckerOptions {
    /// Verify CRC-32, `wSig`, and `XBLOCK` invariants of every data block in the BBT.
    pub verify_blocks: bool,
    /// Verify every folder PC/TC and every message PC/subnodes in the store.
    pub verify_messages: bool,
}

impl Default for PstCheckerOptions {
    fn default() -> Self {
        Self {
            verify_blocks: true,
            verify_messages: true,
        }
    }
}

impl PstCheckerOptions {
    /// Full verification (header, AMap/FMap/FPMap, BBT/NBT, every block CRC & XBLOCK, every message).
    pub fn full() -> Self {
        Self::default()
    }

    /// Fast structural verification (header, maps, BBT/NBT, cross-references; skips per-block & per-message scans).
    pub fn fast() -> Self {
        Self {
            verify_blocks: false,
            verify_messages: false,
        }
    }
}

/// Full `[MS-PST]` integrity verifier over any `RimRead` storage (`.pst` v23 & `.ost` v36).
pub struct PstChecker<'a, R: RimRead + ?Sized> {
    io: &'a mut R,
    header: Option<PstHeader>,
    format: Option<PstFormat>,
    amap: Option<AMapManager>,
    bbt: Option<BTreeMap<u64, BbtEntry>>,
    nbt: Option<BTreeMap<u32, NbtEntry>>,
}

impl<'a, R: RimRead + ?Sized> PstChecker<'a, R> {
    pub fn new(io: &'a mut R) -> Self {
        Self {
            io,
            header: None,
            format: None,
            amap: None,
            bbt: None,
            nbt: None,
        }
    }

    /// Runs the full verification pipeline with `opt` and returns a [`CheckReport`].
    pub fn check(&mut self, opt: &PstCheckerOptions) -> PstResult<CheckReport> {
        let mut rep = CheckReport::default();
        self.check_header(&mut rep);
        self.check_maps(&mut rep);
        self.check_btrees(&mut rep);
        self.check_root(&mut rep);
        self.check_cross_references(&mut rep);
        self.check_content(opt, &mut rep);
        Ok(rep)
    }

    /// Convenience helper running [`PstCheckerOptions::full`].
    pub fn check_full(&mut self) -> PstResult<CheckReport> {
        self.check(&PstCheckerOptions::full())
    }

    fn check_header(&mut self, rep: &mut CheckReport) {
        let header = match PstHeader::read_from(self.io) {
            Ok(h) => h,
            Err(_) => {
                rep.push(CheckFinding::err(
                    "PST.HEADER",
                    "Invalid PST/OST header, magic, sentinel, or CRC-32 mismatch",
                ));
                return;
            }
        };

        let format = match header.format() {
            Ok(f) => f,
            Err(_) => {
                rep.push(CheckFinding::err(
                    "PST.VERSION",
                    "Unsupported PST/OST wVer (expected Unicode v23..35 or OST 2013+ v36)",
                ));
                return;
            }
        };

        if format == PstFormat::Unicode23 && header.root.f_amap_valid != VALID_AMAP2 {
            rep.push(CheckFinding::warn(
                "PST.AMAP_VALID",
                "ROOT.fAMapValid is not VALID_AMAP2 (0x02)",
            ));
        }

        if let Ok(actual_size) = self.io.total_size()
            && header.root.ib_file_eof > actual_size
        {
            rep.push(CheckFinding::err(
                "PST.EOF",
                "Header ROOT.ibFileEof exceeds actual backing storage size",
            ));
        }

        self.header = Some(header);
        self.format = Some(format);
    }

    fn check_maps(&mut self, rep: &mut CheckReport) {
        let (Some(header), Some(format)) = (&self.header, self.format) else {
            return;
        };

        if format == PstFormat::Unicode23 {
            match AMapManager::load(self.io, header.root.ib_file_eof) {
                Ok(amap) => {
                    if header.root.ib_amap_last != amap.ib_amap_last() {
                        rep.push(CheckFinding::err(
                            "PST.AMAP_LAST",
                            "Header ROOT.ibAMapLast does not match last AMap page offset",
                        ));
                    }
                    let pages = amap.pages();
                    for (k, page) in pages.iter().enumerate() {
                        if amap_has_fmap(k) {
                            let fmap_ib = page.ib + (2 * crate::ndb::AMAP_PAGE_SIZE) as u64;
                            if verify_map_page(self.io, fmap_ib, PTYPE_FMAP).is_err() {
                                rep.push(CheckFinding::err(
                                    "PST.FMAP",
                                    "External FMap page (0x82) is missing or has invalid CRC",
                                ));
                                break;
                            }
                        }
                        if amap_has_fpmap(k) {
                            let fpmap_ib = page.ib + (3 * crate::ndb::AMAP_PAGE_SIZE) as u64;
                            if verify_map_page(self.io, fpmap_ib, PTYPE_FPMAP).is_err() {
                                rep.push(CheckFinding::err(
                                    "PST.FPMAP",
                                    "External FPMap page (0x85) is missing or has invalid CRC",
                                ));
                                break;
                            }
                        }
                    }
                    self.amap = Some(amap);
                }
                Err(_) => {
                    rep.push(CheckFinding::err(
                        "PST.AMAP",
                        "Failed to load or verify AMap pages (invalid ptype or CRC)",
                    ));
                }
            }
        } else if format == PstFormat::Ost2013 {
            let mut page = alloc::vec![0u8; 4096];
            let amap_ib = header.root.ib_amap_last;
            if amap_ib == 0
                || self.io.read_at(amap_ib, &mut page).is_err()
                || page[4072] != PTYPE_AMAP
                || page[4073] != PTYPE_AMAP
            {
                rep.push(CheckFinding::err(
                    "PST.AMAP_V36",
                    "Invalid OST 2013+ (v36) 4K AMap page trailer",
                ));
            }
        }
    }

    fn check_btrees(&mut self, rep: &mut CheckReport) {
        let (Some(header), Some(format)) = (&self.header, self.format) else {
            return;
        };

        match load_bbt(self.io, header.root.bref_bbt, format) {
            Ok(bbt) => self.bbt = Some(bbt),
            Err(_) => rep.push(CheckFinding::err(
                "PST.BBT",
                "Block B-Tree (BBT) is corrupted or has invalid page trailer/CRC",
            )),
        }

        match load_nbt(self.io, header.root.bref_nbt, format) {
            Ok(nbt) => self.nbt = Some(nbt),
            Err(_) => rep.push(CheckFinding::err(
                "PST.NBT",
                "Node B-Tree (NBT) is corrupted or has invalid page trailer/CRC",
            )),
        }
    }

    fn check_root(&mut self, rep: &mut CheckReport) {
        let (Some(nbt), Some(_bbt)) = (&self.nbt, &self.bbt) else {
            return;
        };

        for (nid, code, msg) in [
            (
                NID_MESSAGE_STORE,
                "PST.STORE_NODE",
                "Missing mandatory NID_MESSAGE_STORE (0x0021)",
            ),
            (
                NID_NAME_TO_ID_MAP,
                "PST.NAMEID_NODE",
                "Missing mandatory NID_NAME_TO_ID_MAP (0x0061)",
            ),
            (
                NID_ROOT_FOLDER,
                "PST.ROOT_FOLDER",
                "Missing mandatory NID_ROOT_FOLDER (0x0122)",
            ),
        ] {
            if !nbt.contains_key(&nid) {
                rep.push(CheckFinding::err(code, msg));
            }
        }

        if let Ok(mut ndb) = NdbReader::open(self.io)
            && let Some(&store_entry) = ndb.get_node(NID_MESSAGE_STORE)
        {
            match PropertyContext::read_from_reader(
                &mut ndb,
                store_entry.bid_data,
                store_entry.bid_sub,
            ) {
                Ok(pc) => {
                    if pc.get_binary(PR_RECORD_KEY).is_none() {
                        rep.push(CheckFinding::err(
                            "PST.RECORD_KEY",
                            "Message Store is missing PR_RECORD_KEY (0x0FF9)",
                        ));
                    }
                    if let Some(sub_eid) = pc.get_binary(PR_IPM_SUBTREE_ENTRYID) {
                        if let Some(sub_nid) = entry_id_nid(sub_eid) {
                            if ndb.get_node(sub_nid).is_none() {
                                rep.push(CheckFinding::err(
                                    "PST.IPM_SUBTREE",
                                    "PR_IPM_SUBTREE_ENTRYID points to a non-existent folder NID",
                                ));
                            }
                        } else {
                            rep.push(CheckFinding::err(
                                "PST.IPM_SUBTREE",
                                "PR_IPM_SUBTREE_ENTRYID is malformed (< 24 bytes)",
                            ));
                        }
                    } else if self.format == Some(PstFormat::Unicode23) {
                        rep.push(CheckFinding::err(
                            "PST.IPM_SUBTREE",
                            "Message Store is missing PR_IPM_SUBTREE_ENTRYID (0x35E0)",
                        ));
                    }
                }
                Err(_) => rep.push(CheckFinding::err(
                    "PST.STORE_PC",
                    "Failed to parse Message Store Property Context",
                )),
            }
        }
    }

    fn check_cross_references(&mut self, rep: &mut CheckReport) {
        let (Some(header), Some(format), Some(bbt), Some(nbt)) =
            (&self.header, self.format, &self.bbt, &self.nbt)
        else {
            return;
        };

        for entry in bbt.values() {
            let disk_size = block_disk_size_for(entry.cb as usize, format);
            if entry.bref.ib.saturating_add(disk_size as u64) > header.root.ib_file_eof {
                rep.push(CheckFinding::err(
                    "PST.BBT_BOUNDS",
                    "BBT block extends past ROOT.ibFileEof",
                ));
                break;
            }
            if let Some(amap) = &self.amap
                && !amap.is_range_allocated(entry.bref.ib, disk_size)
            {
                rep.push(CheckFinding::err(
                    "PST.AMAP_MISSING",
                    "BBT block range is not marked allocated in AMap",
                ));
                break;
            }
        }

        for node in nbt.values() {
            if node.bid_data != 0 && !bbt.contains_key(&normalize_bid(node.bid_data)) {
                rep.push(CheckFinding::err(
                    "PST.NBT_DATA_BID",
                    "NBT entry references a bidData not present in BBT",
                ));
                break;
            }
            if node.bid_sub != 0 && !bbt.contains_key(&normalize_bid(node.bid_sub)) {
                rep.push(CheckFinding::err(
                    "PST.NBT_SUB_BID",
                    "NBT entry references a bidSub not present in BBT",
                ));
                break;
            }
        }
    }

    fn check_content(&mut self, opt: &PstCheckerOptions, rep: &mut CheckReport) {
        let (Some(header), Some(format), Some(bbt)) = (&self.header, self.format, &self.bbt) else {
            return;
        };

        if opt.verify_blocks {
            let max_payload = format.max_block_payload();
            for entry in bbt.values() {
                let Ok(raw) = read_raw_block(
                    self.io,
                    entry.bref.ib,
                    entry.cb,
                    entry.bref.bid,
                    header.b_crypt_method,
                    format,
                ) else {
                    rep.push(CheckFinding::err(
                        "PST.BLOCK_CRC",
                        "Data block failed CRC-32, wSig, or cb trailer verification",
                    ));
                    return;
                };

                if is_internal_bid(entry.bref.bid) && raw.first() == Some(&BTYPE_XBLOCK) {
                    let Ok((c_level, lcb_total, child_bids)) = parse_xblock(&raw) else {
                        rep.push(CheckFinding::err(
                            "PST.XBLOCK_PARSE",
                            "Internal XBLOCK/XXBLOCK payload is malformed",
                        ));
                        return;
                    };
                    if c_level == 1 {
                        let mut sum = 0u32;
                        let last_i = child_bids.len().saturating_sub(1);
                        for (i, &cbid) in child_bids.iter().enumerate() {
                            let Some(child) = bbt.get(&normalize_bid(cbid)) else {
                                rep.push(CheckFinding::err(
                                    "PST.XBLOCK_REF",
                                    "XBLOCK references a child BID not present in BBT",
                                ));
                                return;
                            };
                            if format == PstFormat::Unicode23
                                && i < last_i
                                && child.cb as usize != max_payload
                            {
                                rep.push(CheckFinding::err(
                                    "PST.XBLOCK_STRIDE",
                                    "Non-final XBLOCK leaf block is smaller than max block payload",
                                ));
                                return;
                            }
                            sum = sum.saturating_add(child.cb as u32);
                        }
                        if format == PstFormat::Unicode23 && sum != lcb_total {
                            rep.push(CheckFinding::err(
                                "PST.XBLOCK_TOTAL",
                                "XBLOCK lcbTotal does not match sum of child block sizes",
                            ));
                            return;
                        }
                    }
                }
            }
        }

        if opt.verify_messages
            && let Ok(mut reader) = crate::mapi::MapiStore::open(self.io)
        {
            let folders = match reader.walk_folders() {
                Ok(f) => f,
                Err(_) => {
                    rep.push(CheckFinding::err(
                        "PST.FOLDER_WALK",
                        "Failed to traverse IPM folder hierarchy",
                    ));
                    return;
                }
            };

            for (_path, folder) in folders {
                let contents_nid = folder_contents_nid(folder.nid);
                if let Some(&ce) = reader.ndb.get_node(contents_nid)
                    && ce.bid_data != 0
                    && TableContext::read_from_reader(&mut reader.ndb, ce.bid_data, ce.bid_sub)
                        .is_err()
                {
                    rep.push(CheckFinding::err(
                        "PST.CONTENTS_TC",
                        "Failed to parse folder Contents Table",
                    ));
                    return;
                }

                if let Ok(msg_nids) = reader.list_message_nids(folder.nid) {
                    for mid in msg_nids {
                        if reader.read_message(mid).is_err() {
                            rep.push(CheckFinding::err(
                                "PST.MESSAGE",
                                "Failed to parse message PC, recipients, or attachments",
                            ));
                            return;
                        }
                    }
                }
            }
        }
    }
}
