// SPDX-License-Identifier: MIT

//! High-level MAPI data model: folders, messages, recipients, and attachments.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ltp::RawProp;
use crate::mapi::props::{MAPI_BCC, MAPI_CC, MAPI_TO, MSGFLAG_READ};

/// Recipient type (`To`, `Cc`, `Bcc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipientType {
    To,
    Cc,
    Bcc,
}

impl RecipientType {
    pub fn from_mapi(v: u32) -> Self {
        match v {
            MAPI_CC => Self::Cc,
            MAPI_BCC => Self::Bcc,
            _ => Self::To,
        }
    }

    pub const fn to_mapi(self) -> u32 {
        match self {
            Self::To => MAPI_TO,
            Self::Cc => MAPI_CC,
            Self::Bcc => MAPI_BCC,
        }
    }
}

/// Message recipient entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapiRecipient {
    pub recipient_type: RecipientType,
    pub display_name: String,
    pub email_address: String,
    pub addr_type: String,
}

impl Default for MapiRecipient {
    fn default() -> Self {
        Self {
            recipient_type: RecipientType::To,
            display_name: String::new(),
            email_address: String::new(),
            addr_type: String::from("SMTP"),
        }
    }
}

impl MapiRecipient {
    /// Creates an SMTP recipient (alias for [`Self::smtp`]).
    pub fn new(
        recipient_type: RecipientType,
        display_name: impl Into<String>,
        email: impl Into<String>,
    ) -> Self {
        Self::smtp(recipient_type, display_name, email)
    }

    pub fn smtp(
        recipient_type: RecipientType,
        display_name: impl Into<String>,
        email: impl Into<String>,
    ) -> Self {
        let email = email.into();
        let name = display_name.into();
        Self {
            recipient_type,
            display_name: if name.is_empty() { email.clone() } else { name },
            email_address: email,
            addr_type: String::from("SMTP"),
        }
    }

    /// Shorthand for a `To` SMTP recipient.
    pub fn to(display_name: impl Into<String>, email: impl Into<String>) -> Self {
        Self::smtp(RecipientType::To, display_name, email)
    }

    /// Shorthand for a `Cc` SMTP recipient.
    pub fn cc(display_name: impl Into<String>, email: impl Into<String>) -> Self {
        Self::smtp(RecipientType::Cc, display_name, email)
    }

    /// Shorthand for a `Bcc` SMTP recipient.
    pub fn bcc(display_name: impl Into<String>, email: impl Into<String>) -> Self {
        Self::smtp(RecipientType::Bcc, display_name, email)
    }
}

/// Message attachment (file, inline binary payload, or embedded MAPI message).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapiAttachment {
    pub filename: String,
    pub mime_type: String,
    pub content_id: Option<String>,
    pub data: Vec<u8>,
    /// Present when `PR_ATTACH_METHOD == ATTACH_EMBEDDED_MSG` (an email attached inside another email).
    pub embedded_message: Option<Box<MapiMessage>>,
}

impl MapiAttachment {
    pub fn new(filename: impl Into<String>, mime_type: impl Into<String>, data: Vec<u8>) -> Self {
        Self {
            filename: filename.into(),
            mime_type: mime_type.into(),
            content_id: None,
            data,
            embedded_message: None,
        }
    }

    /// Sets the `Content-ID` for inline attachments (`cid:...`).
    pub fn with_content_id(mut self, cid: impl Into<String>) -> Self {
        self.content_id = Some(cid.into());
        self
    }

    /// Creates an attachment wrapping an embedded MAPI message (`ATTACH_EMBEDDED_MSG`).
    pub fn embedded(filename: impl Into<String>, msg: MapiMessage) -> Self {
        Self {
            filename: filename.into(),
            mime_type: String::from("message/rfc822"),
            content_id: None,
            data: Vec::new(),
            embedded_message: Some(Box::new(msg)),
        }
    }
}

/// High-level MAPI Email Message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapiMessage {
    /// Original NID in source PST/OST (0 for newly constructed messages).
    pub nid: u32,
    pub message_class: String,
    pub subject: String,
    pub body_plain: Option<String>,
    pub body_html: Option<String>,
    pub sender_name: Option<String>,
    pub sender_email: Option<String>,
    pub recipients: Vec<MapiRecipient>,
    pub attachments: Vec<MapiAttachment>,
    /// Unix timestamp (seconds UTC) of delivery.
    pub delivery_time: Option<i64>,
    /// Unix timestamp (seconds UTC) of client submission.
    pub submit_time: Option<i64>,
    pub message_flags: u32,
    pub importance: u32,
    pub sensitivity: u32,
    pub internet_message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub transport_headers: Option<String>,
    /// Raw `PR_RTF_COMPRESSED` payload (preserved losslessly on `.ost` → `.pst` copy).
    pub rtf_compressed: Option<Vec<u8>>,
    /// Named properties (`0x8000..=0xFFFE`) and extra MAPI properties (categories, flags, calendar/contact fields).
    pub extra_props: BTreeMap<u16, RawProp>,
}

impl Default for MapiMessage {
    fn default() -> Self {
        Self {
            nid: 0,
            message_class: String::from("IPM.Note"),
            subject: String::new(),
            body_plain: None,
            body_html: None,
            sender_name: None,
            sender_email: None,
            recipients: Vec::new(),
            attachments: Vec::new(),
            delivery_time: None,
            submit_time: None,
            message_flags: MSGFLAG_READ,
            importance: 1,
            sensitivity: 0,
            internet_message_id: None,
            in_reply_to: None,
            transport_headers: None,
            rtf_compressed: None,
            extra_props: BTreeMap::new(),
        }
    }
}

impl MapiMessage {
    /// Creates a new `IPM.Note` message with the given `subject`.
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            ..Self::default()
        }
    }

    /// Sets the plain-text body (`PR_BODY`).
    pub fn body_plain(mut self, body: impl Into<String>) -> Self {
        self.body_plain = Some(body.into());
        self
    }

    /// Sets the HTML body (`PR_BODY_HTML`).
    pub fn body_html(mut self, html: impl Into<String>) -> Self {
        self.body_html = Some(html.into());
        self
    }

    /// Sets sender display name and SMTP email address.
    pub fn sender(mut self, name: impl Into<String>, email: impl Into<String>) -> Self {
        self.sender_name = Some(name.into());
        self.sender_email = Some(email.into());
        self
    }

    /// Adds a `To` SMTP recipient.
    pub fn to(mut self, name: impl Into<String>, email: impl Into<String>) -> Self {
        self.recipients.push(MapiRecipient::to(name, email));
        self
    }

    /// Adds a `Cc` SMTP recipient.
    pub fn cc(mut self, name: impl Into<String>, email: impl Into<String>) -> Self {
        self.recipients.push(MapiRecipient::cc(name, email));
        self
    }

    /// Adds a `Bcc` SMTP recipient.
    pub fn bcc(mut self, name: impl Into<String>, email: impl Into<String>) -> Self {
        self.recipients.push(MapiRecipient::bcc(name, email));
        self
    }

    /// Adds an attachment.
    pub fn attachment(mut self, att: MapiAttachment) -> Self {
        self.attachments.push(att);
        self
    }

    /// Sets delivery and submit timestamps from an `OffsetDateTime`.
    pub fn sent_at(mut self, dt: time::OffsetDateTime) -> Self {
        let ts = dt.unix_timestamp();
        self.delivery_time = Some(ts);
        self.submit_time = Some(ts);
        self
    }

    /// Sets delivery and submit timestamps from Unix seconds UTC.
    pub fn sent_at_unix(mut self, unix_secs: i64) -> Self {
        self.delivery_time = Some(unix_secs);
        self.submit_time = Some(unix_secs);
        self
    }

    /// Sets `PR_INTERNET_MESSAGE_ID`.
    pub fn message_id(mut self, id: impl Into<String>) -> Self {
        self.internet_message_id = Some(id.into());
        self
    }

    /// Returns the best available timestamp (delivery_time, falling back to submit_time).
    #[inline]
    pub fn timestamp(&self) -> Option<i64> {
        self.delivery_time.or(self.submit_time)
    }

    /// Approximate message size in bytes (used for `PR_MESSAGE_SIZE`).
    pub fn estimated_size(&self) -> u32 {
        let mut total = self.subject.len();
        if let Some(p) = &self.body_plain {
            total += p.len();
        }
        if let Some(h) = &self.body_html {
            total += h.len();
        }
        for att in &self.attachments {
            total += att.data.len() + att.filename.len();
        }
        total.min(u32::MAX as usize) as u32
    }

    /// Formats the `PR_DISPLAY_TO` / `CC` / `BCC` string for the given recipient type.
    pub fn display_recipients(&self, kind: RecipientType) -> String {
        let names: Vec<&str> = self
            .recipients
            .iter()
            .filter(|r| r.recipient_type == kind)
            .map(|r| {
                if !r.display_name.is_empty() {
                    r.display_name.as_str()
                } else {
                    r.email_address.as_str()
                }
            })
            .collect();
        names.join("; ")
    }
}

/// Summary metadata for a folder in a PST/OST store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderInfo {
    pub nid: u32,
    pub parent_nid: u32,
    pub display_name: String,
    pub container_class: Option<String>,
    pub content_count: u32,
    pub unread_count: u32,
    pub has_subfolders: bool,
}
