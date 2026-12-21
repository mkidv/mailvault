// SPDX-License-Identifier: MIT

//! Maildir (`cur/` / `new/` / `tmp/`) reader and writer (`std` feature).

use std::fs;
use std::path::{Path, PathBuf};

use crate::archive::ArchiveStats;
use crate::crypt::CryptMethod;
use crate::eml::{parse_eml, write_eml};
use crate::error::MailResult;
use crate::filter::MailFilter;
use crate::mapi::props::MSGFLAG_READ;
use crate::mapi::{MapiStore, MapiStoreMut};
use rimio::{RimIO, RimRead};

/// Exports all matching messages from a `.pst`/`.ost` archive into a Maildir hierarchy under `out_dir`.
pub fn pst_to_maildir<R: RimRead + ?Sized>(
    src_io: &mut R,
    out_dir: impl AsRef<Path>,
    filter: &MailFilter,
) -> MailResult<ArchiveStats> {
    let base = out_dir.as_ref();
    fs::create_dir_all(base)?;
    let mut reader = MapiStore::open(src_io)?;
    let mut stats = ArchiveStats::default();
    let mut seq = 0u64;

    for (folder_path, folder_info) in reader.walk_folders()? {
        if !filter.matches_folder(&folder_path) {
            continue;
        }
        let nids = match reader.list_message_nids(folder_info.nid) {
            Ok(n) => n,
            Err(_) if filter.skip_corrupted => {
                stats.messages_failed += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        if nids.is_empty() {
            continue;
        }

        let mut dir = PathBuf::from(base);
        for seg in folder_path.split('/') {
            let clean: String = seg
                .chars()
                .map(|c| {
                    if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                        '_'
                    } else {
                        c
                    }
                })
                .collect();
            if !clean.is_empty() {
                dir.push(clean);
            }
        }
        let cur_dir = dir.join("cur");
        let new_dir = dir.join("new");
        let tmp_dir = dir.join("tmp");
        let mut created_dirs = false;

        for mid in nids {
            let summary = match reader.read_message_summary(mid) {
                Ok(s) => s,
                Err(_) if filter.skip_corrupted => {
                    stats.messages_failed += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if !filter.matches_summary(&summary) {
                stats.messages_skipped_filter += 1;
                continue;
            }
            let msg = match reader.read_message(mid) {
                Ok(m) => m,
                Err(_) if filter.skip_corrupted => {
                    stats.messages_failed += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if !created_dirs {
                fs::create_dir_all(&cur_dir)?;
                fs::create_dir_all(&new_dir)?;
                fs::create_dir_all(&tmp_dir)?;
                created_dirs = true;
                stats.folders_processed += 1;
            }
            seq += 1;
            let ts = msg.timestamp().unwrap_or(0).max(0);
            let is_read = (msg.message_flags & MSGFLAG_READ) != 0;
            let target_dir = if is_read { &cur_dir } else { &new_dir };
            let filename = if is_read {
                format!("{ts}.M{seq:06}P{mid:08x}.mailvault:2,S")
            } else {
                format!("{ts}.M{seq:06}P{mid:08x}.mailvault")
            };
            let eml = write_eml(&msg);
            fs::write(target_dir.join(filename), &eml)?;
            stats.attachments_copied += msg.attachments.len();
            stats.messages_copied += 1;
        }
    }

    Ok(stats)
}

/// Imports a Maildir folder (`cur/` and `new/`) into `folder_path` inside a Unicode v23 `.pst`.
pub fn maildir_to_pst<IO: RimIO + ?Sized>(
    maildir_root: impl AsRef<Path>,
    dst_io: &mut IO,
    folder_path: &str,
    append: bool,
    display_name: &str,
    crypt: CryptMethod,
) -> MailResult<ArchiveStats> {
    let root = maildir_root.as_ref();
    let mut writer = if append {
        MapiStoreMut::open_append(dst_io)?
    } else {
        MapiStoreMut::create(dst_io, display_name, crypt)?
    };
    let fnid = writer.ensure_folder_path(folder_path)?;
    let mut stats = ArchiveStats {
        folders_processed: 1,
        ..ArchiveStats::default()
    };
    let mut pending_rows = Vec::new();
    let mut unread_added = 0u32;

    for (sub, default_read) in [("cur", true), ("new", false)] {
        let sub_dir = root.join(sub);
        if !sub_dir.is_dir() {
            continue;
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&sub_dir)?
            .filter_map(|e| e.ok().map(|de| de.path()))
            .filter(|p| p.is_file())
            .collect();
        entries.sort();

        for path in entries {
            let raw = fs::read(&path)?;
            let mut msg = parse_eml(&raw)?;
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let is_seen = if let Some((_, flags)) = fname.rsplit_once(":2,") {
                flags.contains('S')
            } else {
                default_read
            };
            if is_seen {
                msg.message_flags |= MSGFLAG_READ;
            } else {
                msg.message_flags &= !MSGFLAG_READ;
            }
            let (_nid, row, unread) = writer.add_message_deferred(fnid, &msg)?;
            if unread {
                unread_added += 1;
            }
            stats.attachments_copied += msg.attachments.len();
            stats.messages_copied += 1;
            pending_rows.push(row);
            if pending_rows.len() >= 512 {
                let batch = core::mem::take(&mut pending_rows);
                writer.commit_folder_rows(fnid, batch, unread_added)?;
                unread_added = 0;
            }
        }
    }

    if !pending_rows.is_empty() {
        writer.commit_folder_rows(fnid, pending_rows, unread_added)?;
    }
    writer.flush()?;
    Ok(stats)
}

/// Verifies a Maildir folder (`cur/`, `new/`, `tmp/` + RFC 5322 parsing of stored messages).
pub fn check_maildir(maildir_root: impl AsRef<Path>) -> MailResult<crate::checker::CheckReport> {
    use crate::checker::{CheckFinding, CheckReport};

    let root = maildir_root.as_ref();
    let mut rep = CheckReport::default();

    for req in ["cur", "new", "tmp"] {
        if !root.join(req).is_dir() {
            rep.push(CheckFinding::warn(
                "MAILDIR.SUBDIR",
                "Missing standard Maildir subdirectory (cur/new/tmp)",
            ));
        }
    }

    for sub in ["cur", "new"] {
        let dir = root.join(sub);
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir)?.flatten() {
            let p = entry.path();
            if p.is_file() {
                match fs::read(&p) {
                    Ok(raw) => {
                        if parse_eml(&raw).is_err() {
                            rep.push(CheckFinding::err(
                                "MAILDIR.EML",
                                "Failed to parse RFC 5322 message file in Maildir",
                            ));
                        }
                    }
                    Err(_) => rep.push(CheckFinding::err(
                        "MAILDIR.READ",
                        "Failed to read message file in Maildir",
                    )),
                }
            }
        }
    }

    Ok(rep)
}
