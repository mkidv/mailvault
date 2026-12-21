// SPDX-License-Identifier: MIT

//! `mailvault` CLI: fast, pure-Rust Outlook PST/OST, EML, MBOX, and Maildir archive toolkit.

use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};
use colored::Colorize;
use indicatif::{ProgressBar, ProgressStyle};
use mailvault::prelude::*;

#[derive(Parser)]
#[command(
    name = "mailvault",
    version,
    about = "Pure-Rust Outlook PST/OST, EML, MBOX, and Maildir archive toolkit",
    long_about = "MailVault reads, creates, archives, merges, splits, compacts, converts, and verifies\nMicrosoft Outlook .pst/.ost, .eml, .mbox, and Maildir archives — with zero Outlook dependency."
)]
struct Cli {
    /// Suppress progress output and non-essential logs
    #[arg(short = 'q', long, global = true)]
    quiet: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Args, Clone, Default)]
struct FilterArgs {
    /// Only include messages from this calendar year (e.g. 2024)
    #[arg(long)]
    year: Option<i32>,
    /// Only include messages from these folder paths (repeatable)
    #[arg(long = "folder")]
    folders: Vec<String>,
    /// Exclude these folder paths (repeatable)
    #[arg(long = "exclude")]
    excludes: Vec<String>,
    /// Match sender name or email (case-insensitive substring)
    #[arg(long)]
    sender: Option<String>,
    /// Match subject (case-insensitive substring)
    #[arg(long)]
    subject: Option<String>,
    /// Only include messages with attachments
    #[arg(long)]
    has_attachments: bool,
    /// Only include unread messages
    #[arg(long)]
    unread_only: bool,
    /// Deduplicate messages (by Message-ID / signature)
    #[arg(long)]
    dedup: bool,
    /// Skip unreadable/corrupted messages instead of aborting
    #[arg(long)]
    skip_corrupted: bool,
}

impl FilterArgs {
    fn to_filter(&self) -> MailFilter {
        let mut f = MailFilter::new()
            .deduplicate(self.dedup)
            .skip_corrupted(self.skip_corrupted)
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
enum Command {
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
        #[arg(long, default_value = "part")]
        prefix: String,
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

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 1.0 {
        format!("{:.0} ms", secs * 1000.0)
    } else if secs < 60.0 {
        format!("{secs:.2} s")
    } else {
        let mins = (secs / 60.0).floor() as u64;
        format!("{mins}m {:.1}s", secs - (mins as f64) * 60.0)
    }
}

fn make_progress_bar(quiet: bool) -> ProgressBar {
    if quiet {
        return ProgressBar::hidden();
    }
    let pb = ProgressBar::new(0);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.cyan} [{elapsed_precise}] [{bar:28.cyan/blue}] {pos}/{len} {msg}",
        )
        .unwrap()
        .progress_chars("=>-"),
    );
    pb
}

fn print_archive_summary(label: &str, stats: &ArchiveStats, elapsed: Duration, dry_run: bool) {
    let tag = if dry_run {
        format!(
            "{} {}",
            "✓".green().bold(),
            format!("{label} (dry-run)").yellow().bold()
        )
    } else {
        format!("{} {}", "✓".green().bold(), label.green().bold())
    };
    println!(
        "{tag} in {} — {} folders, {} copied, {} attachments, {} filtered, {} duplicates, {} failed",
        format_duration(elapsed).cyan(),
        stats.folders_processed.to_string().bold(),
        stats.messages_copied.to_string().green().bold(),
        stats.attachments_copied,
        stats.messages_skipped_filter,
        stats.messages_skipped_duplicate,
        if stats.messages_failed > 0 {
            stats.messages_failed.to_string().yellow().bold()
        } else {
            stats.messages_failed.to_string().normal()
        },
    );
}

fn parse_human_size(s: &str) -> Result<u64, String> {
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

fn run(cli: Cli) -> MailResult<bool> {
    let quiet = cli.quiet;
    let started = Instant::now();

    match cli.command {
        Command::Inspect { file } => {
            let file_size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
            let mut io = fs_io::open_readonly(&file)?;
            let mut store = MapiStore::open(&mut io)?;
            let pwd = store.has_password().unwrap_or(false);

            println!(
                "{} {} ({})",
                "MailVault".cyan().bold(),
                file.display().to_string().bold(),
                format_bytes(file_size).dimmed()
            );
            println!(
                "  Store: {:?} | Format: {:?} (wVer={}) | Crypt: {:?} | Password: {}",
                store.display_name,
                store.ndb.format,
                store.ndb.header.w_ver,
                store.ndb.header.b_crypt_method,
                if pwd {
                    "locked".yellow()
                } else {
                    "none".green()
                },
            );
            println!(
                "  Index: {} BBT blocks, {} NBT nodes",
                store.ndb.bbt.len(),
                store.ndb.nbt.len(),
            );
            let folders = store.walk_folders()?;
            let mut total_msgs = 0usize;
            for (path, info) in &folders {
                let count = store
                    .list_message_nids(info.nid)
                    .map(|v| v.len())
                    .unwrap_or(0);
                total_msgs += count;
                if count > 0 {
                    println!("  {:<52} {:>6} msgs", path, count.to_string().cyan());
                }
            }
            println!(
                "{} {} folders, {} messages ({})",
                "Summary:".bold(),
                folders.len(),
                total_msgs.to_string().green().bold(),
                format_duration(started.elapsed()).dimmed()
            );
            Ok(true)
        }

        Command::Check { file, fast } => {
            let ext = file
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let rep = if file.is_dir() {
                check_maildir(&file)?
            } else if ext == "mbox" {
                let mut r = BufReader::new(File::open(&file)?);
                check_mbox(&mut r)?
            } else {
                let mut io = fs_io::open_readonly(&file)?;
                let mut checker = PstChecker::new(&mut io);
                let opts = if fast {
                    PstCheckerOptions::fast()
                } else {
                    PstCheckerOptions::full()
                };
                checker.check(&opts)?
            };

            if rep.has_errors() {
                println!(
                    "{} {} — {} errors, {} warnings ({})",
                    "✗ FAILED".red().bold(),
                    file.display(),
                    rep.error_count().to_string().red().bold(),
                    rep.warning_count(),
                    format_duration(started.elapsed()).dimmed()
                );
            } else if rep.warning_count() > 0 {
                println!(
                    "{} {} — 0 errors, {} warnings ({})",
                    "⚠ PASSED".yellow().bold(),
                    file.display(),
                    rep.warning_count().to_string().yellow().bold(),
                    format_duration(started.elapsed()).dimmed()
                );
            } else {
                println!(
                    "{} {} — 0 errors, 0 warnings ({})",
                    "✓ CLEAN".green().bold(),
                    file.display(),
                    format_duration(started.elapsed()).dimmed()
                );
            }
            for f in &rep.findings {
                let badge = match f.severity {
                    CheckSeverity::Error => "ERR ".red().bold(),
                    CheckSeverity::Warning => "WARN".yellow().bold(),
                    CheckSeverity::Info => "INFO".cyan(),
                };
                println!("  [{badge}] {} — {}", f.code.bold(), f.message);
            }
            Ok(!rep.has_errors())
        }

        Command::Archive {
            src,
            dst,
            append,
            dry_run,
            name,
            filter,
        } => {
            let mut src_io = fs_io::open_readonly(&src)?;
            let pb = make_progress_bar(quiet);
            let on_prog = |p: &ArchiveProgress<'_>| {
                pb.set_length(p.total_folders as u64);
                pb.set_position(p.folders_done as u64);
                pb.set_message(format!(
                    "{} ({} copied)",
                    p.current_folder, p.messages_copied
                ));
            };

            let stats = if dry_run {
                if append && dst.exists() {
                    let mut base = fs_io::open_readonly(&dst)?;
                    let sz = base.total_size()?;
                    let mut ov = OverlayRimIO::new(&mut base, sz.max(64 * 1024 * 1024));
                    ArchiveJob::new(&mut src_io, &mut ov)
                        .filter(filter.to_filter())
                        .append(true)
                        .display_name(name)
                        .run_with_progress(on_prog)?
                } else {
                    let mut mem = SparseRimIO::new(512 * 1024 * 1024);
                    ArchiveJob::new(&mut src_io, &mut mem)
                        .filter(filter.to_filter())
                        .append(false)
                        .display_name(name)
                        .run_with_progress(on_prog)?
                }
            } else {
                let mut dst_io = if append && dst.exists() {
                    fs_io::open_rw(&dst)?
                } else {
                    fs_io::create_rw(&dst)?
                };
                ArchiveJob::new(&mut src_io, &mut dst_io)
                    .filter(filter.to_filter())
                    .append(append)
                    .display_name(name)
                    .run_with_progress(on_prog)?
            };
            pb.finish_and_clear();
            print_archive_summary("Archived", &stats, started.elapsed(), dry_run);
            Ok(true)
        }

        Command::Merge {
            sources,
            output,
            append,
            dry_run,
            name,
            filter,
        } => {
            let mut src_ios: Vec<ReadOnlyFileRimIO> = sources
                .iter()
                .map(fs_io::open_readonly)
                .collect::<MailResult<_>>()?;
            let pb = make_progress_bar(quiet);
            let on_prog = |p: &ArchiveProgress<'_>| {
                pb.set_length(p.total_folders as u64);
                pb.set_position(p.folders_done as u64);
                pb.set_message(format!(
                    "{} ({} copied)",
                    p.current_folder, p.messages_copied
                ));
            };

            let stats = if dry_run {
                let mut mem = SparseRimIO::new(1024 * 1024 * 1024);
                let mut job = MergeJob::new(&mut mem)
                    .filter(filter.to_filter())
                    .append(false)
                    .display_name(name);
                for s in &mut src_ios {
                    job = job.add_source(s);
                }
                job.run_with_progress(on_prog)?
            } else {
                let mut dst_io = if append && output.exists() {
                    fs_io::open_rw(&output)?
                } else {
                    fs_io::create_rw(&output)?
                };
                let mut job = MergeJob::new(&mut dst_io)
                    .filter(filter.to_filter())
                    .append(append)
                    .display_name(name);
                for s in &mut src_ios {
                    job = job.add_source(s);
                }
                job.run_with_progress(on_prog)?
            };
            pb.finish_and_clear();
            print_archive_summary("Merged", &stats, started.elapsed(), dry_run);
            Ok(true)
        }

        Command::Split {
            src,
            out_dir,
            prefix,
            by_size,
            by_year,
            by_folder,
            by_count,
            filter,
        } => {
            let strategy = if let Some(sz_str) = by_size {
                let bytes = parse_human_size(&sz_str)
                    .map_err(|_| MailError::InvalidOperation("invalid --by-size value"))?;
                SplitStrategy::by_size(bytes)
            } else if by_year {
                SplitStrategy::by_year()
            } else if by_folder {
                SplitStrategy::by_folder()
            } else if let Some(c) = by_count {
                SplitStrategy::by_message_count(c)
            } else {
                SplitStrategy::by_year()
            };
            let mut src_io = fs_io::open_readonly(&src)?;
            let stats = SplitJob::new(&mut src_io, strategy)
                .filter(filter.to_filter())
                .run_to_dir(&out_dir, &prefix)?;
            println!(
                "{} Split into {} parts ({} messages, {})",
                "✓".green().bold(),
                stats.parts_created().to_string().cyan().bold(),
                stats.total.messages_copied.to_string().green().bold(),
                format_duration(started.elapsed()).dimmed()
            );
            for p in &stats.parts {
                println!(
                    "  {}_{}.pst  {:>6} msgs  ({})",
                    prefix,
                    p.label,
                    p.stats.messages_copied,
                    format_bytes(p.size_bytes).dimmed()
                );
            }
            Ok(true)
        }

        Command::Compact {
            src,
            output,
            dry_run,
            filter,
        } => {
            let mut src_io = fs_io::open_readonly(&src)?;
            let pb = make_progress_bar(quiet);
            let on_prog = |p: &ArchiveProgress<'_>| {
                pb.set_length(p.total_folders as u64);
                pb.set_position(p.folders_done as u64);
                pb.set_message(format!(
                    "{} ({} copied)",
                    p.current_folder, p.messages_copied
                ));
            };

            let stats = if dry_run {
                let mut mem = SparseRimIO::new(1024 * 1024 * 1024);
                CompactJob::new(&mut src_io, &mut mem)
                    .filter(filter.to_filter())
                    .run_with_progress(on_prog)?
            } else {
                let mut dst_io = fs_io::create_rw(&output)?;
                CompactJob::new(&mut src_io, &mut dst_io)
                    .filter(filter.to_filter())
                    .run_with_progress(on_prog)?
            };
            pb.finish_and_clear();
            print_archive_summary("Compacted", &stats, started.elapsed(), dry_run);
            Ok(true)
        }

        Command::Convert {
            src,
            output,
            target_folder,
            filter,
        } => {
            let src_ext = src
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let dst_ext = output
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let flt = filter.to_filter();

            let stats = if (src_ext == "pst" || src_ext == "ost") && dst_ext == "mbox" {
                let mut src_io = fs_io::open_readonly(&src)?;
                let mut w = BufWriter::new(File::create(&output)?);
                pst_to_mbox(&mut src_io, &mut w, &flt)?
            } else if (src_ext == "pst" || src_ext == "ost") && dst_ext.is_empty() {
                let mut src_io = fs_io::open_readonly(&src)?;
                pst_to_maildir(&mut src_io, &output, &flt)?
            } else if src_ext == "mbox" && dst_ext == "pst" {
                let mut r = BufReader::new(File::open(&src)?);
                let mut dst_io = fs_io::create_rw(&output)?;
                mbox_to_pst(
                    &mut r,
                    &mut dst_io,
                    &target_folder,
                    false,
                    "Imported MBOX",
                    CryptMethod::Permute,
                )?
            } else if src.is_dir() && dst_ext == "pst" {
                let mut dst_io = fs_io::create_rw(&output)?;
                maildir_to_pst(
                    &src,
                    &mut dst_io,
                    &target_folder,
                    false,
                    "Imported Maildir",
                    CryptMethod::Permute,
                )?
            } else {
                return Err(MailError::InvalidOperation(
                    "unsupported conversion pair (supported: pst/ost -> mbox|maildir, mbox|maildir -> pst)",
                ));
            };
            print_archive_summary("Converted", &stats, started.elapsed(), false);
            Ok(true)
        }

        Command::Extract {
            src,
            out_dir,
            filter,
        } => {
            let mut src_io = fs_io::open_readonly(&src)?;
            let stats = extract_attachments(&mut src_io, &out_dir, &filter.to_filter())?;
            println!(
                "{} Extracted {} attachments ({}) from {} messages in {}",
                "✓".green().bold(),
                stats.attachments_extracted.to_string().green().bold(),
                format_bytes(stats.bytes_written).cyan(),
                stats.messages_scanned,
                format_duration(started.elapsed()).dimmed()
            );
            Ok(true)
        }

        Command::Unlock { file, dry_run } => {
            if dry_run {
                let mut base = fs_io::open_readonly(&file)?;
                let sz = base.total_size()?;
                let mut ov = OverlayRimIO::new(&mut base, sz);
                let mut store = MapiStoreMut::open_append(&mut ov)?;
                store.clear_password()?;
                store.flush()?;
                println!(
                    "{} Simulated clearing PR_PST_PASSWORD on {} (dry-run)",
                    "✓".yellow().bold(),
                    file.display()
                );
            } else {
                let mut io = fs_io::open_rw(&file)?;
                let mut store = MapiStoreMut::open_append(&mut io)?;
                store.clear_password()?;
                store.flush()?;
                println!(
                    "{} Cleared PR_PST_PASSWORD on {}",
                    "✓".green().bold(),
                    file.display()
                );
            }
            Ok(true)
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(e) => {
            eprintln!("{} {e}", "error:".red().bold());
            ExitCode::FAILURE
        }
    }
}
