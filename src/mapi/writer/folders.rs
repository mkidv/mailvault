// SPDX-License-Identifier: MIT

//! Folder creation, hierarchy synchronization, deletion, and PC/TC node helpers.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use crate::error::{PstError, PstResult};
use crate::ltp::{
    PT_BOOLEAN, PT_LONG, PT_UNICODE, PropertyContext, TableContext, TcRow, encode_utf16le,
};
use crate::mapi::props::*;
use crate::mapi::types::FolderInfo;
use crate::ndb::NbtEntry;
use rimio::RimIO;

use super::MapiStoreMut;
use super::columns::{assoc_table_columns, contents_table_columns, hierarchy_table_columns};

impl<IO: RimIO + ?Sized> MapiStoreMut<'_, IO> {
    /// Creates a subfolder under `parent_nid` (or returns the existing subfolder NID).
    pub fn create_folder(&mut self, parent_nid: u32, name: &str) -> PstResult<u32> {
        if let Some(existing) = self.find_subfolder(parent_nid, name)? {
            return Ok(existing);
        }
        let nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_FOLDER);
        self.write_empty_folder(nid, parent_nid, name, Some("IPF.Note"))?;
        self.add_folder_to_parent_hierarchy(parent_nid, nid, name, Some("IPF.Note"))?;
        Ok(nid)
    }

    /// Ensures a nested folder path like `"Archive/2025/Q1"` exists under `IPM_SUBTREE`.
    pub fn ensure_folder_path(&mut self, path: &str) -> PstResult<u32> {
        let mut current = self.ipm_subtree_nid;
        for segment in path.split(['/', '\\']).filter(|s| !s.is_empty()) {
            current = self.create_folder(current, segment)?;
        }
        Ok(current)
    }

    /// Looks up a direct child folder of `parent_nid` by case-insensitive display name.
    pub fn find_subfolder(&mut self, parent_nid: u32, name: &str) -> PstResult<Option<u32>> {
        let hier_nid = folder_hierarchy_nid(parent_nid);
        let Some(&hier_entry) = self.ndb.nbt.get(&hier_nid) else {
            return Ok(None);
        };
        if hier_entry.bid_data == 0 {
            return Ok(None);
        }
        let tc =
            TableContext::read_from_store(&mut self.ndb, hier_entry.bid_data, hier_entry.bid_sub)?;
        for row in tc.rows {
            if let Some(raw) = row.cols.get(&PR_DISPLAY_NAME)
                && let Some(disp) = crate::ltp::decode_prop_string(raw.prop_type, &raw.data)
                && disp.eq_ignore_ascii_case(name)
            {
                return Ok(Some(row.row_id));
            }
        }
        Ok(None)
    }

    /// Recursively deletes a folder and all its subfolders and messages, freeing all NDB blocks.
    pub fn delete_folder(&mut self, folder_nid: u32) -> PstResult<bool> {
        if folder_nid == NID_ROOT_FOLDER || folder_nid == self.ipm_subtree_nid {
            return Err(PstError::InvalidOperation(
                "cannot delete root or IPM_SUBTREE folder",
            ));
        }
        let Some(&folder_entry) = self.ndb.nbt.get(&folder_nid) else {
            return Ok(false);
        };
        let parent_nid = folder_entry.nid_parent;

        let hier_nid = folder_hierarchy_nid(folder_nid);
        if let Some(&he) = self.ndb.nbt.get(&hier_nid)
            && he.bid_data != 0
            && let Ok(htc) = TableContext::read_from_store(&mut self.ndb, he.bid_data, he.bid_sub)
        {
            let child_nids: Vec<u32> = htc.rows.iter().map(|r| r.row_id).collect();
            for cid in child_nids {
                self.delete_folder(cid)?;
            }
        }

        let contents_nid = folder_contents_nid(folder_nid);
        if let Some(&ce) = self.ndb.nbt.get(&contents_nid)
            && ce.bid_data != 0
            && let Ok(ctc) = TableContext::read_from_store(&mut self.ndb, ce.bid_data, ce.bid_sub)
        {
            for row in ctc.rows {
                self.ndb.remove_node(row.row_id);
            }
        }

        self.ndb.remove_node(hier_nid);
        self.ndb.remove_node(contents_nid);
        self.ndb.remove_node(folder_assoc_contents_nid(folder_nid));
        self.ndb.remove_node(folder_nid);

        let parent_hier_nid = folder_hierarchy_nid(parent_nid);
        if let Some(&phe) = self.ndb.nbt.get(&parent_hier_nid)
            && let Ok(mut ptc) =
                TableContext::read_from_store(&mut self.ndb, phe.bid_data, phe.bid_sub)
        {
            ptc.rows.retain(|r| r.row_id != folder_nid);
            let still_has_subs = !ptc.rows.is_empty();
            self.write_tc_node(parent_hier_nid, &ptc)?;

            if let Some(&pe) = self.ndb.nbt.get(&parent_nid)
                && let Ok(mut ppc) =
                    PropertyContext::read_from_store(&mut self.ndb, pe.bid_data, pe.bid_sub)
            {
                ppc.set(PR_SUBFOLDERS, PT_BOOLEAN, vec![u8::from(still_has_subs)]);
                self.write_pc_node(parent_nid, pe.nid_parent, &ppc)?;
            }
        }

        Ok(true)
    }

    /// Reads folder info from the live `NdbStore`.
    pub fn read_folder_info(&mut self, folder_nid: u32) -> PstResult<FolderInfo> {
        let entry = *self
            .ndb
            .nbt
            .get(&folder_nid)
            .ok_or(PstError::NotFound("folder NID"))?;
        let pc = PropertyContext::read_from_store(&mut self.ndb, entry.bid_data, entry.bid_sub)?;
        Ok(FolderInfo {
            nid: folder_nid,
            parent_nid: entry.nid_parent,
            display_name: pc.get_string(PR_DISPLAY_NAME).unwrap_or_default(),
            container_class: pc.get_string(PR_CONTAINER_CLASS),
            content_count: pc.get_u32(PR_CONTENT_COUNT).unwrap_or(0),
            unread_count: pc.get_u32(PR_CONTENT_UNREAD).unwrap_or(0),
            has_subfolders: pc.get_bool(PR_SUBFOLDERS).unwrap_or(false),
        })
    }

    pub(super) fn write_pc_node(
        &mut self,
        nid: u32,
        nid_parent: u32,
        pc: &PropertyContext,
    ) -> PstResult<()> {
        let mut subnodes = BTreeMap::new();
        let blocks = pc.write_to_store(&mut self.ndb, &mut subnodes)?;
        let bid_data = self.ndb.write_data_blocks(&blocks)?;
        let bid_sub = self.ndb.write_subnodes(&subnodes)?;
        self.ndb.put_node_raw(NbtEntry {
            nid,
            bid_data,
            bid_sub,
            nid_parent,
        });
        Ok(())
    }

    pub(super) fn write_tc_node(&mut self, nid: u32, tc: &TableContext) -> PstResult<()> {
        let mut subnodes = BTreeMap::new();
        let blocks = tc.write_to_store(&mut self.ndb, &mut subnodes)?;
        let bid_data = self.ndb.write_data_blocks(&blocks)?;
        let bid_sub = self.ndb.write_subnodes(&subnodes)?;
        self.ndb.put_node_raw(NbtEntry {
            nid,
            bid_data,
            bid_sub,
            nid_parent: 0,
        });
        Ok(())
    }

    pub(super) fn write_empty_folder(
        &mut self,
        folder_nid: u32,
        parent_nid: u32,
        display_name: &str,
        container_class: Option<&str>,
    ) -> PstResult<()> {
        let mut pc = PropertyContext::new();
        pc.set(PR_DISPLAY_NAME, PT_UNICODE, encode_utf16le(display_name));
        pc.set(PR_CONTENT_COUNT, PT_LONG, 0u32.to_le_bytes().to_vec());
        pc.set(PR_CONTENT_UNREAD, PT_LONG, 0u32.to_le_bytes().to_vec());
        pc.set(PR_SUBFOLDERS, PT_BOOLEAN, vec![0]);
        if let Some(cls) = container_class {
            pc.set(PR_CONTAINER_CLASS, PT_UNICODE, encode_utf16le(cls));
        }
        self.write_pc_node(folder_nid, parent_nid, &pc)?;

        self.write_tc_node(
            folder_hierarchy_nid(folder_nid),
            &TableContext::new(hierarchy_table_columns()),
        )?;
        self.write_tc_node(
            folder_contents_nid(folder_nid),
            &TableContext::new(contents_table_columns()),
        )?;
        self.write_tc_node(
            folder_assoc_contents_nid(folder_nid),
            &TableContext::new(assoc_table_columns()),
        )?;
        Ok(())
    }

    pub(super) fn add_folder_to_parent_hierarchy(
        &mut self,
        parent_nid: u32,
        child_nid: u32,
        child_name: &str,
        container_class: Option<&str>,
    ) -> PstResult<()> {
        let hier_nid = folder_hierarchy_nid(parent_nid);
        let hier_entry = *self
            .ndb
            .nbt
            .get(&hier_nid)
            .ok_or(PstError::NotFound("parent Hierarchy Table"))?;
        let mut tc =
            TableContext::read_from_store(&mut self.ndb, hier_entry.bid_data, hier_entry.bid_sub)?;
        let mut row = TcRow::new(child_nid);
        row.set(PR_LTP_ROW_ID, PT_LONG, child_nid.to_le_bytes().to_vec());
        row.set(PR_LTP_ROW_VER, PT_LONG, 1u32.to_le_bytes().to_vec());
        row.set(PR_DISPLAY_NAME, PT_UNICODE, encode_utf16le(child_name));
        row.set(PR_CONTENT_COUNT, PT_LONG, 0u32.to_le_bytes().to_vec());
        row.set(PR_CONTENT_UNREAD, PT_LONG, 0u32.to_le_bytes().to_vec());
        row.set(PR_SUBFOLDERS, PT_BOOLEAN, vec![0]);
        if let Some(cls) = container_class {
            row.set(PR_CONTAINER_CLASS, PT_UNICODE, encode_utf16le(cls));
        }
        tc.rows.push(row);
        self.write_tc_node(hier_nid, &tc)?;

        let parent_entry = *self
            .ndb
            .nbt
            .get(&parent_nid)
            .ok_or(PstError::NotFound("parent folder NID"))?;
        let mut parent_pc = PropertyContext::read_from_store(
            &mut self.ndb,
            parent_entry.bid_data,
            parent_entry.bid_sub,
        )?;
        parent_pc.set(PR_SUBFOLDERS, PT_BOOLEAN, vec![1]);
        self.write_pc_node(parent_nid, parent_entry.nid_parent, &parent_pc)?;

        if parent_entry.nid_parent != 0 && parent_entry.nid_parent != parent_nid {
            let gp_hier_nid = folder_hierarchy_nid(parent_entry.nid_parent);
            if let Some(&gp_entry) = self.ndb.nbt.get(&gp_hier_nid)
                && let Ok(mut gp_tc) = TableContext::read_from_store(
                    &mut self.ndb,
                    gp_entry.bid_data,
                    gp_entry.bid_sub,
                )
            {
                for r in &mut gp_tc.rows {
                    if r.row_id == parent_nid {
                        r.set(PR_SUBFOLDERS, PT_BOOLEAN, vec![1]);
                    }
                }
                self.write_tc_node(gp_hier_nid, &gp_tc)?;
            }
        }
        Ok(())
    }

    pub(super) fn adjust_folder_counts(
        &mut self,
        folder_nid: u32,
        delta_count: i64,
        delta_unread: i64,
    ) -> PstResult<()> {
        let entry = *self
            .ndb
            .nbt
            .get(&folder_nid)
            .ok_or(PstError::NotFound("folder NID"))?;
        let mut pc =
            PropertyContext::read_from_store(&mut self.ndb, entry.bid_data, entry.bid_sub)?;
        let count = (pc.get_u32(PR_CONTENT_COUNT).unwrap_or(0) as i64 + delta_count).max(0) as u32;
        let unread =
            (pc.get_u32(PR_CONTENT_UNREAD).unwrap_or(0) as i64 + delta_unread).max(0) as u32;
        pc.set(PR_CONTENT_COUNT, PT_LONG, count.to_le_bytes().to_vec());
        pc.set(PR_CONTENT_UNREAD, PT_LONG, unread.to_le_bytes().to_vec());
        self.write_pc_node(folder_nid, entry.nid_parent, &pc)?;

        if entry.nid_parent != 0 && entry.nid_parent != folder_nid {
            let parent_hier_nid = folder_hierarchy_nid(entry.nid_parent);
            if let Some(&ph_entry) = self.ndb.nbt.get(&parent_hier_nid)
                && let Ok(mut ph_tc) = TableContext::read_from_store(
                    &mut self.ndb,
                    ph_entry.bid_data,
                    ph_entry.bid_sub,
                )
            {
                for r in &mut ph_tc.rows {
                    if r.row_id == folder_nid {
                        r.set(PR_CONTENT_COUNT, PT_LONG, count.to_le_bytes().to_vec());
                        r.set(PR_CONTENT_UNREAD, PT_LONG, unread.to_le_bytes().to_vec());
                    }
                }
                self.write_tc_node(parent_hier_nid, &ph_tc)?;
            }
        }
        Ok(())
    }
}
