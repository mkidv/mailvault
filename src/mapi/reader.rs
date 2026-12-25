// SPDX-License-Identifier: MIT

//! Read-only MAPI store (`MapiStore`) for Unicode `.pst` and `.ost` files.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::{PstError, PstResult};
use crate::ltp::{PropertyContext, TableContext, decode_prop_string};
use crate::mapi::props::*;
use crate::mapi::rtf::{decompress_rtf, extract_html_from_rtf};
use crate::mapi::types::{FolderInfo, MapiAttachment, MapiMessage, MapiRecipient, RecipientType};
use crate::ndb::NdbReader;
use rimio::RimRead;

/// Lightweight message header extracted from a folder's Contents Table (`0x0E`)
/// without loading message bodies, recipients, or attachments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageHeader {
    pub nid: u32,
    pub subject: String,
    pub timestamp: Option<i64>,
    pub size: u32,
}

/// Payload reference for a lazy attachment descriptor returned by [`MapiStore::list_message_attachments`].
#[derive(Debug, Clone)]
pub enum AttachmentDataRef {
    /// Small attachment stored inline in the attachment Heap-on-Node (`< ~3.5 KiB`).
    Inline(Vec<u8>),
    /// Large attachment backed by an NDB block tree; open with [`MapiStore::open_attachment_stream`].
    StreamBid(u64),
    /// Embedded MAPI message (`ATTACH_EMBEDDED_MSG`).
    Embedded(Box<MapiMessage>),
}

/// Attachment metadata + lazy payload reference avoiding eager allocation of large binary blobs.
#[derive(Debug, Clone)]
pub struct AttachmentStreamRef {
    pub att_nid: u32,
    pub filename: String,
    pub mime_type: String,
    pub content_id: Option<String>,
    /// Attachment byte size from `PR_ATTACH_SIZE` (`0x0E20`) or inline payload length when available.
    pub size_bytes: Option<u32>,
    pub data: AttachmentDataRef,
}

/// Complete MAPI message with lazy attachment references ([`AttachmentStreamRef`]) so callers can
/// inspect bodies, recipients, headers, and attachment metadata without loading large binary blobs.
#[derive(Debug, Clone)]
pub struct MapiMessageLazy {
    pub nid: u32,
    pub message_class: String,
    pub subject: String,
    pub body_plain: Option<String>,
    pub body_html: Option<String>,
    pub sender_name: Option<String>,
    pub sender_email: Option<String>,
    pub recipients: Vec<MapiRecipient>,
    pub attachments: Vec<AttachmentStreamRef>,
    pub delivery_time: Option<i64>,
    pub submit_time: Option<i64>,
    pub message_flags: u32,
    pub importance: u32,
    pub sensitivity: u32,
    pub internet_message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub transport_headers: Option<String>,
    pub rtf_compressed: Option<Vec<u8>>,
    pub extra_props: BTreeMap<u16, crate::ltp::RawProp>,
}

impl MapiMessageLazy {
    /// Returns the best available Unix timestamp (`delivery_time` or `submit_time`).
    pub fn timestamp(&self) -> Option<i64> {
        self.delivery_time.or(self.submit_time)
    }

    /// Rough byte-size estimate for `PR_MESSAGE_SIZE` / Contents Table.
    pub fn estimated_size(&self) -> u32 {
        let mut sz = self.subject.len() * 2;
        if let Some(b) = &self.body_plain {
            sz += b.len() * 2;
        }
        if let Some(h) = &self.body_html {
            sz += h.len();
        }
        for a in &self.attachments {
            sz += a.size_bytes.unwrap_or(0) as usize;
        }
        sz.max(256) as u32
    }
}

/// Controls how [`MapiStore`] reacts to corrupted recipient tables, attachments, or embedded messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadMode {
    /// Fail immediately on any unreadable recipient table, attachment, or embedded message (default).
    #[default]
    Strict,
    /// Skip unreadable sub-items and recover as much of the message as possible.
    BestEffort,
}

/// Read-only MAPI Store over any `RimRead` storage (`.pst` v23, `.pst` ANSI v14/v15, and `.ost` v23/v36).
///
/// Accepts either an owned `RimRead` (e.g. `ReadOnlyFileRimIO`) or a mutable borrow (`&mut R`).
pub struct MapiStore<R: RimRead> {
    pub ndb: NdbReader<R>,
    pub display_name: String,
    pub record_key: [u8; 16],
    pub ipm_subtree_nid: u32,
    pub wastebasket_nid: Option<u32>,
    pub finder_nid: Option<u32>,
    pub read_mode: ReadMode,
}

impl<R: RimRead> MapiStore<R> {
    /// Opens an existing `.pst` or `.ost` file and loads its Message Store metadata.
    pub fn open(io: R) -> PstResult<Self> {
        let mut ndb = NdbReader::open(io)?;
        let store_entry = *ndb
            .get_node(NID_MESSAGE_STORE)
            .ok_or(PstError::NotFound("NID_MESSAGE_STORE (0x0021)"))?;
        let store_pc =
            PropertyContext::read_from_reader(&mut ndb, store_entry.bid_data, store_entry.bid_sub)?;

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
            .unwrap_or(NID_ROOT_FOLDER);

        let wastebasket_nid = store_pc
            .get_binary(PR_IPM_WASTEBASKET_ENTRYID)
            .and_then(entry_id_nid);

        let finder_nid = store_pc
            .get_binary(PR_FINDER_ENTRYID)
            .and_then(entry_id_nid);

        Ok(Self {
            ndb,
            display_name,
            record_key,
            ipm_subtree_nid,
            wastebasket_nid,
            finder_nid,
            read_mode: ReadMode::Strict,
        })
    }

    /// Configures how sub-item read errors (recipients, attachments, embedded messages) are handled.
    pub fn with_read_mode(mut self, mode: ReadMode) -> Self {
        self.read_mode = mode;
        self
    }

    /// Sets [`Self::read_mode`] in place.
    pub fn set_read_mode(&mut self, mode: ReadMode) {
        self.read_mode = mode;
    }

    /// Consumes this store and returns the underlying `RimRead` storage.
    pub fn into_inner(self) -> R {
        self.ndb.into_inner()
    }

    /// Reads folder metadata for `folder_nid`.
    pub fn read_folder_info(&mut self, folder_nid: u32) -> PstResult<FolderInfo> {
        let entry = *self
            .ndb
            .get_node(folder_nid)
            .ok_or(PstError::NotFound("folder NID"))?;
        let pc = PropertyContext::read_from_reader(&mut self.ndb, entry.bid_data, entry.bid_sub)?;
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

    /// Lists direct child folders of `folder_nid` using its Hierarchy Table (`0x0D`).
    pub fn list_subfolders(&mut self, folder_nid: u32) -> PstResult<Vec<FolderInfo>> {
        let hier_nid = folder_hierarchy_nid(folder_nid);
        let Some(&hier_entry) = self.ndb.get_node(hier_nid) else {
            return Ok(Vec::new());
        };
        if hier_entry.bid_data == 0 {
            return Ok(Vec::new());
        }
        let tc =
            TableContext::read_from_reader(&mut self.ndb, hier_entry.bid_data, hier_entry.bid_sub)?;
        let mut folders = Vec::with_capacity(tc.rows.len());
        for row in tc.rows {
            let child_nid = row.row_id;
            if let Ok(info) = self.read_folder_info(child_nid) {
                folders.push(info);
            }
        }
        Ok(folders)
    }

    /// Lists message NIDs inside `folder_nid` using its Contents Table (`0x0E`).
    pub fn list_message_nids(&mut self, folder_nid: u32) -> PstResult<Vec<u32>> {
        let contents_nid = folder_contents_nid(folder_nid);
        let Some(&contents_entry) = self.ndb.get_node(contents_nid) else {
            return Ok(Vec::new());
        };
        if contents_entry.bid_data == 0 {
            return Ok(Vec::new());
        }
        let tc = TableContext::read_from_reader(
            &mut self.ndb,
            contents_entry.bid_data,
            contents_entry.bid_sub,
        )?;
        Ok(tc.rows.into_iter().map(|r| r.row_id).collect())
    }

    /// Lists lightweight headers directly from `folder_nid`'s Contents Table (`0x0E`)
    /// without loading any message bodies or attachments.
    pub fn list_message_headers(&mut self, folder_nid: u32) -> PstResult<Vec<MessageHeader>> {
        let contents_nid = folder_contents_nid(folder_nid);
        let Some(&contents_entry) = self.ndb.get_node(contents_nid) else {
            return Ok(Vec::new());
        };
        if contents_entry.bid_data == 0 {
            return Ok(Vec::new());
        }
        let tc = TableContext::read_from_reader(
            &mut self.ndb,
            contents_entry.bid_data,
            contents_entry.bid_sub,
        )?;
        let mut out = Vec::with_capacity(tc.rows.len());
        for row in tc.rows {
            let subject = row
                .cols
                .get(&PR_SUBJECT)
                .and_then(|p| decode_prop_string(p.prop_type, &p.data))
                .map(|s| String::from(clean_mapi_subject(&s)))
                .unwrap_or_default();
            let delivery = row
                .cols
                .get(&PR_MESSAGE_DELIVERY_TIME)
                .filter(|p| p.data.len() >= 8)
                .map(|p| {
                    filetime_to_unix_secs(u64::from_le_bytes(p.data[0..8].try_into().unwrap()))
                });
            let submit = row
                .cols
                .get(&PR_CLIENT_SUBMIT_TIME)
                .filter(|p| p.data.len() >= 8)
                .map(|p| {
                    filetime_to_unix_secs(u64::from_le_bytes(p.data[0..8].try_into().unwrap()))
                });
            let size = row.get_u32(PR_MESSAGE_SIZE).unwrap_or(0);
            out.push(MessageHeader {
                nid: row.row_id,
                subject,
                timestamp: delivery.or(submit),
                size,
            });
        }
        Ok(out)
    }

    /// Reads lightweight message metadata directly from the message Property Context
    /// without loading recipients, attachments, or subnodes.
    pub fn read_message_summary(
        &mut self,
        message_nid: u32,
    ) -> PstResult<crate::filter::MessageSummary> {
        let entry = *self
            .ndb
            .get_node(message_nid)
            .ok_or(PstError::NotFound("message NID"))?;
        let pc = PropertyContext::read_from_reader(&mut self.ndb, entry.bid_data, entry.bid_sub)?;
        let internet_message_id = pc.get_string(PR_INTERNET_MESSAGE_ID);
        let subject = pc
            .get_string(PR_SUBJECT)
            .map(|s| String::from(clean_mapi_subject(&s)))
            .unwrap_or_default();
        let message_class = pc
            .get_string(PR_MESSAGE_CLASS)
            .unwrap_or_else(|| String::from("IPM.Note"));
        let sender_name = pc
            .get_string(PR_SENDER_NAME)
            .or_else(|| pc.get_string(PR_SENT_REPRESENTING_NAME));
        let sender_email = prefer_smtp_address(
            pc.get_string(PR_SENDER_SMTP_ADDRESS)
                .or_else(|| pc.get_string(PR_SENT_REPRESENTING_SMTP_ADDRESS)),
            pc.get_string(PR_SENDER_EMAIL_ADDRESS)
                .or_else(|| pc.get_string(PR_SENT_REPRESENTING_EMAIL_ADDRESS)),
        );
        let delivery = pc
            .get_u64(PR_MESSAGE_DELIVERY_TIME)
            .map(filetime_to_unix_secs);
        let submit = pc.get_u64(PR_CLIENT_SUBMIT_TIME).map(filetime_to_unix_secs);
        let size = pc.get_u32(PR_MESSAGE_SIZE).unwrap_or(0);
        let flags = pc.get_u32(PR_MESSAGE_FLAGS).unwrap_or(0);
        let has_attachments = pc
            .get_bool(PR_HASATTACH)
            .unwrap_or((flags & MSGFLAG_HASATTACH) != 0);
        let is_unread = (flags & MSGFLAG_READ) == 0;
        Ok(crate::filter::MessageSummary {
            internet_message_id,
            subject,
            message_class,
            sender_name,
            sender_email,
            timestamp: delivery.or(submit),
            size,
            has_attachments,
            is_unread,
        })
    }

    /// Returns `true` if `PR_PST_PASSWORD` (`0x67FF`) is non-zero in the Message Store.
    pub fn has_password(&mut self) -> PstResult<bool> {
        let entry = *self
            .ndb
            .get_node(NID_MESSAGE_STORE)
            .ok_or(PstError::NotFound("NID_MESSAGE_STORE"))?;
        let pc = PropertyContext::read_from_reader(&mut self.ndb, entry.bid_data, entry.bid_sub)?;
        Ok(pc.get_u32(PR_PST_PASSWORD).unwrap_or(0) != 0)
    }

    /// Reads the store's `NID_NAME_TO_ID_MAP` (`0x0061`) Property Context (Named Properties mapping).
    pub fn read_name_to_id_map(&mut self) -> PstResult<PropertyContext> {
        let entry = *self
            .ndb
            .get_node(NID_NAME_TO_ID_MAP)
            .ok_or(PstError::NotFound("NID_NAME_TO_ID_MAP (0x0061)"))?;
        PropertyContext::read_from_reader(&mut self.ndb, entry.bid_data, entry.bid_sub)
    }

    /// Reads a full MAPI message (properties, recipients, attachments, RTF, named props) for `message_nid`.
    pub fn read_message(&mut self, message_nid: u32) -> PstResult<MapiMessage> {
        let entry = *self
            .ndb
            .get_node(message_nid)
            .ok_or(PstError::NotFound("message NID"))?;
        self.read_message_from_bids(message_nid, entry.bid_data, entry.bid_sub, 0)
    }

    fn read_message_from_bids(
        &mut self,
        message_nid: u32,
        bid_data: u64,
        bid_sub: u64,
        depth: u8,
    ) -> PstResult<MapiMessage> {
        if depth > 8 {
            return Err(PstError::Corrupted("embedded message nesting too deep"));
        }
        let pc = PropertyContext::read_from_reader(&mut self.ndb, bid_data, bid_sub)?;
        let subnodes = self.ndb.read_subnodes(bid_sub)?;

        // Read recipients from subnode NID_RECIPIENT_TABLE (0x0692)
        let mut recipients = Vec::new();
        if let Some(recip_sl) = subnodes.get(&NID_RECIPIENT_TABLE)
            && recip_sl.bid_data != 0
        {
            let tc_res =
                TableContext::read_from_reader(&mut self.ndb, recip_sl.bid_data, recip_sl.bid_sub);
            let tc_opt = match tc_res {
                Ok(tc) => Some(tc),
                Err(_) if self.read_mode == ReadMode::BestEffort => None,
                Err(e) => return Err(e),
            };
            if let Some(tc) = tc_opt {
                for row in tc.rows {
                    let rtype = row
                        .get_u32(PR_RECIPIENT_TYPE)
                        .map(RecipientType::from_mapi)
                        .unwrap_or(RecipientType::To);
                    let display_name = row
                        .cols
                        .get(&PR_DISPLAY_NAME)
                        .and_then(|p| decode_prop_string(p.prop_type, &p.data))
                        .unwrap_or_default();
                    let email_address = prefer_smtp_address(
                        row.cols
                            .get(&PR_SMTP_ADDRESS)
                            .and_then(|p| decode_prop_string(p.prop_type, &p.data)),
                        row.cols
                            .get(&PR_EMAIL_ADDRESS)
                            .and_then(|p| decode_prop_string(p.prop_type, &p.data)),
                    )
                    .unwrap_or_default();
                    let addr_type = row
                        .cols
                        .get(&PR_ADDRTYPE)
                        .and_then(|p| decode_prop_string(p.prop_type, &p.data))
                        .unwrap_or_else(|| String::from("SMTP"));
                    recipients.push(MapiRecipient {
                        recipient_type: rtype,
                        display_name,
                        email_address,
                        addr_type,
                    });
                }
            }
        }

        // Read attachments from subnode NID_ATTACHMENT_TABLE (0x0671) + per-attachment subnodes
        let mut attachments = Vec::new();
        if let Some(att_tbl_sl) = subnodes.get(&NID_ATTACHMENT_TABLE)
            && att_tbl_sl.bid_data != 0
        {
            let tc_res = TableContext::read_from_reader(
                &mut self.ndb,
                att_tbl_sl.bid_data,
                att_tbl_sl.bid_sub,
            );
            let tc_opt = match tc_res {
                Ok(tc) => Some(tc),
                Err(_) if self.read_mode == ReadMode::BestEffort => None,
                Err(e) => return Err(e),
            };
            if let Some(tc) = tc_opt {
                for row in tc.rows {
                    let att_nid = row.row_id;
                    let Some(att_sl) = subnodes.get(&att_nid) else {
                        if self.read_mode == ReadMode::Strict {
                            return Err(PstError::Corrupted(
                                "attachment table references missing subnode",
                            ));
                        }
                        continue;
                    };
                    let att_pc = match PropertyContext::read_from_reader(
                        &mut self.ndb,
                        att_sl.bid_data,
                        att_sl.bid_sub,
                    ) {
                        Ok(pc) => pc,
                        Err(_) if self.read_mode == ReadMode::BestEffort => continue,
                        Err(e) => return Err(e),
                    };

                    let method = att_pc.get_u32(PR_ATTACH_METHOD).unwrap_or(ATTACH_BY_VALUE);
                    let filename = att_pc
                        .get_string(PR_ATTACH_LONG_FILENAME)
                        .or_else(|| att_pc.get_string(PR_ATTACH_FILENAME))
                        .or_else(|| att_pc.get_string(PR_DISPLAY_NAME))
                        .unwrap_or_else(|| {
                            if method == ATTACH_EMBEDDED_MSG {
                                String::from("attached_message.eml")
                            } else {
                                String::from("attachment.bin")
                            }
                        });
                    let mime_type = att_pc.get_string(PR_ATTACH_MIME_TAG).unwrap_or_else(|| {
                        if method == ATTACH_EMBEDDED_MSG {
                            String::from("message/rfc822")
                        } else {
                            String::from("application/octet-stream")
                        }
                    });
                    let content_id = att_pc.get_string(PR_ATTACH_CONTENT_ID);

                    if method == ATTACH_EMBEDDED_MSG {
                        let mut embedded = None;
                        if let Some(obj_bytes) = att_pc.get_binary(PR_ATTACH_DATA_OBJ)
                            && obj_bytes.len() >= 4
                        {
                            let emb_nid = u32::from_le_bytes(obj_bytes[0..4].try_into().unwrap());
                            let emb_res =
                                self.ndb.read_subnodes(att_sl.bid_sub).and_then(|att_subs| {
                                    let emb_sl = att_subs
                                        .get(&emb_nid)
                                        .ok_or(PstError::NotFound("embedded message subnode"))?;
                                    self.read_message_from_bids(
                                        emb_nid,
                                        emb_sl.bid_data,
                                        emb_sl.bid_sub,
                                        depth + 1,
                                    )
                                });
                            match emb_res {
                                Ok(emb_msg) => embedded = Some(Box::new(emb_msg)),
                                Err(_) if self.read_mode == ReadMode::BestEffort => {}
                                Err(e) => return Err(e),
                            }
                        }
                        attachments.push(MapiAttachment {
                            filename,
                            mime_type,
                            content_id,
                            data: Vec::new(),
                            embedded_message: embedded,
                        });
                    } else {
                        let data = att_pc
                            .get_binary(PR_ATTACH_DATA_BIN)
                            .map(|b| b.to_vec())
                            .unwrap_or_default();
                        attachments.push(MapiAttachment {
                            filename,
                            mime_type,
                            content_id,
                            data,
                            embedded_message: None,
                        });
                    }
                }
            }
        }

        // Preserve raw PR_RTF_COMPRESSED and decode HTML fallback if PR_BODY_HTML is absent
        let rtf_compressed = pc.get_binary(PR_RTF_COMPRESSED).map(|b| b.to_vec());

        // Decode HTML body (can be PT_BINARY UTF-8 or PT_UNICODE UTF-16LE, or encapsulated in PR_RTF_COMPRESSED)
        let mut body_html = pc.get(PR_BODY_HTML).map(|p| {
            decode_prop_string(p.prop_type, &p.data)
                .unwrap_or_else(|| String::from_utf8_lossy(&p.data).into_owned())
        });
        if body_html.is_none()
            && let Some(rtf_comp) = &rtf_compressed
            && let Ok(rtf_raw) = decompress_rtf(rtf_comp)
        {
            body_html = extract_html_from_rtf(&rtf_raw);
        }

        // Preserve all Named Properties (0x8000..=0xFFFE) plus Contact/Appointment/Task properties
        let mut extra_props = BTreeMap::new();
        for (&pid, raw) in &pc.props {
            if pid >= 0x8000
                || matches!(
                    pid,
                    PR_START_DATE
                        | PR_END_DATE
                        | PR_DISPLAY_NAME
                        | PR_EMAIL_ADDRESS
                        | PR_GIVEN_NAME
                        | PR_SURNAME
                        | PR_COMPANY_NAME
                        | PR_TITLE
                        | PR_BUSINESS_TELEPHONE_NUMBER
                        | PR_HOME_TELEPHONE_NUMBER
                        | PR_MOBILE_TELEPHONE_NUMBER
                        | PR_LOCATION
                )
            {
                extra_props.insert(pid, raw.clone());
            }
        }

        Ok(MapiMessage {
            nid: message_nid,
            message_class: pc
                .get_string(PR_MESSAGE_CLASS)
                .unwrap_or_else(|| String::from("IPM.Note")),
            subject: pc
                .get_string(PR_SUBJECT)
                .map(|s| String::from(clean_mapi_subject(&s)))
                .unwrap_or_default(),
            body_plain: pc.get_string(PR_BODY),
            body_html,
            sender_name: pc
                .get_string(PR_SENDER_NAME)
                .or_else(|| pc.get_string(PR_SENT_REPRESENTING_NAME)),
            sender_email: prefer_smtp_address(
                pc.get_string(PR_SENDER_SMTP_ADDRESS)
                    .or_else(|| pc.get_string(PR_SENT_REPRESENTING_SMTP_ADDRESS)),
                pc.get_string(PR_SENDER_EMAIL_ADDRESS)
                    .or_else(|| pc.get_string(PR_SENT_REPRESENTING_EMAIL_ADDRESS)),
            ),
            recipients,
            attachments,
            delivery_time: pc
                .get_u64(PR_MESSAGE_DELIVERY_TIME)
                .map(filetime_to_unix_secs),
            submit_time: pc.get_u64(PR_CLIENT_SUBMIT_TIME).map(filetime_to_unix_secs),
            message_flags: pc.get_u32(PR_MESSAGE_FLAGS).unwrap_or(MSGFLAG_READ),
            importance: pc.get_u32(PR_IMPORTANCE).unwrap_or(1),
            sensitivity: pc.get_u32(PR_SENSITIVITY).unwrap_or(0),
            internet_message_id: pc.get_string(PR_INTERNET_MESSAGE_ID),
            in_reply_to: pc.get_string(PR_IN_REPLY_TO_ID),
            transport_headers: pc.get_string(PR_TRANSPORT_MESSAGE_HEADERS),
            rtf_compressed,
            extra_props,
        })
    }

    /// Lists a message's attachments without loading large subnode-backed binary payloads into RAM.
    ///
    /// Large attachments return [`AttachmentDataRef::StreamBid`], which can be streamed leaf-by-leaf
    /// via [`Self::open_attachment_stream`].
    pub fn list_message_attachments(
        &mut self,
        message_nid: u32,
    ) -> PstResult<Vec<AttachmentStreamRef>> {
        let entry = *self
            .ndb
            .get_node(message_nid)
            .ok_or(PstError::NotFound("message NID"))?;
        let subnodes = self.ndb.read_subnodes(entry.bid_sub)?;
        let Some(att_tbl_sl) = subnodes.get(&NID_ATTACHMENT_TABLE) else {
            return Ok(Vec::new());
        };
        if att_tbl_sl.bid_data == 0 {
            return Ok(Vec::new());
        }
        let tc = match TableContext::read_from_reader(
            &mut self.ndb,
            att_tbl_sl.bid_data,
            att_tbl_sl.bid_sub,
        ) {
            Ok(tc) => tc,
            Err(_) if self.read_mode == ReadMode::BestEffort => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };

        let mut out = Vec::new();
        for row in tc.rows {
            let att_nid = row.row_id;
            let Some(att_sl) = subnodes.get(&att_nid) else {
                if self.read_mode == ReadMode::Strict {
                    return Err(PstError::Corrupted(
                        "attachment table references missing subnode",
                    ));
                }
                continue;
            };
            let (att_pc, deferred_bid) = match PropertyContext::read_from_reader_deferring(
                &mut self.ndb,
                att_sl.bid_data,
                att_sl.bid_sub,
                Some(PR_ATTACH_DATA_BIN),
            ) {
                Ok(pair) => pair,
                Err(_) if self.read_mode == ReadMode::BestEffort => continue,
                Err(e) => return Err(e),
            };

            let method = att_pc.get_u32(PR_ATTACH_METHOD).unwrap_or(ATTACH_BY_VALUE);
            let filename = att_pc
                .get_string(PR_ATTACH_LONG_FILENAME)
                .or_else(|| att_pc.get_string(PR_ATTACH_FILENAME))
                .or_else(|| att_pc.get_string(PR_DISPLAY_NAME))
                .unwrap_or_else(|| {
                    if method == ATTACH_EMBEDDED_MSG {
                        String::from("attached_message.eml")
                    } else {
                        String::from("attachment.bin")
                    }
                });
            let mime_type = att_pc.get_string(PR_ATTACH_MIME_TAG).unwrap_or_else(|| {
                if method == ATTACH_EMBEDDED_MSG {
                    String::from("message/rfc822")
                } else {
                    String::from("application/octet-stream")
                }
            });
            let content_id = att_pc.get_string(PR_ATTACH_CONTENT_ID);

            let data = if method == ATTACH_EMBEDDED_MSG {
                let mut embedded = None;
                if let Some(obj_bytes) = att_pc.get_binary(PR_ATTACH_DATA_OBJ)
                    && obj_bytes.len() >= 4
                {
                    let emb_nid = u32::from_le_bytes(obj_bytes[0..4].try_into().unwrap());
                    let emb_res = self.ndb.read_subnodes(att_sl.bid_sub).and_then(|att_subs| {
                        let emb_sl = att_subs
                            .get(&emb_nid)
                            .ok_or(PstError::NotFound("embedded message subnode"))?;
                        self.read_message_from_bids(emb_nid, emb_sl.bid_data, emb_sl.bid_sub, 1)
                    });
                    match emb_res {
                        Ok(emb_msg) => embedded = Some(Box::new(emb_msg)),
                        Err(_) if self.read_mode == ReadMode::BestEffort => {}
                        Err(e) => return Err(e),
                    }
                }
                match embedded {
                    Some(emb) => AttachmentDataRef::Embedded(emb),
                    None => AttachmentDataRef::Inline(Vec::new()),
                }
            } else if let Some(bid) = deferred_bid {
                AttachmentDataRef::StreamBid(bid)
            } else {
                let bytes = att_pc
                    .get_binary(PR_ATTACH_DATA_BIN)
                    .map(|b| b.to_vec())
                    .unwrap_or_default();
                AttachmentDataRef::Inline(bytes)
            };

            let size_bytes = att_pc.get_u32(PR_ATTACH_SIZE).or(match &data {
                AttachmentDataRef::Inline(b) => u32::try_from(b.len()).ok(),
                _ => None,
            });

            out.push(AttachmentStreamRef {
                att_nid,
                filename,
                mime_type,
                content_id,
                size_bytes,
                data,
            });
        }

        Ok(out)
    }

    /// Reads only the recipient table of `message_nid` without loading bodies or attachments.
    pub fn read_recipients(&mut self, message_nid: u32) -> PstResult<Vec<MapiRecipient>> {
        let entry = *self
            .ndb
            .get_node(message_nid)
            .ok_or(PstError::NotFound("message NID"))?;
        let subnodes = self.ndb.read_subnodes(entry.bid_sub)?;
        let Some(recip_sl) = subnodes.get(&NID_RECIPIENT_TABLE) else {
            return Ok(Vec::new());
        };
        if recip_sl.bid_data == 0 {
            return Ok(Vec::new());
        }
        let tc = match TableContext::read_from_reader(
            &mut self.ndb,
            recip_sl.bid_data,
            recip_sl.bid_sub,
        ) {
            Ok(tc) => tc,
            Err(_) if self.read_mode == ReadMode::BestEffort => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut recipients = Vec::with_capacity(tc.rows.len());
        for row in tc.rows {
            let rtype = row
                .get_u32(PR_RECIPIENT_TYPE)
                .map(RecipientType::from_mapi)
                .unwrap_or(RecipientType::To);
            let display_name = row
                .cols
                .get(&PR_DISPLAY_NAME)
                .and_then(|p| decode_prop_string(p.prop_type, &p.data))
                .unwrap_or_default();
            let email_address = prefer_smtp_address(
                row.cols
                    .get(&PR_SMTP_ADDRESS)
                    .and_then(|p| decode_prop_string(p.prop_type, &p.data)),
                row.cols
                    .get(&PR_EMAIL_ADDRESS)
                    .and_then(|p| decode_prop_string(p.prop_type, &p.data)),
            )
            .unwrap_or_default();
            let addr_type = row
                .cols
                .get(&PR_ADDRTYPE)
                .and_then(|p| decode_prop_string(p.prop_type, &p.data))
                .unwrap_or_else(|| String::from("SMTP"));
            recipients.push(MapiRecipient {
                recipient_type: rtype,
                display_name,
                email_address,
                addr_type,
            });
        }
        Ok(recipients)
    }

    /// Reads a complete message (metadata, bodies, recipients, headers, Named Properties) with
    /// **lazy** attachment references ([`AttachmentStreamRef`]), never loading large binary
    /// attachment blobs into RAM.
    pub fn read_message_lazy(&mut self, message_nid: u32) -> PstResult<MapiMessageLazy> {
        let entry = *self
            .ndb
            .get_node(message_nid)
            .ok_or(PstError::NotFound("message NID"))?;
        let pc = PropertyContext::read_from_reader(&mut self.ndb, entry.bid_data, entry.bid_sub)?;
        let recipients = self.read_recipients(message_nid)?;
        let attachments = self.list_message_attachments(message_nid)?;

        let rtf_compressed = pc.get_binary(PR_RTF_COMPRESSED).map(|b| b.to_vec());
        let mut body_html = pc.get(PR_BODY_HTML).map(|p| {
            decode_prop_string(p.prop_type, &p.data)
                .unwrap_or_else(|| String::from_utf8_lossy(&p.data).into_owned())
        });
        if body_html.is_none()
            && let Some(rtf_comp) = &rtf_compressed
            && let Ok(rtf_raw) = decompress_rtf(rtf_comp)
        {
            body_html = extract_html_from_rtf(&rtf_raw);
        }

        let mut extra_props = BTreeMap::new();
        for (&pid, raw) in &pc.props {
            if pid >= 0x8000
                || matches!(
                    pid,
                    PR_START_DATE
                        | PR_END_DATE
                        | PR_DISPLAY_NAME
                        | PR_EMAIL_ADDRESS
                        | PR_GIVEN_NAME
                        | PR_SURNAME
                        | PR_COMPANY_NAME
                        | PR_TITLE
                        | PR_BUSINESS_TELEPHONE_NUMBER
                        | PR_HOME_TELEPHONE_NUMBER
                        | PR_MOBILE_TELEPHONE_NUMBER
                        | PR_LOCATION
                )
            {
                extra_props.insert(pid, raw.clone());
            }
        }

        Ok(MapiMessageLazy {
            nid: message_nid,
            message_class: pc
                .get_string(PR_MESSAGE_CLASS)
                .unwrap_or_else(|| String::from("IPM.Note")),
            subject: pc
                .get_string(PR_SUBJECT)
                .map(|s| String::from(clean_mapi_subject(&s)))
                .unwrap_or_default(),
            body_plain: pc.get_string(PR_BODY),
            body_html,
            sender_name: pc
                .get_string(PR_SENDER_NAME)
                .or_else(|| pc.get_string(PR_SENT_REPRESENTING_NAME)),
            sender_email: prefer_smtp_address(
                pc.get_string(PR_SENDER_SMTP_ADDRESS)
                    .or_else(|| pc.get_string(PR_SENT_REPRESENTING_SMTP_ADDRESS)),
                pc.get_string(PR_SENDER_EMAIL_ADDRESS)
                    .or_else(|| pc.get_string(PR_SENT_REPRESENTING_EMAIL_ADDRESS)),
            ),
            recipients,
            attachments,
            delivery_time: pc
                .get_u64(PR_MESSAGE_DELIVERY_TIME)
                .map(filetime_to_unix_secs),
            submit_time: pc.get_u64(PR_CLIENT_SUBMIT_TIME).map(filetime_to_unix_secs),
            message_flags: pc.get_u32(PR_MESSAGE_FLAGS).unwrap_or(MSGFLAG_READ),
            importance: pc.get_u32(PR_IMPORTANCE).unwrap_or(1),
            sensitivity: pc.get_u32(PR_SENSITIVITY).unwrap_or(0),
            internet_message_id: pc.get_string(PR_INTERNET_MESSAGE_ID),
            in_reply_to: pc.get_string(PR_IN_REPLY_TO_ID),
            transport_headers: pc.get_string(PR_TRANSPORT_MESSAGE_HEADERS),
            rtf_compressed,
            extra_props,
        })
    }

    /// Reads an attachment's payload bytes up to `max_bytes`, failing with
    /// [`PstError::InvalidOperation`] if the payload exceeds `max_bytes`.
    pub fn read_attachment_bytes(
        &mut self,
        data: &AttachmentDataRef,
        max_bytes: usize,
    ) -> PstResult<Vec<u8>> {
        match data {
            AttachmentDataRef::Inline(bytes) => {
                if bytes.len() > max_bytes {
                    return Err(PstError::InvalidOperation("attachment exceeds max_bytes"));
                }
                Ok(bytes.clone())
            }
            AttachmentDataRef::Embedded(msg) => {
                let bytes = crate::eml::write_eml(msg);
                if bytes.len() > max_bytes {
                    return Err(PstError::InvalidOperation("attachment exceeds max_bytes"));
                }
                Ok(bytes)
            }
            AttachmentDataRef::StreamBid(bid) => {
                let mut stream = self.open_attachment_stream(*bid)?;
                let total = stream.total_size()?;
                if total > max_bytes as u64 {
                    return Err(PstError::InvalidOperation("attachment exceeds max_bytes"));
                }
                let mut out = alloc::vec![0u8; total as usize];
                if !out.is_empty() {
                    stream.read_at(0, &mut out)?;
                }
                Ok(out)
            }
        }
    }

    /// Opens a leaf-by-leaf [`crate::io_ext::PstBlockRimRead`] stream over a deferred attachment BID.
    pub fn open_attachment_stream(
        &mut self,
        bid: u64,
    ) -> PstResult<crate::io_ext::PstBlockRimRead<'_, R>> {
        self.ndb.open_data_stream(bid)
    }

    /// Walks the entire IPM folder hierarchy recursively, returning `(path, FolderInfo)` pairs.
    /// Paths use `/` separators (e.g., `"Inbox"`, `"Archive/2025"`).
    pub fn walk_folders(&mut self) -> PstResult<Vec<(String, FolderInfo)>> {
        let mut out = Vec::new();
        let root_nid = self.ipm_subtree_nid;
        self.walk_folders_recursive(root_nid, "", &mut out, 0)?;
        Ok(out)
    }

    fn walk_folders_recursive(
        &mut self,
        parent_nid: u32,
        prefix: &str,
        out: &mut Vec<(String, FolderInfo)>,
        depth: usize,
    ) -> PstResult<()> {
        if depth > 64 {
            return Ok(());
        }
        let children = self.list_subfolders(parent_nid)?;
        for child in children {
            let path = if prefix.is_empty() {
                child.display_name.clone()
            } else {
                alloc::format!("{prefix}/{}", child.display_name)
            };
            let child_nid = child.nid;
            out.push((path.clone(), child));
            self.walk_folders_recursive(child_nid, &path, out, depth + 1)?;
        }
        Ok(())
    }
}
