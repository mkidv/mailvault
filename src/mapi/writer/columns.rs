// SPDX-License-Identifier: MIT

//! Standard `[MS-PST]` Table Context column schemas and empty store initialization.

use alloc::vec::Vec;

use crate::error::PstResult;
use crate::ltp::{
    PT_BINARY, PT_LONG, PT_UNICODE, PropertyContext, TableContext, TcColDesc, TcRow, encode_utf16le,
};
use crate::mapi::props::*;
use crate::ndb::NbtEntry;
use rimio::RimIO;

use super::MapiStoreMut;

impl<IO: RimIO + ?Sized> MapiStoreMut<'_, IO> {
    pub(super) fn init_empty_store(&mut self) -> PstResult<()> {
        let ipm_nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_FOLDER);
        let inbox_nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_FOLDER);
        let outbox_nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_FOLDER);
        let sent_nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_FOLDER);
        let deleted_nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_FOLDER);
        let finder_nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_FOLDER);

        self.ipm_subtree_nid = ipm_nid;
        self.inbox_nid = Some(inbox_nid);
        self.outbox_nid = outbox_nid;
        self.sent_items_nid = sent_nid;
        self.wastebasket_nid = deleted_nid;
        self.finder_nid = finder_nid;

        // 1. Message Store (0x0021)
        let mut store_pc = PropertyContext::new();
        store_pc.set(PR_RECORD_KEY, PT_BINARY, self.record_key.to_vec());
        store_pc.set(
            PR_DISPLAY_NAME,
            PT_UNICODE,
            encode_utf16le(&self.display_name),
        );
        store_pc.set(
            PR_IPM_SUBTREE_ENTRYID,
            PT_BINARY,
            make_entry_id(&self.record_key, ipm_nid).to_vec(),
        );
        store_pc.set(
            PR_IPM_OUTBOX_ENTRYID,
            PT_BINARY,
            make_entry_id(&self.record_key, outbox_nid).to_vec(),
        );
        store_pc.set(
            PR_IPM_WASTEBASKET_ENTRYID,
            PT_BINARY,
            make_entry_id(&self.record_key, deleted_nid).to_vec(),
        );
        store_pc.set(
            PR_IPM_SENTMAIL_ENTRYID,
            PT_BINARY,
            make_entry_id(&self.record_key, sent_nid).to_vec(),
        );
        store_pc.set(
            PR_FINDER_ENTRYID,
            PT_BINARY,
            make_entry_id(&self.record_key, finder_nid).to_vec(),
        );
        store_pc.set(
            PR_VALID_FOLDER_MASK,
            PT_LONG,
            0x0000_001Fu32.to_le_bytes().to_vec(),
        );
        store_pc.set(PR_PST_PASSWORD, PT_LONG, 0u32.to_le_bytes().to_vec());
        self.write_pc_node(NID_MESSAGE_STORE, 0, &store_pc)?;

        // 2. Name-to-ID Map (0x0061)
        let mut nameid_pc = PropertyContext::new();
        nameid_pc.set(
            PR_NAMEID_BUCKET_COUNT,
            PT_LONG,
            251u32.to_le_bytes().to_vec(),
        );
        nameid_pc.set(PR_NAMEID_STREAM_GUID, PT_BINARY, Vec::new());
        nameid_pc.set(PR_NAMEID_STREAM_ENTRY, PT_BINARY, Vec::new());
        nameid_pc.set(PR_NAMEID_STREAM_STRING, PT_BINARY, Vec::new());
        self.write_pc_node(NID_NAME_TO_ID_MAP, 0, &nameid_pc)?;

        // 3. Search infrastructure nodes
        for &raw_nid in &[
            NID_SEARCH_MANAGEMENT_QUEUE,
            NID_SEARCH_ACTIVITY_LIST,
            0x0EC1,
            0x0EE1,
            0x0F21,
        ] {
            self.ndb.put_node_raw(NbtEntry {
                nid: raw_nid,
                bid_data: 0,
                bid_sub: 0,
                nid_parent: 0,
            });
        }
        for &pc_nid in &[NID_SEARCH_GATHERER_QUEUE, NID_SEARCH_GATHERER_DESCRIPTOR] {
            let empty_pc = PropertyContext::new();
            self.write_pc_node(pc_nid, 0, &empty_pc)?;
        }

        // 4. System Table Context Templates & Queues
        self.write_tc_node(0x060D, &TableContext::new(hierarchy_table_columns()))?;
        self.write_tc_node(0x060E, &TableContext::new(contents_table_columns()))?;
        self.write_tc_node(0x060F, &TableContext::new(assoc_table_columns()))?;
        self.write_tc_node(
            0x0610,
            &TableContext::new(search_contents_template_columns()),
        )?;
        self.write_tc_node(0x0671, &TableContext::new(attachment_table_columns()))?;
        self.write_tc_node(0x0692, &TableContext::new(recipient_table_columns()))?;
        self.write_tc_node(
            0x06B6,
            &TableContext::new(tc_cols_from_tags(&[
                0x0E33_0014,
                0x0E37_0102,
                0x0E38_0003,
                0x67F2_0003,
                0x67F3_0003,
            ])),
        )?;
        self.write_tc_node(
            0x06D7,
            &TableContext::new(tc_cols_from_tags(&[
                0x001A_001F,
                0x0E30_0102,
                0x0E31_0102,
                0x0E33_0014,
                0x0E34_0102,
                0x0E38_0003,
                0x0E3E_0102,
                0x67F2_0003,
                0x67F3_0003,
            ])),
        )?;
        self.write_tc_node(
            0x06F8,
            &TableContext::new(tc_cols_from_tags(&[
                0x0E33_0014,
                0x3007_0040,
                0x67F2_0003,
                0x67F3_0003,
            ])),
        )?;

        // Receive Folder Table (0x062B): default message class "" -> Inbox
        let mut recv_tc = TableContext::new(tc_cols_from_tags(&[
            0x001A_001F,
            0x6605_0003,
            0x67F2_0003,
            0x67F3_0003,
        ]));
        let mut recv_row = TcRow::new(inbox_nid);
        recv_row.set(PR_LTP_ROW_ID, PT_LONG, inbox_nid.to_le_bytes().to_vec());
        recv_row.set(PR_LTP_ROW_VER, PT_LONG, 1u32.to_le_bytes().to_vec());
        recv_row.set(PR_MESSAGE_CLASS, PT_UNICODE, Vec::new());
        recv_row.set(0x6605, PT_LONG, inbox_nid.to_le_bytes().to_vec());
        recv_tc.rows.push(recv_row);
        self.write_tc_node(0x062B, &recv_tc)?;

        // Outgoing Queue Table (0x064C)
        self.write_tc_node(
            0x064C,
            &TableContext::new(tc_cols_from_tags(&[
                0x0039_0040,
                0x0E10_0003,
                0x0E14_0003,
                0x67F2_0003,
                0x67F3_0003,
            ])),
        )?;

        // 5. Root Folder (0x0122), IPM_SUBTREE, Finder, and standard folders
        self.write_empty_folder(NID_ROOT_FOLDER, NID_ROOT_FOLDER, "", None)?;
        self.write_empty_folder(ipm_nid, NID_ROOT_FOLDER, "Top of Personal Folders", None)?;
        self.add_folder_to_parent_hierarchy(
            NID_ROOT_FOLDER,
            ipm_nid,
            "Top of Personal Folders",
            None,
        )?;
        self.write_empty_folder(finder_nid, NID_ROOT_FOLDER, "Finder", None)?;
        self.add_folder_to_parent_hierarchy(NID_ROOT_FOLDER, finder_nid, "Finder", None)?;

        for (nid, name) in [
            (inbox_nid, "Inbox"),
            (outbox_nid, "Outbox"),
            (sent_nid, "Sent Items"),
            (deleted_nid, "Deleted Items"),
        ] {
            self.write_empty_folder(nid, ipm_nid, name, Some("IPF.Note"))?;
            self.add_folder_to_parent_hierarchy(ipm_nid, nid, name, Some("IPF.Note"))?;
        }

        Ok(())
    }
}

pub(super) fn tc_cols_from_tags(tags: &[u32]) -> Vec<TcColDesc> {
    tags.iter()
        .map(|&t| TcColDesc::new((t >> 16) as u16, (t & 0xFFFF) as u16))
        .collect()
}

pub(super) fn hierarchy_table_columns() -> Vec<TcColDesc> {
    tc_cols_from_tags(&[
        0x0E30_0102,
        0x0E33_0014,
        0x0E34_0102,
        0x0E38_0003,
        0x3001_001F,
        0x3602_0003,
        0x3603_0003,
        0x360A_000B,
        0x3613_001F,
        0x6635_0003,
        0x6636_0003,
        0x67F2_0003,
        0x67F3_0003,
    ])
}

pub(super) fn contents_table_columns() -> Vec<TcColDesc> {
    tc_cols_from_tags(&[
        0x0017_0003,
        0x001A_001F,
        0x0036_0003,
        0x0037_001F,
        0x0039_0040,
        0x0042_001F,
        0x0057_000B,
        0x0058_000B,
        0x0070_001F,
        0x0071_0102,
        0x0E03_001F,
        0x0E04_001F,
        0x0E06_0040,
        0x0E07_0003,
        0x0E08_0003,
        0x0E17_0003,
        0x0E1B_000B,
        0x0E30_0102,
        0x0E33_0014,
        0x0E34_0102,
        0x0E38_0003,
        0x0E3C_0102,
        0x0E3D_0102,
        0x1097_0003,
        0x3008_0040,
        0x3013_0102,
        0x65C6_0003,
        0x67F2_0003,
        0x67F3_0003,
    ])
}

pub(super) fn assoc_table_columns() -> Vec<TcColDesc> {
    tc_cols_from_tags(&[
        0x001A_001F,
        0x0E07_0003,
        0x0E17_0003,
        0x3001_001F,
        0x67F2_0003,
        0x67F3_0003,
        0x6800_001F,
        0x6803_000B,
        0x6805_1003,
        0x682F_001F,
        0x7003_0003,
        0x7004_0102,
        0x7005_0102,
        0x7006_001F,
        0x7007_0003,
    ])
}

pub(super) fn search_contents_template_columns() -> Vec<TcColDesc> {
    tc_cols_from_tags(&[
        0x0017_0003,
        0x001A_001F,
        0x0036_0003,
        0x0037_001F,
        0x0042_001F,
        0x0057_000B,
        0x0058_000B,
        0x0E03_001F,
        0x0E04_001F,
        0x0E05_001F,
        0x0E06_0040,
        0x0E07_0003,
        0x0E08_0003,
        0x0E17_0003,
        0x0E2A_000B,
        0x3008_0040,
        0x67F1_0003,
        0x67F2_0003,
        0x67F3_0003,
    ])
}

pub(super) fn recipient_table_columns() -> Vec<TcColDesc> {
    tc_cols_from_tags(&[
        0x0C15_0003,
        0x0E0F_000B,
        0x0FF9_0102,
        0x0FFE_0003,
        0x0FFF_0102,
        0x3001_001F,
        0x3002_001F,
        0x3003_001F,
        0x300B_0102,
        0x3900_0003,
        0x39FF_001F,
        0x3A40_000B,
        0x67F2_0003,
        0x67F3_0003,
    ])
}

pub(super) fn attachment_table_columns() -> Vec<TcColDesc> {
    tc_cols_from_tags(&[
        0x0E20_0003,
        0x0E21_0003,
        0x3704_001F,
        0x3705_0003,
        0x3707_001F,
        0x370B_0003,
        0x370E_001F,
        0x67F2_0003,
        0x67F3_0003,
    ])
}
