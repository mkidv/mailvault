// SPDX-License-Identifier: MIT

//! `mailvault` CLI: fast, pure-Rust Outlook PST/OST, EML, MBOX, and Maildir archive toolkit.

use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use mailvault::prelude::*;

#[derive(Parser)]
#[command(
    name = "mailvault",
    version,
    about = "Pure-Rust Outlook PST/OST, EML, MBOX, and Maildir archive toolkit"
)]
struct Cli {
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
    /// Verify structural & CRC-32 integrity of a PST or OST archive
    Check {
        file: PathBuf,
        /// Skip full per-block CRC and per-message verification
        #[arg(long)]
        fast: bool,
    },
    /// Archive messages from a PST/OST into a Unicode v23 PST
    Archive {
        src: PathBuf,
        dst: PathBuf,
        #[arg(long)]
        append: bool,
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
    Unlock { file: PathBuf },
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
    match cli.command {
        Command::Inspect { file } => {
            let mut io = fs_io::open_readonly(&file)?;
            let mut store = MapiStore::open(&mut io)?;
            let pwd = store.has_password().unwrap_or(false);
            println!(
                "Store: {:?} | format={:?} (wVer={}) | crypt={:?} | password={} | BBT={} | NBT={}",
                store.display_name,
                store.ndb.format,
                store.ndb.header.w_ver,
                store.ndb.header.b_crypt_method,
                pwd,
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
                    println!("  {path:<50} {count} msgs");
                }
            }
            println!("Total: {} folders, {} messages", folders.len(), total_msgs);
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
            println!(
                "Check complete: {} errors, {} warnings",
                rep.error_count(),
                rep.warning_count()
            );
            for f in &rep.findings {
                println!("  [{:?}] {} — {}", f.severity, f.code, f.message);
            }
            Ok(!rep.has_errors())
        }

        Command::Archive {
            src,
            dst,
            append,
            name,
            filter,
        } => {
            let mut src_io = fs_io::open_readonly(&src)?;
            let mut dst_io = if append && dst.exists() {
                fs_io::open_rw(&dst)?
            } else {
                fs_io::create_rw(&dst)?
            };
            let stats = ArchiveJob::new(&mut src_io, &mut dst_io)
                .filter(filter.to_filter())
                .append(append)
                .display_name(name)
                .run_with_progress(|p| {
                    eprintln!(
                        "  [{}/{}] {} -> copied={} skipped={}",
                        p.folders_done,
                        p.total_folders,
                        p.current_folder,
                        p.messages_copied,
                        p.messages_skipped
                    );
                })?;
            println!("{stats:?}");
            Ok(true)
        }

        Command::Merge {
            sources,
            output,
            append,
            name,
            filter,
        } => {
            let mut src_ios: Vec<ReadOnlyFileRimIO> = sources
                .iter()
                .map(fs_io::open_readonly)
                .collect::<MailResult<_>>()?;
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
            let stats = job.run()?;
            println!("{stats:?}");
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
                "Split into {} parts ({} messages total):",
                stats.parts_created(),
                stats.total.messages_copied
            );
            for p in &stats.parts {
                println!(
                    "  {}_{}.pst -> {} msgs ({:.2} MiB)",
                    prefix,
                    p.label,
                    p.stats.messages_copied,
                    p.size_bytes as f64 / (1024.0 * 1024.0)
                );
            }
            Ok(true)
        }

        Command::Compact {
            src,
            output,
            filter,
        } => {
            let mut src_io = fs_io::open_readonly(&src)?;
            let mut dst_io = fs_io::create_rw(&output)?;
            let stats = CompactJob::new(&mut src_io, &mut dst_io)
                .filter(filter.to_filter())
                .run()?;
            println!("{stats:?}");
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
            println!("{stats:?}");
            Ok(true)
        }

        Command::Extract {
            src,
            out_dir,
            filter,
        } => {
            let mut src_io = fs_io::open_readonly(&src)?;
            let stats = extract_attachments(&mut src_io, &out_dir, &filter.to_filter())?;
            println!("{stats:?}");
            Ok(true)
        }

        Command::Unlock { file } => {
            let mut io = fs_io::open_rw(&file)?;
            let mut store = MapiStoreMut::open_append(&mut io)?;
            store.clear_password()?;
            store.flush()?;
            println!("Cleared PR_PST_PASSWORD on {}", file.display());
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
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
