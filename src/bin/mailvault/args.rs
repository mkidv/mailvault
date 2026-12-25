// SPDX-License-Identifier: MIT

//! Clap command-line argument definitions.

use clap::{Args, Parser, Subcommand};
use mailvault::prelude::MailFilter;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "mailvault",
    version,
    about = "MailVault — Pure-Rust Outlook PST/OST, EML, MBOX, and Maildir archive toolkit",
    long_about = "Read, create, archive, merge, split, compact, convert, and verify Microsoft Outlook\n.pst/.ost, .eml, .mbox, and Maildir archives with zero Outlook dependency."
)]
pub struct Cli {
    /// Suppress progress bars and non-essential output
    #[arg(short = 'q', long, global = true)]
    pub quiet: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Args, Clone, Default)]
pub struct FilterArgs {
    /// Only include messages from this calendar year (e.g. 2024)
    #[arg(long)]
    pub year: Option<i32>,
    /// Only include messages from these folder paths (repeatable)
    #[arg(long = "folder")]
    pub folders: Vec<String>,
    /// Exclude these folder paths (repeatable)
    #[arg(long = "exclude")]
    pub excludes: Vec<String>,
    /// Match sender name or email (case-insensitive substring)
    #[arg(long)]
    pub sender: Option<String>,
    /// Match subject (case-insensitive substring)
    #[arg(long)]
    pub subject: Option<String>,
    /// Only include messages with attachments
    #[arg(long)]
    pub has_attachments: bool,
    /// Only include unread messages
    #[arg(long)]
    pub unread_only: bool,
    /// Deduplicate messages (by Message-ID / signature)
    #[arg(long)]
    pub dedup: bool,
    /// Skip unreadable/corrupted messages instead of aborting
    #[arg(long)]
    pub skip_corrupted: bool,
    /// Best-effort recovery: skip unreadable recipients/attachments instead of failing the whole message
    #[arg(long)]
    pub best_effort: bool,
}

impl FilterArgs {
    pub fn to_filter(&self) -> MailFilter {
        let mut f = MailFilter::new()
            .deduplicate(self.dedup)
            .skip_corrupted(self.skip_corrupted)
            .best_effort(self.best_effort)
            .unread_only(self.unread_only);
        if let Some(y) = self.year {
            f = f.year(y);
        }
        if !self.folders.is_empty() {
            f = f.include_folders(self.folders.clone());
        }
        if !self.excludes.is_empty() {
            f = f.exclude_folders(self.excludes.clone());
        }
        if let Some(s) = &self.sender {
            f = f.sender_contains(s.clone());
        }
        if let Some(s) = &self.subject {
            f = f.subject_contains(s.clone());
        }
        if self.has_attachments {
            f = f.has_attachments(true);
        }
        f
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// Inspect a PST or OST archive (format, folders, message counts)
    Inspect { file: PathBuf },

    /// Verify structural & CRC-32 integrity of a PST, OST, MBOX, or Maildir
    Check {
        file: PathBuf,
        /// Skip full per-block CRC and per-message verification (PST/OST)
        #[arg(long)]
        fast: bool,
    },

    /// Archive messages from a PST/OST into a Unicode v23 PST
    Archive {
        src: PathBuf,
        dst: PathBuf,
        /// Append into an existing PST (with cross-run deduplication when --dedup is set)
        #[arg(long)]
        append: bool,
        /// Allow overwriting an existing destination file
        #[arg(long)]
        overwrite: bool,
        /// Simulate in memory without writing to disk (OverlayRimIO / SparseRimIO)
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value = "MailVault Archive")]
        name: String,
        #[command(flatten)]
        filter: FilterArgs,
    },

    /// Merge multiple PST/OST archives into one Unicode v23 PST
    Merge {
        #[arg(required = true)]
        sources: Vec<PathBuf>,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        append: bool,
        /// Allow overwriting an existing destination file
        #[arg(long)]
        overwrite: bool,
        /// Simulate in memory without writing to disk
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value = "Merged Archive")]
        name: String,
        #[command(flatten)]
        filter: FilterArgs,
    },

    /// Split a PST/OST into multiple PST files (by size, year, folder, or message count)
    Split {
        src: PathBuf,
        #[arg(short = 'o', long)]
        out_dir: PathBuf,
        /// Filename prefix for output parts (defaults to the source archive stem)
        #[arg(long)]
        prefix: Option<String>,
        /// Allow overwriting existing output part files
        #[arg(long)]
        overwrite: bool,
        /// Max size per part (e.g. 500M, 2G)
        #[arg(long)]
        by_size: Option<String>,
        /// Split into one PST per calendar year
        #[arg(long)]
        by_year: bool,
        /// Split into one PST per non-empty folder
        #[arg(long)]
        by_folder: bool,
        /// Max messages per part
        #[arg(long)]
        by_count: Option<usize>,
        #[command(flatten)]
        filter: FilterArgs,
    },

    /// Compact (and optionally deduplicate) a PST/OST into a fresh PST
    Compact {
        src: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        /// Allow overwriting an existing destination file
        #[arg(long)]
        overwrite: bool,
        /// Simulate in memory without writing to disk
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        filter: FilterArgs,
    },

    /// Convert between PST/OST, MBOX, and Maildir
    Convert {
        src: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        /// Allow overwriting an existing destination file
        #[arg(long)]
        overwrite: bool,
        /// Target folder path inside PST when importing from MBOX/Maildir
        #[arg(long, default_value = "Inbox")]
        target_folder: String,
        #[command(flatten)]
        filter: FilterArgs,
    },

    /// Extract attachments from a PST/OST archive into a directory
    Extract {
        src: PathBuf,
        #[arg(short = 'o', long)]
        out_dir: PathBuf,
        #[command(flatten)]
        filter: FilterArgs,
    },

    /// Clear PR_PST_PASSWORD lock on a Unicode v23 PST
    Unlock {
        file: PathBuf,
        /// Simulate in memory without modifying the file
        #[arg(long)]
        dry_run: bool,
    },
}

/// Parses human-readable byte sizes such as `"500M"` or `"2G"`.
pub fn parse_human_size(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_uppercase();
    let (num_str, mult) = if let Some(n) = t.strip_suffix("G").or_else(|| t.strip_suffix("GB")) {
        (n, 1024u64 * 1024 * 1024)
    } else if let Some(n) = t.strip_suffix("M").or_else(|| t.strip_suffix("MB")) {
        (n, 1024u64 * 1024)
    } else if let Some(n) = t.strip_suffix("K").or_else(|| t.strip_suffix("KB")) {
        (n, 1024u64)
    } else {
        (t.as_str(), 1u64)
    };
    let v: u64 = num_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid size '{s}' (examples: 500M, 2G)"))?;
    Ok(v.saturating_mul(mult))
}
