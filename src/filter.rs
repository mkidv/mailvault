// SPDX-License-Identifier: MIT

//! `MailFilter`: rich, `no_std + alloc` mail archiving & search filter.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};

use crate::mapi::MapiMessage;

/// Lightweight message summary used for fast pre-filtering without loading bodies or attachments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageSummary {
    pub internet_message_id: Option<String>,
    pub subject: String,
    pub message_class: String,
    pub sender_name: Option<String>,
    pub sender_email: Option<String>,
    pub timestamp: Option<i64>,
    pub size: u32,
    pub has_attachments: bool,
    pub is_unread: bool,
}

/// Filter configuration for archiving, merging, splitting, compacting, and converting mail stores.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailFilter {
    /// Minimum timestamp (Unix seconds UTC, inclusive).
    pub after_unix: Option<i64>,
    /// Maximum timestamp (Unix seconds UTC, inclusive).
    pub before_unix: Option<i64>,
    /// Include only these folder paths or subtrees (empty = include all).
    pub include_folders: Vec<String>,
    /// Exclude these folder paths or subtrees.
    pub exclude_folders: Vec<String>,
    /// Minimum message size in bytes (inclusive).
    pub min_size: Option<u64>,
    /// Maximum message size in bytes (inclusive).
    pub max_size: Option<u64>,
    /// Case-insensitive substring match against sender name or email.
    pub sender_contains: Option<String>,
    /// Case-insensitive substring match against subject.
    pub subject_contains: Option<String>,
    /// Case-insensitive prefix/exact match against `PR_MESSAGE_CLASS` (e.g. `"IPM.Note"`).
    pub message_class: Option<String>,
    /// Require messages to have (`Some(true)`) or not have (`Some(false)`) attachments.
    pub has_attachments: Option<bool>,
    /// When `true`, only include unread messages.
    pub unread_only: bool,
    /// Skip duplicate messages (matched by `Message-ID` or `(subject, timestamp, size)`).
    pub deduplicate: bool,
    /// Skip unreadable/corrupted messages instead of aborting the operation.
    pub skip_corrupted: bool,
    /// Controls how corrupted sub-items (recipients, attachments, embedded messages) are handled.
    pub read_mode: crate::mapi::ReadMode,
}

/// Backwards-friendly alias.
pub type PstFilter = MailFilter;

impl MailFilter {
    /// Creates an empty filter matching all folders and messages.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Only include messages with timestamp `>= unix_secs` (Unix seconds UTC).
    #[inline]
    pub fn after_unix(mut self, unix_secs: i64) -> Self {
        self.after_unix = Some(unix_secs);
        self
    }

    /// Only include messages with timestamp `<= unix_secs` (Unix seconds UTC).
    #[inline]
    pub fn before_unix(mut self, unix_secs: i64) -> Self {
        self.before_unix = Some(unix_secs);
        self
    }

    /// Only include messages at or after `dt`.
    #[inline]
    pub fn after(mut self, dt: OffsetDateTime) -> Self {
        self.after_unix = Some(dt.unix_timestamp());
        self
    }

    /// Only include messages at or before `dt`.
    #[inline]
    pub fn before(mut self, dt: OffsetDateTime) -> Self {
        self.before_unix = Some(dt.unix_timestamp());
        self
    }

    /// Only include messages on or after `year-month-day 00:00:00 UTC`.
    pub fn after_date(mut self, year: i32, month: u8, day: u8) -> Self {
        if let Some(ts) = date_to_unix(year, month, day, false) {
            self.after_unix = Some(ts);
        }
        self
    }

    /// Only include messages on or before `year-month-day 23:59:59 UTC` (inclusive).
    pub fn before_date(mut self, year: i32, month: u8, day: u8) -> Self {
        if let Some(ts) = date_to_unix(year, month, day, true) {
            self.before_unix = Some(ts);
        }
        self
    }

    /// Only include messages within the inclusive calendar date range `start..=end`.
    pub fn date_range(self, start: (i32, u8, u8), end: (i32, u8, u8)) -> Self {
        self.after_date(start.0, start.1, start.2)
            .before_date(end.0, end.1, end.2)
    }

    /// Only include messages from the given calendar year (`YYYY-01-01`..=`YYYY-12-31` UTC).
    pub fn year(self, year: i32) -> Self {
        self.date_range((year, 1, 1), (year, 12, 31))
    }

    /// Restrict to a folder path (or subtree); may be called multiple times.
    pub fn include_folder(mut self, path: impl Into<String>) -> Self {
        self.include_folders.push(normalize_path(&path.into()));
        self
    }

    /// Restrict to multiple folder paths.
    pub fn include_folders<I, S>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for p in paths {
            self.include_folders.push(normalize_path(&p.into()));
        }
        self
    }

    /// Exclude a folder path (and its subfolders); may be called multiple times.
    pub fn exclude_folder(mut self, path: impl Into<String>) -> Self {
        self.exclude_folders.push(normalize_path(&path.into()));
        self
    }

    /// Exclude multiple folder paths.
    pub fn exclude_folders<I, S>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for p in paths {
            self.exclude_folders.push(normalize_path(&p.into()));
        }
        self
    }

    /// Set minimum message size in bytes (inclusive).
    #[inline]
    pub fn min_size(mut self, bytes: u64) -> Self {
        self.min_size = Some(bytes);
        self
    }

    /// Set maximum message size in bytes (inclusive).
    #[inline]
    pub fn max_size(mut self, bytes: u64) -> Self {
        self.max_size = Some(bytes);
        self
    }

    /// Match messages whose sender name or email contains `needle` (ASCII case-insensitive).
    pub fn sender_contains(mut self, needle: impl Into<String>) -> Self {
        self.sender_contains = Some(needle.into().to_ascii_lowercase());
        self
    }

    /// Match messages whose subject contains `needle` (ASCII case-insensitive).
    pub fn subject_contains(mut self, needle: impl Into<String>) -> Self {
        self.subject_contains = Some(needle.into().to_ascii_lowercase());
        self
    }

    /// Match messages whose `PR_MESSAGE_CLASS` starts with `class` (e.g. `"IPM.Note"`).
    pub fn message_class(mut self, class: impl Into<String>) -> Self {
        self.message_class = Some(class.into());
        self
    }

    /// Filter by presence of attachments.
    #[inline]
    pub fn has_attachments(mut self, required: bool) -> Self {
        self.has_attachments = Some(required);
        self
    }

    /// Only include unread messages.
    #[inline]
    pub fn unread_only(mut self, enabled: bool) -> Self {
        self.unread_only = enabled;
        self
    }

    /// Enable or disable deduplication (including cross-run dedup in append mode).
    #[inline]
    pub fn deduplicate(mut self, enabled: bool) -> Self {
        self.deduplicate = enabled;
        self
    }

    /// Skip unreadable/corrupted messages instead of aborting.
    #[inline]
    pub fn skip_corrupted(mut self, enabled: bool) -> Self {
        self.skip_corrupted = enabled;
        self
    }

    /// Sets [`Self::read_mode`] (`ReadMode::Strict` by default, or `ReadMode::BestEffort`).
    #[inline]
    pub fn read_mode(mut self, mode: crate::mapi::ReadMode) -> Self {
        self.read_mode = mode;
        self
    }

    /// Convenience helper enabling [`crate::mapi::ReadMode::BestEffort`] partial recovery.
    #[inline]
    pub fn best_effort(mut self, enabled: bool) -> Self {
        self.read_mode = if enabled {
            crate::mapi::ReadMode::BestEffort
        } else {
            crate::mapi::ReadMode::Strict
        };
        self
    }

    /// Returns `true` if `folder_path` passes the include/exclude folder rules.
    pub fn matches_folder(&self, folder_path: &str) -> bool {
        let norm = normalize_path(folder_path);
        if !self.include_folders.is_empty()
            && !self
                .include_folders
                .iter()
                .any(|inc| path_matches_prefix(&norm, inc))
        {
            return false;
        }
        if self
            .exclude_folders
            .iter()
            .any(|exc| path_matches_prefix(&norm, exc))
        {
            return false;
        }
        true
    }

    /// Fast pre-filter check against lightweight PC summary (0 subnode/attachment I/O).
    pub fn matches_summary(&self, s: &MessageSummary) -> bool {
        if !self.matches_timestamp(s.timestamp) {
            return false;
        }
        if !self.matches_size(s.size as u64) {
            return false;
        }
        if let Some(req) = self.has_attachments
            && s.has_attachments != req
        {
            return false;
        }
        if self.unread_only && !s.is_unread {
            return false;
        }
        if let Some(cls) = &self.message_class
            && !s
                .message_class
                .to_ascii_lowercase()
                .starts_with(&cls.to_ascii_lowercase())
        {
            return false;
        }
        if let Some(subj_q) = &self.subject_contains
            && !s.subject.to_ascii_lowercase().contains(subj_q.as_str())
        {
            return false;
        }
        if let Some(sender_q) = &self.sender_contains {
            let name_hit = s
                .sender_name
                .as_deref()
                .map(|n| n.to_ascii_lowercase().contains(sender_q.as_str()))
                .unwrap_or(false);
            let mail_hit = s
                .sender_email
                .as_deref()
                .map(|e| e.to_ascii_lowercase().contains(sender_q.as_str()))
                .unwrap_or(false);
            if !name_hit && !mail_hit {
                return false;
            }
        }
        true
    }

    /// Returns `true` if `msg` passes all message-level filter rules.
    pub fn matches_message(&self, msg: &MapiMessage) -> bool {
        let summary = MessageSummary {
            internet_message_id: msg.internet_message_id.clone(),
            subject: msg.subject.clone(),
            message_class: msg.message_class.clone(),
            sender_name: msg.sender_name.clone(),
            sender_email: msg.sender_email.clone(),
            timestamp: msg.timestamp(),
            size: msg.estimated_size(),
            has_attachments: !msg.attachments.is_empty(),
            is_unread: (msg.message_flags & crate::mapi::props::MSGFLAG_READ) == 0,
        };
        self.matches_summary(&summary)
    }

    fn matches_timestamp(&self, ts: Option<i64>) -> bool {
        if let Some(after) = self.after_unix {
            match ts {
                Some(t) if t >= after => {}
                _ => return false,
            }
        }
        if let Some(before) = self.before_unix {
            match ts {
                Some(t) if t <= before => {}
                _ => return false,
            }
        }
        true
    }

    fn matches_size(&self, size: u64) -> bool {
        if let Some(min) = self.min_size
            && size < min
        {
            return false;
        }
        if let Some(max) = self.max_size
            && size > max
        {
            return false;
        }
        true
    }
}

fn normalize_path(p: &str) -> String {
    p.replace('\\', "/").trim_matches('/').to_string()
}

fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    let p_low = path.to_ascii_lowercase();
    let pre_low = prefix.to_ascii_lowercase();
    if p_low == pre_low {
        return true;
    }
    if p_low.starts_with(&pre_low) && p_low.as_bytes().get(pre_low.len()) == Some(&b'/') {
        return true;
    }
    false
}

fn date_to_unix(year: i32, month: u8, day: u8, end_of_day: bool) -> Option<i64> {
    let m = Month::try_from(month).ok()?;
    let d = Date::from_calendar_date(year, m, day).ok()?;
    let t = if end_of_day {
        Time::from_hms(23, 59, 59).ok()?
    } else {
        Time::MIDNIGHT
    };
    Some(PrimitiveDateTime::new(d, t).assume_utc().unix_timestamp())
}
