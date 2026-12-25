// SPDX-License-Identifier: MIT

//! Deduplication keys and lightweight PC-only pre-filtered message reads.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;

use crate::error::PstResult;
use crate::filter::PstFilter;
use crate::mapi::{MapiMessage, MapiMessageLazy, MapiStore};
use rimio::{RimIO, RimRead};

/// Computes the deduplication key from lightweight message metadata.
pub(super) fn dedup_key_from_parts(
    internet_message_id: Option<&str>,
    sender_email: Option<&str>,
    subject: &str,
    timestamp: Option<i64>,
    size: u32,
) -> String {
    if let Some(mid) = internet_message_id
        && !mid.is_empty()
    {
        return format!("mid:{}", mid.trim());
    }
    let sender = sender_email
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    format!(
        "sig:{}:{}:{}:{}",
        sender,
        subject,
        timestamp.unwrap_or(0),
        size
    )
}

/// Computes the deduplication key for a `MapiMessage`.
pub fn message_dedup_key(msg: &MapiMessage) -> String {
    dedup_key_from_parts(
        msg.internet_message_id.as_deref(),
        msg.sender_email.as_deref(),
        &msg.subject,
        msg.timestamp(),
        msg.estimated_size(),
    )
}

/// Pre-indexes existing message deduplication keys in `dst_io` using lightweight PC summaries
/// (never reads message bodies or attachments).
pub(super) fn index_existing_keys<IO: RimIO + ?Sized>(
    dst_io: &mut IO,
    seen_keys: &mut BTreeSet<String>,
) -> PstResult<()> {
    let mut dst_reader = MapiStore::open(dst_io)?;
    // Index root-level messages stored directly under ipm_subtree_nid
    let root_nid = dst_reader.ipm_subtree_nid;
    for mid in dst_reader.list_message_nids(root_nid)? {
        if let Ok(s) = dst_reader.read_message_summary(mid) {
            seen_keys.insert(dedup_key_from_parts(
                s.internet_message_id.as_deref(),
                s.sender_email.as_deref(),
                &s.subject,
                s.timestamp,
                s.size,
            ));
        }
    }
    for (_fpath, finfo) in dst_reader.walk_folders()? {
        for mid in dst_reader.list_message_nids(finfo.nid)? {
            if let Ok(s) = dst_reader.read_message_summary(mid) {
                seen_keys.insert(dedup_key_from_parts(
                    s.internet_message_id.as_deref(),
                    s.sender_email.as_deref(),
                    &s.subject,
                    s.timestamp,
                    s.size,
                ));
            }
        }
    }
    Ok(())
}

/// Outcome of a pre-filtered, deduplicated, resilient message read.
#[allow(dead_code)]
pub(super) enum ReadDecision {
    Copy(Box<MapiMessage>),
    SkippedFilter,
    SkippedDuplicate,
    Failed,
}

/// Outcome of a pre-filtered, deduplicated, resilient **lazy** message read (no large attachment blobs loaded).
pub(super) enum ReadLazyDecision {
    Copy(Box<MapiMessageLazy>),
    SkippedFilter,
    SkippedDuplicate,
    Failed,
}

/// Reads only the message Property Context summary first (0 subnode/attachment I/O),
/// loading the full message only when it passes filter and deduplication checks.
#[allow(dead_code)]
pub(super) fn try_read_filtered_message<R: RimRead>(
    reader: &mut MapiStore<R>,
    msg_nid: u32,
    filter: &PstFilter,
    seen_keys: &mut BTreeSet<String>,
) -> PstResult<ReadDecision> {
    let summary = match reader.read_message_summary(msg_nid) {
        Ok(s) => s,
        Err(_) if filter.skip_corrupted => return Ok(ReadDecision::Failed),
        Err(e) => return Err(e),
    };

    if !filter.matches_summary(&summary) {
        return Ok(ReadDecision::SkippedFilter);
    }

    let summary_key = if filter.deduplicate {
        let k = dedup_key_from_parts(
            summary.internet_message_id.as_deref(),
            summary.sender_email.as_deref(),
            &summary.subject,
            summary.timestamp,
            summary.size,
        );
        if seen_keys.contains(&k) {
            return Ok(ReadDecision::SkippedDuplicate);
        }
        Some(k)
    } else {
        None
    };

    let msg = match reader.read_message(msg_nid) {
        Ok(m) => m,
        Err(_) if filter.skip_corrupted => return Ok(ReadDecision::Failed),
        Err(e) => return Err(e),
    };

    if let Some(k) = summary_key {
        seen_keys.insert(k);
    }
    Ok(ReadDecision::Copy(Box::new(msg)))
}

/// Same as [`try_read_filtered_message`], but reads [`MapiMessageLazy`] so large subnode-backed
/// attachments remain deferred for streaming copy via `PstBlockRimRead`.
pub(super) fn try_read_filtered_message_lazy<R: RimRead>(
    reader: &mut MapiStore<R>,
    msg_nid: u32,
    filter: &PstFilter,
    seen_keys: &mut BTreeSet<String>,
) -> PstResult<ReadLazyDecision> {
    let summary = match reader.read_message_summary(msg_nid) {
        Ok(s) => s,
        Err(_) if filter.skip_corrupted => return Ok(ReadLazyDecision::Failed),
        Err(e) => return Err(e),
    };

    if !filter.matches_summary(&summary) {
        return Ok(ReadLazyDecision::SkippedFilter);
    }

    let summary_key = if filter.deduplicate {
        let k = dedup_key_from_parts(
            summary.internet_message_id.as_deref(),
            summary.sender_email.as_deref(),
            &summary.subject,
            summary.timestamp,
            summary.size,
        );
        if seen_keys.contains(&k) {
            return Ok(ReadLazyDecision::SkippedDuplicate);
        }
        Some(k)
    } else {
        None
    };

    let msg = match reader.read_message_lazy(msg_nid) {
        Ok(m) => m,
        Err(_) if filter.skip_corrupted => return Ok(ReadLazyDecision::Failed),
        Err(e) => return Err(e),
    };

    if let Some(k) = summary_key {
        seen_keys.insert(k);
    }
    Ok(ReadLazyDecision::Copy(Box::new(msg)))
}
