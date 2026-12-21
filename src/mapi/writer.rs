// SPDX-License-Identifier: MIT

//! Read-Write MAPI Store (`MapiStoreMut`) supporting creation from scratch and incremental append.
//!
//! Produces 100% `[MS-PST]` v23 compliant Unicode PSTs with all mandatory Outlook Classic
//! system NIDs, folder tables, EntryIDs, counters, recipients, and attachments.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::crypt::CryptMethod;
use crate::error::{PstError, PstResult};
use crate::ltp::{
    PT_BINARY, PT_BOOLEAN, PT_LONG, PT_OBJECT, PT_SYSTIME, PT_UNICODE, PropertyContext,
    TableContext, TcColDesc, TcRow, encode_utf16le,
};
use crate::mapi::props::*;
use crate::mapi::types::{FolderInfo, MapiAttachment, MapiMessage, MapiRecipient, RecipientType};
use crate::ndb::{NbtEntry, NdbStore, SlEntry};
use rimio::RimIO;

static KEY_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generates a unique 16-byte MAPI key (`PR_RECORD_KEY` / `PR_SEARCH_KEY`) using SplitMix64.
pub fn generate_unique_key16(seed_str: &str) -> [u8; 16] {
    let mut s = KEY_COUNTER
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    // Mix FNV-1a of seed_str
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in seed_str.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    s ^= h;
    #[cfg(feature = "std")]
    {
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            s ^= d.as_nanos() as u64;
            s ^= (d.as_nanos() >> 64) as u64;
        }
        s ^= (std::process::id() as u64).rotate_left(17);
    }
    let next = |x: &mut u64| -> u64 {
        *x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let a = next(&mut s);
    let b = next(&mut s);
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&a.to_le_bytes());
    out[8..16].copy_from_slice(&b.to_le_bytes());
    out
}

/// Read-Write Unicode v23 PST MAPI Store supporting creation and incremental append.
pub struct MapiStoreMut<'a, IO: RimIO + ?Sized> {
    pub ndb: NdbStore<'a, IO>,
    pub record_key: [u8; 16],
    pub display_name: String,
    pub ipm_subtree_nid: u32,
    pub inbox_nid: Option<u32>,
    pub outbox_nid: u32,
    pub sent_items_nid: u32,
    pub wastebasket_nid: u32,
    pub finder_nid: u32,
}

impl<'a, IO: RimIO + ?Sized> MapiStoreMut<'a, IO> {
    /// Creates a brand-new, Outlook-Classic-ready Unicode v23 PST archive with a unique `PR_RECORD_KEY`.
    ///
    /// Initializes:
    /// - Message Store (`0x0021`) + Name-to-ID Map (`0x0061`) + Search stubs (`0x01E1..0x02A1`)
    /// - Root Folder (`0x0122`)
    /// - `Top of Personal Folders` (`IPM_SUBTREE`) with `Inbox`, `Outbox`, `Sent Items`, `Deleted Items`
    /// - `Finder` (Search Root)
    pub fn create(io: &'a mut IO, display_name: &str, crypt: CryptMethod) -> PstResult<Self> {
        let record_key = generate_unique_key16(display_name);
        Self::create_with_record_key(io, display_name, crypt, record_key)
    }

    /// Creates a brand-new Unicode v23 PST archive with an explicit 16-byte `PR_RECORD_KEY`.
    pub fn create_with_record_key(
        io: &'a mut IO,
        display_name: &str,
        crypt: CryptMethod,
        record_key: [u8; 16],
    ) -> PstResult<Self> {
        let ndb = NdbStore::create(io, crypt)?;
        let mut writer = Self {
            ndb,
            record_key,
            display_name: String::from(display_name),
            ipm_subtree_nid: 0,
            inbox_nid: None,
            outbox_nid: 0,
            sent_items_nid: 0,
            wastebasket_nid: 0,
            finder_nid: 0,
        };

        writer.init_empty_store()?;
        Ok(writer)
    }

    /// Opens an existing Unicode v23 PST for incremental append / modification.
    pub fn open_append(io: &'a mut IO) -> PstResult<Self> {
        let mut ndb = NdbStore::open_rw(io)?;
        let store_entry = *ndb
            .nbt
            .get(&NID_MESSAGE_STORE)
            .ok_or(PstError::NotFound("NID_MESSAGE_STORE"))?;
        let store_pc =
            PropertyContext::read_from_store(&mut ndb, store_entry.bid_data, store_entry.bid_sub)?;

        let display_name = store_pc
            .get_string(PR_DISPLAY_NAME)
            .unwrap_or_else(|| String::from("Personal Folders"));
        let mut record_key = [0u8; 16];
        if let Some(rk) = store_pc.get_binary(PR_RECORD_KEY) {
            let n = rk.len().min(16);
            record_key[..n].copy_from_slice(&rk[..n]);
        }
        let ipm_subtree_nid = store_pc
            .get_binary(PR_IPM_SUBTREE_ENTRYID)
            .and_then(entry_id_nid)
            .ok_or(PstError::NotFound("PR_IPM_SUBTREE_ENTRYID"))?;
        let wastebasket_nid = store_pc
            .get_binary(PR_IPM_WASTEBASKET_ENTRYID)
            .and_then(entry_id_nid)
            .unwrap_or(ipm_subtree_nid);
        let outbox_nid = store_pc
            .get_binary(PR_IPM_OUTBOX_ENTRYID)
            .and_then(entry_id_nid)
            .unwrap_or(ipm_subtree_nid);
        let sent_items_nid = store_pc
            .get_binary(PR_IPM_SENTMAIL_ENTRYID)
            .and_then(entry_id_nid)
            .unwrap_or(ipm_subtree_nid);
        let finder_nid = store_pc
            .get_binary(PR_FINDER_ENTRYID)
            .and_then(entry_id_nid)
            .unwrap_or(NID_ROOT_FOLDER);

        let mut writer = Self {
            ndb,
            record_key,
            display_name,
            ipm_subtree_nid,
            inbox_nid: None,
            outbox_nid,
            sent_items_nid,
            wastebasket_nid,
            finder_nid,
        };
        writer.inbox_nid = writer.find_subfolder(ipm_subtree_nid, "Inbox")?;
        Ok(writer)
    }

    /// Flushes all pending NDB blocks, B-Trees, AMap pages, and the Header.
    pub fn flush(&mut self) -> PstResult<()> {
        self.ndb.flush()
    }

    /// Creates a subfolder under `parent_nid` (or returns the existing subfolder NID if one with the same name exists).
    pub fn create_folder(&mut self, parent_nid: u32, name: &str) -> PstResult<u32> {
        if let Some(existing) = self.find_subfolder(parent_nid, name)? {
            return Ok(existing);
        }
        let nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_FOLDER);
        self.write_empty_folder(nid, parent_nid, name, Some("IPF.Note"))?;
        self.add_folder_to_parent_hierarchy(parent_nid, nid, name, Some("IPF.Note"))?;
        Ok(nid)
    }

    /// Ensures a nested folder path like `"Archive/2025/Q1"` exists under `IPM_SUBTREE` and returns its leaf NID.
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

    /// Replaces the store's `NID_NAME_TO_ID_MAP` (`0x0061`) with a Named Property map
    /// copied from a source `.ost`/`.pst` (preserves categories, flags, calendar/contact props).
    pub fn set_name_to_id_map(&mut self, pc: &PropertyContext) -> PstResult<()> {
        self.write_pc_node(NID_NAME_TO_ID_MAP, 0, pc)
    }

    /// Appends a single `MapiMessage` into `folder_nid`.
    pub fn add_message(&mut self, folder_nid: u32, msg: &MapiMessage) -> PstResult<u32> {
        let ids = self.add_messages_batch(folder_nid, core::slice::from_ref(msg))?;
        Ok(ids[0])
    }

    /// Appends a `MapiContact` (`IPM.Contact`) into `folder_nid`.
    pub fn add_contact(
        &mut self,
        folder_nid: u32,
        contact: &crate::mapi::MapiContact,
    ) -> PstResult<u32> {
        self.add_message(folder_nid, &contact.to_message())
    }

    /// Appends a `MapiAppointment` (`IPM.Appointment`) into `folder_nid`.
    pub fn add_appointment(
        &mut self,
        folder_nid: u32,
        appt: &crate::mapi::MapiAppointment,
    ) -> PstResult<u32> {
        self.add_message(folder_nid, &appt.to_message())
    }

    /// Appends a `MapiTask` (`IPM.Task`) into `folder_nid`.
    pub fn add_task(&mut self, folder_nid: u32, task: &crate::mapi::MapiTask) -> PstResult<u32> {
        self.add_message(folder_nid, &task.to_message())
    }

    /// Appends a batch of `MapiMessage`s into `folder_nid`, updating the folder's Contents Table
    /// and counters **once** for the entire batch (essential for folders with 10,000+ messages).
    pub fn add_messages_batch(
        &mut self,
        folder_nid: u32,
        messages: &[MapiMessage],
    ) -> PstResult<Vec<u32>> {
        if messages.is_empty() {
            return Ok(Vec::new());
        }

        let mut allocated_nids = Vec::with_capacity(messages.len());
        let mut rows = Vec::with_capacity(messages.len());
        let mut unread_added = 0u32;

        for msg in messages {
            let (msg_nid, row, is_unread) = self.add_message_deferred(folder_nid, msg)?;
            if is_unread {
                unread_added += 1;
            }
            allocated_nids.push(msg_nid);
            rows.push(row);
        }

        self.commit_folder_rows(folder_nid, rows, unread_added)?;
        Ok(allocated_nids)
    }

    /// Writes a single message node (properties, recipients, attachments) immediately to NDB
    /// storage and returns `(msg_nid, contents_row, is_unread)` without rewriting the folder's
    /// Contents Table yet.
    ///
    /// Pair with [`Self::commit_folder_rows`] for O(1)-RAM streaming ingestion of large folders.
    pub fn add_message_deferred(
        &mut self,
        folder_nid: u32,
        msg: &MapiMessage,
    ) -> PstResult<(u32, TcRow, bool)> {
        let msg_nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_MESSAGE);
        let (bid_data, bid_sub, row, is_unread) = self.build_message_node(msg_nid, msg, 0)?;
        self.ndb.put_node_raw(NbtEntry {
            nid: msg_nid,
            bid_data,
            bid_sub,
            nid_parent: folder_nid,
        });
        Ok((msg_nid, row, is_unread))
    }

    /// Appends deferred Contents Table rows produced by [`Self::add_message_deferred`] to
    /// `folder_nid` in a single Contents Table rewrite and updates folder counts.
    pub fn commit_folder_rows(
        &mut self,
        folder_nid: u32,
        rows: Vec<TcRow>,
        unread_added: u32,
    ) -> PstResult<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let added = rows.len() as i64;
        let contents_nid = folder_contents_nid(folder_nid);
        let contents_entry = *self
            .ndb
            .nbt
            .get(&contents_nid)
            .ok_or(PstError::NotFound("folder Contents Table"))?;
        let mut tc = TableContext::read_from_store(
            &mut self.ndb,
            contents_entry.bid_data,
            contents_entry.bid_sub,
        )?;
        tc.rows.extend(rows);

        let mut tc_subnodes = BTreeMap::new();
        let tc_blocks = tc.write_to_store(&mut self.ndb, &mut tc_subnodes)?;
        let tc_bid_data = self.ndb.write_data_blocks(&tc_blocks)?;
        let tc_bid_sub = self.ndb.write_subnodes(&tc_subnodes)?;
        self.ndb.put_node_raw(NbtEntry {
            nid: contents_nid,
            bid_data: tc_bid_data,
            bid_sub: tc_bid_sub,
            nid_parent: 0,
        });

        self.adjust_folder_counts(folder_nid, added, unread_added as i64)
    }

    /// Deletes a message from `folder_nid`, freeing its NDB blocks and updating folder counts.
    pub fn delete_message(&mut self, folder_nid: u32, message_nid: u32) -> PstResult<bool> {
        let contents_nid = folder_contents_nid(folder_nid);
        let Some(&contents_entry) = self.ndb.nbt.get(&contents_nid) else {
            return Ok(false);
        };
        let mut tc = TableContext::read_from_store(
            &mut self.ndb,
            contents_entry.bid_data,
            contents_entry.bid_sub,
        )?;
        let Some(pos) = tc.rows.iter().position(|r| r.row_id == message_nid) else {
            return Ok(false);
        };
        let removed_row = tc.rows.remove(pos);
        let was_unread = removed_row
            .get_u32(PR_MESSAGE_FLAGS)
            .map(|f| (f & MSGFLAG_READ) == 0)
            .unwrap_or(false);

        self.ndb.remove_node(message_nid);
        self.write_tc_node(contents_nid, &tc)?;
        self.adjust_folder_counts(folder_nid, -1, if was_unread { -1 } else { 0 })?;
        Ok(true)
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

        // 1. Recursively delete child folders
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

        // 2. Delete all messages in this folder
        let contents_nid = folder_contents_nid(folder_nid);
        if let Some(&ce) = self.ndb.nbt.get(&contents_nid)
            && ce.bid_data != 0
            && let Ok(ctc) = TableContext::read_from_store(&mut self.ndb, ce.bid_data, ce.bid_sub)
        {
            for row in ctc.rows {
                self.ndb.remove_node(row.row_id);
            }
        }

        // 3. Remove folder node and its 3 tables
        self.ndb.remove_node(hier_nid);
        self.ndb.remove_node(contents_nid);
        self.ndb.remove_node(folder_assoc_contents_nid(folder_nid));
        self.ndb.remove_node(folder_nid);

        // 4. Remove from parent's Hierarchy Table and update PR_SUBFOLDERS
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

    fn build_message_node(
        &mut self,
        msg_nid: u32,
        msg: &MapiMessage,
        depth: u8,
    ) -> PstResult<(u64, u64, TcRow, bool)> {
        if depth > 8 {
            return Err(PstError::Corrupted("embedded message nesting too deep"));
        }
        let has_attach = !msg.attachments.is_empty();
        let mut flags = msg.message_flags;
        if has_attach {
            flags |= MSGFLAG_HASATTACH;
        }
        let msg_size = msg.estimated_size();

        let delivery_ft = unix_secs_to_filetime(
            msg.delivery_time
                .or(msg.submit_time)
                .unwrap_or(1_700_000_000),
        );
        let submit_ft = unix_secs_to_filetime(
            msg.submit_time
                .or(msg.delivery_time)
                .unwrap_or(1_700_000_000),
        );

        let mut pc = PropertyContext::new();
        // Write extra/named properties first so standard properties take precedence if duplicated
        for (&pid, raw) in &msg.extra_props {
            pc.set(pid, raw.prop_type, raw.data.clone());
        }
        pc.set(
            PR_MESSAGE_CLASS,
            PT_UNICODE,
            encode_utf16le(&msg.message_class),
        );
        pc.set(PR_SUBJECT, PT_UNICODE, encode_utf16le(&msg.subject));
        pc.set(
            PR_NORMALIZED_SUBJECT,
            PT_UNICODE,
            encode_utf16le(&msg.subject),
        );
        pc.set(
            PR_CONVERSATION_TOPIC,
            PT_UNICODE,
            encode_utf16le(&msg.subject),
        );
        pc.set(
            PR_IMPORTANCE,
            PT_LONG,
            msg.importance.to_le_bytes().to_vec(),
        );
        pc.set(
            PR_SENSITIVITY,
            PT_LONG,
            msg.sensitivity.to_le_bytes().to_vec(),
        );
        pc.set(PR_MESSAGE_FLAGS, PT_LONG, flags.to_le_bytes().to_vec());
        pc.set(PR_MESSAGE_SIZE, PT_LONG, msg_size.to_le_bytes().to_vec());
        pc.set(PR_MESSAGE_STATUS, PT_LONG, 0u32.to_le_bytes().to_vec());
        pc.set(
            PR_SEARCH_KEY,
            PT_BINARY,
            generate_unique_key16(&msg.subject).to_vec(),
        );
        pc.set(PR_HASATTACH, PT_BOOLEAN, vec![u8::from(has_attach)]);
        pc.set(
            PR_CLIENT_SUBMIT_TIME,
            PT_SYSTIME,
            submit_ft.to_le_bytes().to_vec(),
        );
        pc.set(
            PR_MESSAGE_DELIVERY_TIME,
            PT_SYSTIME,
            delivery_ft.to_le_bytes().to_vec(),
        );
        pc.set(
            PR_CREATION_TIME,
            PT_SYSTIME,
            delivery_ft.to_le_bytes().to_vec(),
        );
        pc.set(
            PR_LAST_MODIFICATION_TIME,
            PT_SYSTIME,
            delivery_ft.to_le_bytes().to_vec(),
        );
        pc.set(PR_INTERNET_CPID, PT_LONG, 65001u32.to_le_bytes().to_vec());

        if let Some(plain) = &msg.body_plain {
            pc.set(PR_BODY, PT_UNICODE, encode_utf16le(plain));
        }
        if let Some(html) = &msg.body_html {
            pc.set(PR_BODY_HTML, PT_BINARY, html.as_bytes().to_vec());
        }
        if let Some(rtf) = &msg.rtf_compressed {
            pc.set(PR_RTF_COMPRESSED, PT_BINARY, rtf.clone());
        }
        if let Some(name) = &msg.sender_name {
            pc.set(PR_SENDER_NAME, PT_UNICODE, encode_utf16le(name));
            pc.set(PR_SENT_REPRESENTING_NAME, PT_UNICODE, encode_utf16le(name));
        } else if let Some(email) = &msg.sender_email {
            pc.set(PR_SENT_REPRESENTING_NAME, PT_UNICODE, encode_utf16le(email));
        }
        if let Some(email) = &msg.sender_email {
            pc.set(PR_SENDER_EMAIL_ADDRESS, PT_UNICODE, encode_utf16le(email));
            pc.set(
                PR_SENT_REPRESENTING_EMAIL_ADDRESS,
                PT_UNICODE,
                encode_utf16le(email),
            );
            pc.set(PR_SENDER_ADDRTYPE, PT_UNICODE, encode_utf16le("SMTP"));
            pc.set(
                PR_SENT_REPRESENTING_ADDRTYPE,
                PT_UNICODE,
                encode_utf16le("SMTP"),
            );
        }

        let display_to = msg.display_recipients(RecipientType::To);
        let display_cc = msg.display_recipients(RecipientType::Cc);
        let display_bcc = msg.display_recipients(RecipientType::Bcc);
        if !display_to.is_empty() {
            pc.set(PR_DISPLAY_TO, PT_UNICODE, encode_utf16le(&display_to));
        }
        if !display_cc.is_empty() {
            pc.set(PR_DISPLAY_CC, PT_UNICODE, encode_utf16le(&display_cc));
        }
        if !display_bcc.is_empty() {
            pc.set(PR_DISPLAY_BCC, PT_UNICODE, encode_utf16le(&display_bcc));
        }
        if let Some(mid) = &msg.internet_message_id {
            pc.set(PR_INTERNET_MESSAGE_ID, PT_UNICODE, encode_utf16le(mid));
        }
        if let Some(irt) = &msg.in_reply_to {
            pc.set(PR_IN_REPLY_TO_ID, PT_UNICODE, encode_utf16le(irt));
        }
        if let Some(hdrs) = &msg.transport_headers {
            pc.set(
                PR_TRANSPORT_MESSAGE_HEADERS,
                PT_UNICODE,
                encode_utf16le(hdrs),
            );
        }

        let mut msg_subnodes: BTreeMap<u32, SlEntry> = BTreeMap::new();
        let recip_sl = self.write_recipient_table(&msg.recipients)?;
        msg_subnodes.insert(NID_RECIPIENT_TABLE, recip_sl);

        if !msg.attachments.is_empty() {
            self.write_attachments(&msg.attachments, &mut msg_subnodes, depth)?;
        }

        let pc_blocks = pc.write_to_store(&mut self.ndb, &mut msg_subnodes)?;
        let bid_data = self.ndb.write_data_blocks(&pc_blocks)?;
        let bid_sub = self.ndb.write_subnodes(&msg_subnodes)?;

        let mut row = TcRow::new(msg_nid);
        row.set(PR_LTP_ROW_ID, PT_LONG, msg_nid.to_le_bytes().to_vec());
        row.set(PR_LTP_ROW_VER, PT_LONG, 1u32.to_le_bytes().to_vec());
        // Mirror every Contents Table column directly from the message PC so SCANPST.EXE
        // never sees any mismatch between the folder Contents Table and the message object.
        for col in contents_table_columns() {
            let pid = col.prop_id();
            if pid == PR_LTP_ROW_ID || pid == PR_LTP_ROW_VER {
                continue;
            }
            if let Some(raw) = pc.props.get(&pid)
                && raw.prop_type == col.prop_type()
            {
                row.set(pid, raw.prop_type, raw.data.clone());
            }
        }

        let is_unread = (flags & MSGFLAG_READ) == 0;
        Ok((bid_data, bid_sub, row, is_unread))
    }

    // ── Internal initialization & helper methods ─────────────────────────────

    fn init_empty_store(&mut self) -> PstResult<()> {
        // Allocate core folder NIDs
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
        // Subtree (0x01) + Outbox (0x02) + Wastebasket (0x04) + SentMail (0x08) + Finder (0x10) = 0x1F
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

        // 3. Search infrastructure nodes (0x01E1/0x0201/0x0EC1/0x0EE1/0x0F21 are raw empty nodes per SCANPST)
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

        // 4. System Table Context Templates & Queues required by Outlook Classic / SCANPST.EXE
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

        // 5. Root Folder (0x0122)
        self.write_empty_folder(NID_ROOT_FOLDER, NID_ROOT_FOLDER, "", None)?;

        // 5. IPM_SUBTREE ("Top of Personal Folders") + Finder under Root
        self.write_empty_folder(ipm_nid, NID_ROOT_FOLDER, "Top of Personal Folders", None)?;
        self.add_folder_to_parent_hierarchy(
            NID_ROOT_FOLDER,
            ipm_nid,
            "Top of Personal Folders",
            None,
        )?;

        self.write_empty_folder(finder_nid, NID_ROOT_FOLDER, "Finder", None)?;
        self.add_folder_to_parent_hierarchy(NID_ROOT_FOLDER, finder_nid, "Finder", None)?;

        // 6. Standard folders under IPM_SUBTREE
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

    fn write_pc_node(&mut self, nid: u32, nid_parent: u32, pc: &PropertyContext) -> PstResult<()> {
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

    fn write_empty_folder(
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

        // Hierarchy Table (0x0D)
        let hier_tc = TableContext::new(hierarchy_table_columns());
        self.write_tc_node(folder_hierarchy_nid(folder_nid), &hier_tc)?;

        // Contents Table (0x0E)
        let contents_tc = TableContext::new(contents_table_columns());
        self.write_tc_node(folder_contents_nid(folder_nid), &contents_tc)?;

        // Associated Contents Table (0x0F)
        let assoc_tc = TableContext::new(assoc_table_columns());
        self.write_tc_node(folder_assoc_contents_nid(folder_nid), &assoc_tc)?;

        Ok(())
    }

    fn write_tc_node(&mut self, nid: u32, tc: &TableContext) -> PstResult<()> {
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

    fn add_folder_to_parent_hierarchy(
        &mut self,
        parent_nid: u32,
        child_nid: u32,
        child_name: &str,
        container_class: Option<&str>,
    ) -> PstResult<()> {
        // Update parent's Hierarchy Table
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

        // Mark parent folder PC PR_SUBFOLDERS = true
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

        // Also update grandparent's Hierarchy Table row for parent_nid so PR_SUBFOLDERS is true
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

    fn adjust_folder_counts(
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

        // Sync parent's Hierarchy Table row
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

    fn write_recipient_table(&mut self, recipients: &[MapiRecipient]) -> PstResult<SlEntry> {
        let mut tc = TableContext::new(recipient_table_columns());
        for (idx, r) in recipients.iter().enumerate() {
            // [MS-PST] / SCANPST: dwRowID in RowIndex BTH must be >= 1 (0 triggers key overlap)
            let row_id = (idx as u32) + 1;
            let key16 = generate_unique_key16(&r.email_address).to_vec();
            let mut row = TcRow::new(row_id);
            row.set(PR_LTP_ROW_ID, PT_LONG, row_id.to_le_bytes().to_vec());
            row.set(PR_LTP_ROW_VER, PT_LONG, 1u32.to_le_bytes().to_vec());
            row.set(
                PR_RECIPIENT_TYPE,
                PT_LONG,
                r.recipient_type.to_mapi().to_le_bytes().to_vec(),
            );
            row.set(0x0E0F, PT_BOOLEAN, vec![1]); // PR_RESPONSIBILITY
            row.set(PR_RECORD_KEY, PT_BINARY, key16.clone());
            row.set(
                PR_OBJECT_TYPE,
                PT_LONG,
                MAPI_MAILUSER.to_le_bytes().to_vec(),
            );
            row.set(PR_DISPLAY_NAME, PT_UNICODE, encode_utf16le(&r.display_name));
            row.set(PR_ADDRTYPE, PT_UNICODE, encode_utf16le(&r.addr_type));
            row.set(
                PR_EMAIL_ADDRESS,
                PT_UNICODE,
                encode_utf16le(&r.email_address),
            );
            row.set(PR_SEARCH_KEY, PT_BINARY, key16);
            row.set(PR_DISPLAY_TYPE, PT_LONG, 0u32.to_le_bytes().to_vec());
            row.set(0x3A40, PT_BOOLEAN, vec![0]); // PR_SEND_RICH_INFO
            tc.rows.push(row);
        }
        let mut subnodes = BTreeMap::new();
        let blocks = tc.write_to_store(&mut self.ndb, &mut subnodes)?;
        let bid_data = self.ndb.write_data_blocks(&blocks)?;
        let bid_sub = self.ndb.write_subnodes(&subnodes)?;
        Ok(SlEntry {
            nid: NID_RECIPIENT_TABLE,
            bid_data,
            bid_sub,
        })
    }

    fn write_attachments(
        &mut self,
        attachments: &[MapiAttachment],
        msg_subnodes: &mut BTreeMap<u32, SlEntry>,
        depth: u8,
    ) -> PstResult<()> {
        let mut att_tc = TableContext::new(attachment_table_columns());

        for (idx, att) in attachments.iter().enumerate() {
            // Attachment subnode NID: nidType = NID_TYPE_ATTACHMENT (0x05)
            let att_nid = (((idx as u32) + 0x400) << 5) | (NID_TYPE_ATTACHMENT as u32);
            self.ndb.record_nid_high_water(att_nid);
            let att_num = idx as u32;
            let mut att_subnodes = BTreeMap::new();

            let (method, obj_size) = if let Some(emb) = &att.embedded_message {
                let emb_nid = 0x8000 | (NID_TYPE_NORMAL_MESSAGE as u32);
                self.ndb.record_nid_high_water(emb_nid);
                let (emb_bid_data, emb_bid_sub, _, _) =
                    self.build_message_node(emb_nid, emb, depth + 1)?;
                let emb_sz = self.compute_tree_byte_size(emb_bid_data)
                    + self.compute_subnode_byte_size(emb_bid_sub);
                att_subnodes.insert(
                    emb_nid,
                    SlEntry {
                        nid: emb_nid,
                        bid_data: emb_bid_data,
                        bid_sub: emb_bid_sub,
                    },
                );
                (ATTACH_EMBEDDED_MSG, emb_sz)
            } else {
                (
                    ATTACH_BY_VALUE,
                    att.data.len().min(u32::MAX as usize) as u32,
                )
            };

            let mut pc = PropertyContext::new();
            pc.set(PR_ATTACH_NUM, PT_LONG, att_num.to_le_bytes().to_vec());
            pc.set(PR_ATTACH_METHOD, PT_LONG, method.to_le_bytes().to_vec());
            pc.set(
                PR_RENDERING_POSITION,
                PT_LONG,
                0xFFFF_FFFFu32.to_le_bytes().to_vec(),
            );
            pc.set(PR_DISPLAY_NAME, PT_UNICODE, encode_utf16le(&att.filename));
            pc.set(
                PR_ATTACH_FILENAME,
                PT_UNICODE,
                encode_utf16le(&att.filename),
            );
            pc.set(
                PR_ATTACH_LONG_FILENAME,
                PT_UNICODE,
                encode_utf16le(&att.filename),
            );
            pc.set(
                PR_ATTACH_MIME_TAG,
                PT_UNICODE,
                encode_utf16le(&att.mime_type),
            );
            if let Some(cid) = &att.content_id {
                pc.set(PR_ATTACH_CONTENT_ID, PT_UNICODE, encode_utf16le(cid));
            }
            if method == ATTACH_EMBEDDED_MSG {
                let emb_nid = 0x8000 | (NID_TYPE_NORMAL_MESSAGE as u32);
                let mut obj = [0u8; 8];
                obj[0..4].copy_from_slice(&emb_nid.to_le_bytes());
                obj[4..8].copy_from_slice(&obj_size.to_le_bytes());
                pc.set(PR_ATTACH_DATA_OBJ, PT_OBJECT, obj.to_vec());
            } else {
                pc.set(PR_ATTACH_DATA_BIN, PT_BINARY, att.data.clone());
            }

            // Compute PR_ATTACH_SIZE = sum of all property value sizes (+4 for PR_ATTACH_SIZE itself, +embedded obj size)
            let props_sum: u32 = pc
                .props
                .values()
                .map(|p| p.data.len() as u32)
                .sum::<u32>()
                .saturating_add(4)
                .saturating_add(if method == ATTACH_EMBEDDED_MSG {
                    obj_size
                } else {
                    0
                });
            pc.set(PR_ATTACH_SIZE, PT_LONG, props_sum.to_le_bytes().to_vec());

            let blocks = pc.write_to_store(&mut self.ndb, &mut att_subnodes)?;
            let bid_data = self.ndb.write_data_blocks(&blocks)?;
            let bid_sub = self.ndb.write_subnodes(&att_subnodes)?;
            msg_subnodes.insert(
                att_nid,
                SlEntry {
                    nid: att_nid,
                    bid_data,
                    bid_sub,
                },
            );

            // Add row to Attachment Table
            let mut row = TcRow::new(att_nid);
            row.set(PR_LTP_ROW_ID, PT_LONG, att_nid.to_le_bytes().to_vec());
            row.set(PR_LTP_ROW_VER, PT_LONG, 1u32.to_le_bytes().to_vec());
            row.set(PR_ATTACH_SIZE, PT_LONG, props_sum.to_le_bytes().to_vec());
            row.set(PR_ATTACH_NUM, PT_LONG, att_num.to_le_bytes().to_vec());
            row.set(
                PR_ATTACH_FILENAME,
                PT_UNICODE,
                encode_utf16le(&att.filename),
            );
            row.set(PR_ATTACH_METHOD, PT_LONG, method.to_le_bytes().to_vec());
            row.set(
                PR_ATTACH_LONG_FILENAME,
                PT_UNICODE,
                encode_utf16le(&att.filename),
            );
            row.set(
                PR_RENDERING_POSITION,
                PT_LONG,
                0xFFFF_FFFFu32.to_le_bytes().to_vec(),
            );
            row.set(
                PR_ATTACH_MIME_TAG,
                PT_UNICODE,
                encode_utf16le(&att.mime_type),
            );
            att_tc.rows.push(row);
        }

        let mut tc_subnodes = BTreeMap::new();
        let tc_blocks = att_tc.write_to_store(&mut self.ndb, &mut tc_subnodes)?;
        let tc_bid_data = self.ndb.write_data_blocks(&tc_blocks)?;
        let tc_bid_sub = self.ndb.write_subnodes(&tc_subnodes)?;
        msg_subnodes.insert(
            NID_ATTACHMENT_TABLE,
            SlEntry {
                nid: NID_ATTACHMENT_TABLE,
                bid_data: tc_bid_data,
                bid_sub: tc_bid_sub,
            },
        );
        Ok(())
    }

    fn compute_tree_byte_size(&mut self, bid: u64) -> u32 {
        if bid == 0 {
            return 0;
        }
        self.ndb
            .read_data_tree(bid)
            .map(|v| v.len().min(u32::MAX as usize) as u32)
            .unwrap_or(0)
    }

    fn compute_subnode_byte_size(&mut self, bid_sub: u64) -> u32 {
        if bid_sub == 0 {
            return 0;
        }
        let Ok(subs) = self.ndb.read_subnodes(bid_sub) else {
            return 0;
        };
        let mut total = 0u32;
        for sl in subs.values() {
            total = total.saturating_add(self.compute_tree_byte_size(sl.bid_data));
            total = total.saturating_add(self.compute_subnode_byte_size(sl.bid_sub));
        }
        total
    }

    /// Resets `PR_PST_PASSWORD` (`0x67FF`) to `0` (removes Outlook's PST password CRC lock).
    pub fn clear_password(&mut self) -> PstResult<()> {
        let store_entry = *self
            .ndb
            .nbt
            .get(&NID_MESSAGE_STORE)
            .ok_or(PstError::NotFound("NID_MESSAGE_STORE"))?;
        let mut pc = PropertyContext::read_from_store(
            &mut self.ndb,
            store_entry.bid_data,
            store_entry.bid_sub,
        )?;
        pc.set(PR_PST_PASSWORD, PT_LONG, 0u32.to_le_bytes().to_vec());
        self.write_pc_node(NID_MESSAGE_STORE, 0, &pc)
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
}

fn tc_cols_from_tags(tags: &[u32]) -> Vec<TcColDesc> {
    tags.iter()
        .map(|&t| TcColDesc::new((t >> 16) as u16, (t & 0xFFFF) as u16))
        .collect()
}

fn hierarchy_table_columns() -> Vec<TcColDesc> {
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

fn contents_table_columns() -> Vec<TcColDesc> {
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

fn assoc_table_columns() -> Vec<TcColDesc> {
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

fn search_contents_template_columns() -> Vec<TcColDesc> {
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

fn recipient_table_columns() -> Vec<TcColDesc> {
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

fn attachment_table_columns() -> Vec<TcColDesc> {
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
