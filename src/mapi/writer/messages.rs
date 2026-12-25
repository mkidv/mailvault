// SPDX-License-Identifier: MIT

//! Message, PIM item, recipient table, and attachment serialization into a `MapiStoreMut`.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use crate::error::{PstError, PstResult};
use crate::ltp::{
    PT_BINARY, PT_BOOLEAN, PT_LONG, PT_OBJECT, PT_SYSTIME, PT_UNICODE, PropertyContext,
    TableContext, TcRow, encode_utf16le,
};
use crate::mapi::props::*;
use crate::mapi::reader::{AttachmentDataRef, AttachmentStreamRef, MapiMessageLazy, MapiStore};
use crate::mapi::types::{MapiAttachment, MapiMessage, MapiRecipient, RecipientType};
use crate::ndb::{NbtEntry, SlEntry};
use rimio::{RimIO, RimRead};

use super::columns::{attachment_table_columns, contents_table_columns, recipient_table_columns};
use super::{MapiStoreMut, generate_unique_key16};

impl<IO: RimIO + ?Sized> MapiStoreMut<'_, IO> {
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
    /// and counters once for the entire batch.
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

    /// Writes a single message node immediately to NDB storage and returns `(msg_nid, row, is_unread)`
    /// without rewriting the folder's Contents Table yet.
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

    /// Streams a [`MapiMessageLazy`] into NDB storage without materializing large subnode-backed
    /// attachments (`StreamBid`) in RAM — leaf blocks are copied directly via `PstBlockRimRead`
    /// into `NdbStore::write_data_tree_from_reader`.
    pub fn add_message_lazy_deferred<R: RimRead>(
        &mut self,
        folder_nid: u32,
        msg: &MapiMessageLazy,
        src_store: &mut MapiStore<R>,
    ) -> PstResult<(u32, TcRow, bool)> {
        let msg_nid = self.ndb.alloc_nid(NID_TYPE_NORMAL_MESSAGE);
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

        if let Some(name) = &msg.sender_name {
            pc.set(PR_SENDER_NAME, PT_UNICODE, encode_utf16le(name));
            pc.set(PR_SENT_REPRESENTING_NAME, PT_UNICODE, encode_utf16le(name));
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

        let display_to: alloc::string::String = msg
            .recipients
            .iter()
            .filter(|r| r.recipient_type == RecipientType::To)
            .map(|r| {
                if !r.display_name.is_empty() {
                    r.display_name.as_str()
                } else {
                    r.email_address.as_str()
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        let display_cc: alloc::string::String = msg
            .recipients
            .iter()
            .filter(|r| r.recipient_type == RecipientType::Cc)
            .map(|r| {
                if !r.display_name.is_empty() {
                    r.display_name.as_str()
                } else {
                    r.email_address.as_str()
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        pc.set(PR_DISPLAY_TO, PT_UNICODE, encode_utf16le(&display_to));
        pc.set(PR_DISPLAY_CC, PT_UNICODE, encode_utf16le(&display_cc));
        pc.set(PR_DISPLAY_BCC, PT_UNICODE, Vec::new());

        if let Some(plain) = &msg.body_plain {
            pc.set(PR_BODY, PT_UNICODE, encode_utf16le(plain));
        }
        if let Some(html) = &msg.body_html {
            pc.set(PR_BODY_HTML, PT_BINARY, html.as_bytes().to_vec());
        }
        if let Some(rtf) = &msg.rtf_compressed {
            pc.set(PR_RTF_COMPRESSED, PT_BINARY, rtf.clone());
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

        let mut msg_subnodes = BTreeMap::new();
        if !msg.recipients.is_empty() {
            let recip_sl = self.write_recipient_table(&msg.recipients)?;
            msg_subnodes.insert(NID_RECIPIENT_TABLE, recip_sl);
        }
        if !msg.attachments.is_empty() {
            self.write_lazy_attachments(&msg.attachments, src_store, &mut msg_subnodes)?;
        }

        let blocks = pc.write_to_store(&mut self.ndb, &mut msg_subnodes)?;
        let bid_data = self.ndb.write_data_blocks(&blocks)?;
        let bid_sub = self.ndb.write_subnodes(&msg_subnodes)?;

        let mut row = TcRow::new(msg_nid);
        row.set(PR_LTP_ROW_ID, PT_LONG, msg_nid.to_le_bytes().to_vec());
        row.set(PR_LTP_ROW_VER, PT_LONG, 1u32.to_le_bytes().to_vec());
        row.set(
            PR_MESSAGE_CLASS,
            PT_UNICODE,
            encode_utf16le(&msg.message_class),
        );
        row.set(PR_SUBJECT, PT_UNICODE, encode_utf16le(&msg.subject));
        row.set(
            PR_IMPORTANCE,
            PT_LONG,
            msg.importance.to_le_bytes().to_vec(),
        );
        row.set(
            PR_SENSITIVITY,
            PT_LONG,
            msg.sensitivity.to_le_bytes().to_vec(),
        );
        row.set(PR_MESSAGE_FLAGS, PT_LONG, flags.to_le_bytes().to_vec());
        row.set(PR_MESSAGE_SIZE, PT_LONG, msg_size.to_le_bytes().to_vec());
        row.set(PR_HASATTACH, PT_BOOLEAN, vec![u8::from(has_attach)]);
        row.set(
            PR_CLIENT_SUBMIT_TIME,
            PT_SYSTIME,
            submit_ft.to_le_bytes().to_vec(),
        );
        row.set(
            PR_MESSAGE_DELIVERY_TIME,
            PT_SYSTIME,
            delivery_ft.to_le_bytes().to_vec(),
        );
        if let Some(name) = &msg.sender_name {
            row.set(PR_SENDER_NAME, PT_UNICODE, encode_utf16le(name));
            row.set(PR_SENT_REPRESENTING_NAME, PT_UNICODE, encode_utf16le(name));
        }
        row.set(PR_DISPLAY_TO, PT_UNICODE, encode_utf16le(&display_to));
        row.set(PR_DISPLAY_CC, PT_UNICODE, encode_utf16le(&display_cc));

        let is_unread = (flags & MSGFLAG_READ) == 0;
        self.ndb.put_node_raw(NbtEntry {
            nid: msg_nid,
            bid_data,
            bid_sub,
            nid_parent: folder_nid,
        });
        Ok((msg_nid, row, is_unread))
    }

    /// Appends deferred Contents Table rows to `folder_nid` in one rewrite and updates folder counts.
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
        self.write_tc_node(contents_nid, &tc)?;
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

    fn write_recipient_table(&mut self, recipients: &[MapiRecipient]) -> PstResult<SlEntry> {
        let mut tc = TableContext::new(recipient_table_columns());
        for (idx, r) in recipients.iter().enumerate() {
            // [MS-PST]: dwRowID in RowIndex BTH must be >= 1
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
            row.set(0x0E0F, PT_BOOLEAN, vec![1]);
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
            row.set(0x3A40, PT_BOOLEAN, vec![0]);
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

    fn write_lazy_attachments<R: RimRead>(
        &mut self,
        attachments: &[AttachmentStreamRef],
        src_store: &mut MapiStore<R>,
        msg_subnodes: &mut BTreeMap<u32, SlEntry>,
    ) -> PstResult<()> {
        let mut att_tc = TableContext::new(attachment_table_columns());

        for (idx, att) in attachments.iter().enumerate() {
            let att_nid = (((idx as u32) + 0x400) << 5) | (NID_TYPE_ATTACHMENT as u32);
            self.ndb.record_nid_high_water(att_nid);
            let att_num = idx as u32;
            let mut att_subnodes = BTreeMap::new();
            let mut external_props: Vec<(u16, u16, u64)> = Vec::new();

            let (method, extra_size) = match &att.data {
                AttachmentDataRef::Embedded(emb) => {
                    let emb_nid = 0x8000 | (NID_TYPE_NORMAL_MESSAGE as u32);
                    self.ndb.record_nid_high_water(emb_nid);
                    let (emb_bid_data, emb_bid_sub, _, _) =
                        self.build_message_node(emb_nid, emb, 1)?;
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
                }
                AttachmentDataRef::StreamBid(src_bid) => {
                    let mut stream = src_store.open_attachment_stream(*src_bid)?;
                    let total = stream.total_size()?;
                    let dst_bid = self.ndb.write_data_tree_from_reader(&mut stream, total)?;
                    external_props.push((PR_ATTACH_DATA_BIN, PT_BINARY, dst_bid));
                    (ATTACH_BY_VALUE, total.min(u32::MAX as u64) as u32)
                }
                AttachmentDataRef::Inline(_) => (ATTACH_BY_VALUE, 0),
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
            match &att.data {
                AttachmentDataRef::Embedded(_) => {
                    let emb_nid = 0x8000 | (NID_TYPE_NORMAL_MESSAGE as u32);
                    let mut obj = [0u8; 8];
                    obj[0..4].copy_from_slice(&emb_nid.to_le_bytes());
                    obj[4..8].copy_from_slice(&extra_size.to_le_bytes());
                    pc.set(PR_ATTACH_DATA_OBJ, PT_OBJECT, obj.to_vec());
                }
                AttachmentDataRef::Inline(bytes) => {
                    pc.set(PR_ATTACH_DATA_BIN, PT_BINARY, bytes.clone());
                }
                AttachmentDataRef::StreamBid(_) => {}
            }

            let props_sum: u32 = pc
                .props
                .values()
                .map(|p| p.data.len() as u32)
                .sum::<u32>()
                .saturating_add(4)
                .saturating_add(extra_size);
            pc.set(PR_ATTACH_SIZE, PT_LONG, props_sum.to_le_bytes().to_vec());

            let blocks = pc.write_to_store_with_external_props(
                &mut self.ndb,
                &mut att_subnodes,
                &external_props,
            )?;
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
}
