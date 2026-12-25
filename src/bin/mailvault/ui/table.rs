// SPDX-License-Identifier: MIT

//! Formatted terminal tables and summary reports.

use crate::ui::format::{format_duration, pretty_bytes, sep_u64};
use colored::Colorize;
use mailvault::prelude::{ArchiveStats, SplitStats};
use std::time::Duration;

/// Prints an aligned table of non-empty folders and their message counts.
pub fn print_folder_table(rows: &[(String, usize, u32)]) {
    if rows.is_empty() {
        println!("  {}", "(no messages found)".dimmed());
        return;
    }
    println!(
        "  {:<4} | {:<48} | {:>10} | {:>8}",
        "#".bold(),
        "Folder".bold(),
        "Messages".bold(),
        "Unread".bold()
    );
    println!("  {}", "─".repeat(79).dimmed());

    for (i, (path, count, unread)) in rows.iter().enumerate() {
        let display_path = if path.chars().count() > 48 {
            let tail: String = path
                .chars()
                .rev()
                .take(45)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            format!("...{tail}")
        } else {
            path.clone()
        };
        let unread_str = if *unread > 0 {
            sep_u64(*unread as u64).yellow().bold().to_string()
        } else {
            "-".dimmed().to_string()
        };
        println!(
            "  {:<4} | {:<48} | {:>10} | {:>8}",
            i + 1,
            display_path,
            sep_u64(*count as u64).cyan(),
            unread_str
        );
    }
    println!();
}

/// Prints an aligned table of parts produced by `mailvault split`.
pub fn print_split_table(prefix: &str, stats: &SplitStats, elapsed: Duration) {
    println!(
        "  {:<4} | {:<28} | {:>10} | {:>12} | {:>12}",
        "#".bold(),
        "Output File".bold(),
        "Messages".bold(),
        "Attachments".bold(),
        "Size".bold()
    );
    println!("  {}", "─".repeat(78).dimmed());

    for (i, p) in stats.parts.iter().enumerate() {
        let fname = if prefix.is_empty() {
            format!("{}.pst", p.label)
        } else {
            format!("{prefix}_{}.pst", p.label)
        };
        println!(
            "  {:<4} | {:<28} | {:>10} | {:>12} | {:>12}",
            i + 1,
            fname.bold(),
            sep_u64(p.stats.messages_copied as u64).green(),
            sep_u64(p.stats.attachments_copied as u64),
            pretty_bytes(p.size_bytes).cyan()
        );
    }
    println!();
    println!(
        "✨ Split into {} parts ({} messages in {})",
        stats.parts_created().to_string().cyan().bold(),
        sep_u64(stats.total.messages_copied as u64).green().bold(),
        format_duration(elapsed)
    );
}

/// Prints a structured summary after an archive, merge, compact, or convert run.
pub fn print_archive_summary(label: &str, stats: &ArchiveStats, elapsed: Duration, dry_run: bool) {
    let icon = if dry_run { "🧪" } else { "✨" };
    let title = if dry_run {
        format!("{label} (dry-run)").yellow().bold()
    } else {
        label.green().bold()
    };
    println!(
        "{icon} {title} in {}",
        format_duration(elapsed).cyan().bold()
    );
    println!(
        "  Folders Processed : {}",
        sep_u64(stats.folders_processed as u64).bold()
    );
    println!(
        "  Messages Copied   : {}",
        sep_u64(stats.messages_copied as u64).green().bold()
    );
    println!(
        "  Attachments       : {}",
        sep_u64(stats.attachments_copied as u64)
    );
    if stats.messages_skipped_filter > 0 || stats.messages_skipped_duplicate > 0 {
        println!(
            "  Skipped           : {} filtered, {} duplicates",
            sep_u64(stats.messages_skipped_filter as u64),
            sep_u64(stats.messages_skipped_duplicate as u64).yellow()
        );
    }
    if stats.messages_failed > 0 {
        println!(
            "  Corrupted Skipped : {}",
            sep_u64(stats.messages_failed as u64).red().bold()
        );
    }
}
