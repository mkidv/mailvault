// SPDX-License-Identifier: MIT

//! Summary statistics and progress snapshots for archive operations.

/// Summary statistics returned by archiving, merging, and compaction operations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveStats {
    pub folders_processed: usize,
    pub messages_copied: usize,
    pub messages_skipped_filter: usize,
    pub messages_skipped_duplicate: usize,
    /// Count of unreadable/corrupted messages skipped when `MailFilter::skip_corrupted` is enabled.
    pub messages_failed: usize,
    pub attachments_copied: usize,
}

/// Progress snapshot delivered to `*_with_progress` operations.
#[derive(Debug, Clone)]
pub struct ArchiveProgress<'a> {
    pub current_folder: &'a str,
    pub folders_done: usize,
    pub total_folders: usize,
    pub messages_copied: usize,
    pub messages_skipped: usize,
}
