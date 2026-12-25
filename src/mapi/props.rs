// SPDX-License-Identifier: MIT

//! `[MS-PST]` & `[MS-OXPROPS]` MAPI NIDs, Property IDs, flags, and FILETIME helpers.

// ── NID Types ([MS-PST] §2.2.2.1) ────────────────────────────────────────────
pub const NID_TYPE_HID: u8 = 0x00;
pub const NID_TYPE_INTERNAL: u8 = 0x01;
pub const NID_TYPE_NORMAL_FOLDER: u8 = 0x02;
pub const NID_TYPE_SEARCH_FOLDER: u8 = 0x03;
pub const NID_TYPE_NORMAL_MESSAGE: u8 = 0x04;
pub const NID_TYPE_ATTACHMENT: u8 = 0x05;
pub const NID_TYPE_SEARCH_UPDATE_QUEUE: u8 = 0x06;
pub const NID_TYPE_SEARCH_CRITERIA_OBJECT: u8 = 0x07;
pub const NID_TYPE_ASSOC_MESSAGE: u8 = 0x08;
pub const NID_TYPE_HIERARCHY_TABLE: u8 = 0x0D;
pub const NID_TYPE_CONTENTS_TABLE: u8 = 0x0E;
pub const NID_TYPE_ASSOC_CONTENTS_TABLE: u8 = 0x0F;
pub const NID_TYPE_SEARCH_CONTENTS_TABLE: u8 = 0x10;
pub const NID_TYPE_ATTACHMENT_TABLE: u8 = 0x11;
pub const NID_TYPE_RECIPIENT_TABLE: u8 = 0x12;
pub const NID_TYPE_LTP: u8 = 0x1F;

// ── Special Internal NIDs ([MS-PST] §2.4.1) ──────────────────────────────────
pub const NID_MESSAGE_STORE: u32 = 0x0021;
pub const NID_NAME_TO_ID_MAP: u32 = 0x0061;
pub const NID_ROOT_FOLDER: u32 = 0x0122;
pub const NID_SEARCH_MANAGEMENT_QUEUE: u32 = 0x01E1;
pub const NID_SEARCH_ACTIVITY_LIST: u32 = 0x0201;
pub const NID_SEARCH_DOMAIN_OBJECT: u32 = 0x0261;
pub const NID_SEARCH_GATHERER_QUEUE: u32 = 0x0281;
pub const NID_SEARCH_GATHERER_DESCRIPTOR: u32 = 0x02A1;
pub const NID_ATTACHMENT_TABLE: u32 = 0x0671;
pub const NID_RECIPIENT_TABLE: u32 = 0x0692;

/// Returns the NID type (lower 5 bits).
#[inline]
pub const fn nid_type(nid: u32) -> u8 {
    (nid & 0x1F) as u8
}

/// Derives a folder's Hierarchy Table NID (`0x0D`) from its folder NID.
#[inline]
pub const fn folder_hierarchy_nid(folder_nid: u32) -> u32 {
    (folder_nid & !0x1F) | (NID_TYPE_HIERARCHY_TABLE as u32)
}

/// Derives a folder's Contents Table NID (`0x0E`) from its folder NID.
#[inline]
pub const fn folder_contents_nid(folder_nid: u32) -> u32 {
    (folder_nid & !0x1F) | (NID_TYPE_CONTENTS_TABLE as u32)
}

/// Derives a folder's Associated Contents (FAI) Table NID (`0x0F`) from its folder NID.
#[inline]
pub const fn folder_assoc_contents_nid(folder_nid: u32) -> u32 {
    (folder_nid & !0x1F) | (NID_TYPE_ASSOC_CONTENTS_TABLE as u32)
}

// ── MAPI Property IDs ([MS-OXPROPS]) ─────────────────────────────────────────
pub const PR_IMPORTANCE: u16 = 0x0017;
pub const PR_MESSAGE_CLASS: u16 = 0x001A;
pub const PR_SENSITIVITY: u16 = 0x0036;
pub const PR_SUBJECT: u16 = 0x0037;
pub const PR_CLIENT_SUBMIT_TIME: u16 = 0x0039;
pub const PR_SENT_REPRESENTING_NAME: u16 = 0x0042;
pub const PR_START_DATE: u16 = 0x0060;
pub const PR_END_DATE: u16 = 0x0061;
pub const PR_SENT_REPRESENTING_ADDRTYPE: u16 = 0x0064;
pub const PR_SENT_REPRESENTING_EMAIL_ADDRESS: u16 = 0x0065;
pub const PR_CONVERSATION_TOPIC: u16 = 0x0070;
pub const PR_TRANSPORT_MESSAGE_HEADERS: u16 = 0x007D;

// Contact / Appointment / Task standard properties
pub const PR_GIVEN_NAME: u16 = 0x3A06;
pub const PR_BUSINESS_TELEPHONE_NUMBER: u16 = 0x3A08;
pub const PR_HOME_TELEPHONE_NUMBER: u16 = 0x3A09;
pub const PR_LOCATION: u16 = 0x3A0D;
pub const PR_SURNAME: u16 = 0x3A11;
pub const PR_COMPANY_NAME: u16 = 0x3A16;
pub const PR_TITLE: u16 = 0x3A17;
pub const PR_MOBILE_TELEPHONE_NUMBER: u16 = 0x3A1C;
/// Multi-valued categories/keywords tag (`PT_MV_UNICODE`).
pub const PR_KEYWORDS_MV: u16 = 0x8002;
/// Task completion flag (`PT_BOOLEAN`).
pub const PR_TASK_COMPLETE: u16 = 0x8003;
/// Task completion percentage 0..=100 (`PT_LONG`).
pub const PR_TASK_PERCENT: u16 = 0x8004;
/// Appointment all-day flag (`PT_BOOLEAN`).
pub const PR_APPT_ALL_DAY: u16 = 0x8005;

pub const PR_RECIPIENT_TYPE: u16 = 0x0C15;
pub const PR_SENDER_NAME: u16 = 0x0C1A;
pub const PR_SENDER_ADDRTYPE: u16 = 0x0C1E;
pub const PR_SENDER_EMAIL_ADDRESS: u16 = 0x0C1F;

pub const PR_DISPLAY_BCC: u16 = 0x0E02;
pub const PR_DISPLAY_CC: u16 = 0x0E03;
pub const PR_DISPLAY_TO: u16 = 0x0E04;
pub const PR_MESSAGE_DELIVERY_TIME: u16 = 0x0E06;
pub const PR_MESSAGE_FLAGS: u16 = 0x0E07;
pub const PR_MESSAGE_SIZE: u16 = 0x0E08;
pub const PR_MESSAGE_STATUS: u16 = 0x0E17;
pub const PR_HASATTACH: u16 = 0x0E1B;
pub const PR_NORMALIZED_SUBJECT: u16 = 0x0E1D;
pub const PR_ATTACH_SIZE: u16 = 0x0E20;
pub const PR_ATTACH_NUM: u16 = 0x0E21;

pub const PR_RECORD_KEY: u16 = 0x0FF9;
pub const PR_OBJECT_TYPE: u16 = 0x0FFE;

pub const PR_BODY: u16 = 0x1000;
pub const PR_RTF_COMPRESSED: u16 = 0x1009;
pub const PR_BODY_HTML: u16 = 0x1013;
pub const PR_INTERNET_MESSAGE_ID: u16 = 0x1035;
pub const PR_IN_REPLY_TO_ID: u16 = 0x1042;

pub const PR_DISPLAY_NAME: u16 = 0x3001;
pub const PR_ADDRTYPE: u16 = 0x3002;
pub const PR_EMAIL_ADDRESS: u16 = 0x3003;
pub const PR_CREATION_TIME: u16 = 0x3007;
pub const PR_LAST_MODIFICATION_TIME: u16 = 0x3008;
pub const PR_SEARCH_KEY: u16 = 0x300B;

pub const PR_VALID_FOLDER_MASK: u16 = 0x35DF;
pub const PR_IPM_SUBTREE_ENTRYID: u16 = 0x35E0;
pub const PR_IPM_OUTBOX_ENTRYID: u16 = 0x35E2;
pub const PR_IPM_WASTEBASKET_ENTRYID: u16 = 0x35E3;
pub const PR_IPM_SENTMAIL_ENTRYID: u16 = 0x35E4;
pub const PR_FINDER_ENTRYID: u16 = 0x35E7;

pub const PR_CONTENT_COUNT: u16 = 0x3602;
pub const PR_CONTENT_UNREAD: u16 = 0x3603;
pub const PR_SUBFOLDERS: u16 = 0x360A;
pub const PR_CONTAINER_CLASS: u16 = 0x3613;

pub const PR_ATTACH_DATA_BIN: u16 = 0x3701;
pub const PR_ATTACH_DATA_OBJ: u16 = 0x3701; // PT_OBJECT (0x000D) when ATTACH_EMBEDDED_MSG
pub const PR_ATTACH_FILENAME: u16 = 0x3704;
pub const PR_ATTACH_METHOD: u16 = 0x3705;
pub const PR_ATTACH_LONG_FILENAME: u16 = 0x3707;
pub const PR_RENDERING_POSITION: u16 = 0x370B;
pub const PR_ATTACH_MIME_TAG: u16 = 0x370E;
pub const PR_ATTACH_CONTENT_ID: u16 = 0x3712;

pub const PR_DISPLAY_TYPE: u16 = 0x3900;
/// Exchange SMTP address on recipients (`PT_UNICODE` / `PT_STRING8`).
pub const PR_SMTP_ADDRESS: u16 = 0x39FE;
pub const PR_INTERNET_CPID: u16 = 0x3FDE;
/// Exchange SMTP address of the message sender (`PT_UNICODE` / `PT_STRING8`).
pub const PR_SENDER_SMTP_ADDRESS: u16 = 0x5D01;
/// Exchange SMTP address of the sent-representing user (`PT_UNICODE` / `PT_STRING8`).
pub const PR_SENT_REPRESENTING_SMTP_ADDRESS: u16 = 0x5D02;

pub const PR_LTP_ROW_ID: u16 = 0x67F2;
pub const PR_LTP_ROW_VER: u16 = 0x67F3;
pub const PR_PST_PASSWORD: u16 = 0x67FF;

// Name-to-ID map properties (NID 0x0061)
pub const PR_NAMEID_BUCKET_COUNT: u16 = 0x0001;
pub const PR_NAMEID_STREAM_GUID: u16 = 0x0002;
pub const PR_NAMEID_STREAM_ENTRY: u16 = 0x0003;
pub const PR_NAMEID_STREAM_STRING: u16 = 0x0004;

// ── Message & Attachment Flags ───────────────────────────────────────────────
pub const MSGFLAG_READ: u32 = 0x0000_0001;
pub const MSGFLAG_UNMODIFIED: u32 = 0x0000_0002;
pub const MSGFLAG_HASATTACH: u32 = 0x0000_0010;
pub const MSGFLAG_FROMME: u32 = 0x0000_0020;

pub const ATTACH_BY_VALUE: u32 = 1;
pub const ATTACH_EMBEDDED_MSG: u32 = 5;

pub const MAPI_TO: u32 = 1;
pub const MAPI_CC: u32 = 2;
pub const MAPI_BCC: u32 = 3;

pub const MAPI_MAILUSER: u32 = 6;

// ── EntryID helpers ([MS-PST] §2.4.3.2) ──────────────────────────────────────

/// Builds a 24-byte PST EntryID from the 16-byte store `record_key` and `nid`.
pub fn make_entry_id(record_key: &[u8; 16], nid: u32) -> [u8; 24] {
    let mut out = [0u8; 24];
    out[4..20].copy_from_slice(record_key);
    out[20..24].copy_from_slice(&nid.to_le_bytes());
    out
}

/// Extracts the 32-bit `nid` from a 24-byte PST EntryID.
pub fn entry_id_nid(entry_id: &[u8]) -> Option<u32> {
    if entry_id.len() < 24 {
        return None;
    }
    Some(u32::from_le_bytes(entry_id[20..24].try_into().unwrap()))
}

// ── Windows FILETIME <-> Unix timestamp conversion ───────────────────────────

/// 100-nanosecond intervals between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;
const TICKS_PER_SEC: u64 = 10_000_000;

/// Converts a Unix timestamp (seconds since 1970-01-01 UTC) to Windows FILETIME (`PT_SYSTIME`).
#[inline]
pub fn unix_secs_to_filetime(unix_secs: i64) -> u64 {
    if unix_secs >= 0 {
        FILETIME_UNIX_EPOCH.saturating_add((unix_secs as u64).saturating_mul(TICKS_PER_SEC))
    } else {
        FILETIME_UNIX_EPOCH.saturating_sub(unix_secs.unsigned_abs().saturating_mul(TICKS_PER_SEC))
    }
}

/// Converts a Windows FILETIME (`PT_SYSTIME`) to Unix timestamp (seconds since 1970-01-01 UTC).
#[inline]
pub fn filetime_to_unix_secs(ft: u64) -> i64 {
    if ft >= FILETIME_UNIX_EPOCH {
        ((ft - FILETIME_UNIX_EPOCH) / TICKS_PER_SEC) as i64
    } else {
        -(((FILETIME_UNIX_EPOCH - ft) / TICKS_PER_SEC) as i64)
    }
}

/// Strips the `[MS-PST]` §2.5.3.1.1.1 subject prefix (`\u{0001}<prefix_len_char>`) stored by Outlook
/// in `PR_SUBJECT` when a subject prefix (`RE:`, `FW:`, etc.) is encoded.
#[inline]
pub fn clean_mapi_subject(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix('\u{0001}') {
        let mut chars = rest.chars();
        chars.next();
        chars.as_str()
    } else {
        raw
    }
}

/// Selects the best SMTP address from an explicit Exchange SMTP property (`0x5D01`/`0x5D02`/`0x39FE`)
/// and a fallback MAPI address (`PR_SENDER_EMAIL_ADDRESS` / `PR_EMAIL_ADDRESS`), preferring any
/// valid `@` SMTP address over an Exchange X.500 DN (`/O=...`).
pub fn prefer_smtp_address(
    smtp: Option<alloc::string::String>,
    fallback: Option<alloc::string::String>,
) -> Option<alloc::string::String> {
    if let Some(s) = smtp.as_ref()
        && s.contains('@')
    {
        return smtp;
    }
    if let Some(f) = fallback.as_ref()
        && f.contains('@')
    {
        return fallback;
    }
    smtp.filter(|s| !s.is_empty())
        .or_else(|| fallback.filter(|s| !s.is_empty()))
}
