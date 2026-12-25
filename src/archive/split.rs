// SPDX-License-Identifier: MIT

//! `split_pst`: partition a `.pst` / `.ost` archive into multiple Unicode v23 `.pst` parts.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::crypt::CryptMethod;
use crate::error::{PstError, PstResult};
use crate::filter::PstFilter;
use crate::ltp::{PropertyContext, TcRow};
use crate::mapi::{MapiMessageLazy, MapiStore, MapiStoreMut};
use rimio::{RimIO, RimRead};

use super::ROW_COMMIT_CHUNK;
use super::dedup::{ReadLazyDecision, try_read_filtered_message_lazy};
use super::stats::{ArchiveProgress, ArchiveStats};

#[inline]
fn check_cancelled(cancel: Option<&AtomicBool>) -> PstResult<()> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(PstError::Cancelled);
    }
    Ok(())
}

/// Strategy controlling how [`split_pst`] partitions a source archive into multiple `.pst` parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitStrategy {
    /// Start a new `.pst` part once the current part reaches `max_bytes` on disk (`file_eof`).
    BySize(u64),
    /// Group messages by calendar year (`delivery_time` / `submit_time`), producing one `.pst` per year.
    ByYear,
    /// Produce one `.pst` per matching non-empty folder.
    ByFolder,
    /// Start a new `.pst` part every `max_messages` messages.
    ByMessageCount(usize),
}

impl SplitStrategy {
    #[inline]
    pub const fn by_size(max_bytes: u64) -> Self {
        Self::BySize(max_bytes)
    }

    #[inline]
    pub const fn by_size_mib(max_mib: u64) -> Self {
        Self::BySize(max_mib.saturating_mul(1024 * 1024))
    }

    #[inline]
    pub const fn by_size_gib(max_gib: u64) -> Self {
        Self::BySize(max_gib.saturating_mul(1024 * 1024 * 1024))
    }

    #[inline]
    pub const fn by_year() -> Self {
        Self::ByYear
    }

    #[inline]
    pub const fn by_folder() -> Self {
        Self::ByFolder
    }

    #[inline]
    pub const fn by_message_count(max_messages: usize) -> Self {
        Self::ByMessageCount(max_messages)
    }
}

/// Per-part statistics returned inside [`SplitStats`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SplitPartStats {
    pub label: String,
    pub size_bytes: u64,
    pub stats: ArchiveStats,
}

/// Aggregate statistics returned by [`split_pst`] / [`split_pst_with_progress`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SplitStats {
    pub parts: Vec<SplitPartStats>,
    pub total: ArchiveStats,
}

impl SplitStats {
    #[inline]
    pub fn parts_created(&self) -> usize {
        self.parts.len()
    }
}

/// Splits a `.pst` or `.ost` archive into multiple Unicode v23 `.pst` parts.
pub fn split_pst<R: RimRead + ?Sized, IO: RimIO, M: FnMut(&str) -> PstResult<IO>>(
    src_io: &mut R,
    strategy: SplitStrategy,
    filter: &PstFilter,
    display_name: &str,
    crypt: CryptMethod,
    make_part_io: M,
) -> PstResult<SplitStats> {
    split_pst_with_progress(
        src_io,
        strategy,
        filter,
        display_name,
        crypt,
        make_part_io,
        |_| {},
    )
}

/// Splits a `.pst` or `.ost` archive into multiple Unicode v23 `.pst` parts with progress reporting.
pub fn split_pst_with_progress<
    R: RimRead + ?Sized,
    IO: RimIO,
    M: FnMut(&str) -> PstResult<IO>,
    F: FnMut(&ArchiveProgress<'_>),
>(
    src_io: &mut R,
    strategy: SplitStrategy,
    filter: &PstFilter,
    display_name: &str,
    crypt: CryptMethod,
    make_part_io: M,
    on_progress: F,
) -> PstResult<SplitStats> {
    split_pst_with_control(
        src_io,
        strategy,
        filter,
        display_name,
        crypt,
        None,
        make_part_io,
        on_progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn split_pst_with_control<
    R: RimRead + ?Sized,
    IO: RimIO,
    M: FnMut(&str) -> PstResult<IO>,
    F: FnMut(&ArchiveProgress<'_>),
>(
    src_io: &mut R,
    strategy: SplitStrategy,
    filter: &PstFilter,
    display_name: &str,
    crypt: CryptMethod,
    cancel: Option<&AtomicBool>,
    make_part_io: M,
    on_progress: F,
) -> PstResult<SplitStats> {
    check_cancelled(cancel)?;
    let mut reader = MapiStore::open(src_io)?;
    reader.set_read_mode(filter.read_mode);
    let nameid = reader.read_name_to_id_map().ok();
    let mut folders: Vec<(String, u32)> = Vec::new();
    let root_nid = reader.ipm_subtree_nid;
    if !reader.list_message_nids(root_nid)?.is_empty() {
        folders.push((String::new(), root_nid));
    }
    for (p, fi) in reader.walk_folders()? {
        folders.push((p, fi.nid));
    }

    match strategy {
        SplitStrategy::ByYear => split_by_year(
            &mut reader,
            &folders,
            nameid.as_ref(),
            filter,
            display_name,
            crypt,
            cancel,
            make_part_io,
            on_progress,
        ),
        SplitStrategy::ByFolder => split_by_folder(
            &mut reader,
            &folders,
            nameid.as_ref(),
            filter,
            display_name,
            crypt,
            cancel,
            make_part_io,
            on_progress,
        ),
        SplitStrategy::BySize(b) => split_by_limit(
            &mut reader,
            &folders,
            nameid.as_ref(),
            filter,
            display_name,
            crypt,
            Some(b.max(512 * 1024)),
            None,
            cancel,
            make_part_io,
            on_progress,
        ),
        SplitStrategy::ByMessageCount(c) => split_by_limit(
            &mut reader,
            &folders,
            nameid.as_ref(),
            filter,
            display_name,
            crypt,
            None,
            Some(c.max(1)),
            cancel,
            make_part_io,
            on_progress,
        ),
    }
}

/// Tracks open folder row buffers for one active output part.
struct OpenPartState {
    folder_nids: BTreeMap<String, u32>,
    current_folder: Option<(u32, Vec<TcRow>, u32)>,
}

impl OpenPartState {
    fn new() -> Self {
        Self {
            folder_nids: BTreeMap::new(),
            current_folder: None,
        }
    }

    fn push<R: RimRead, IO: RimIO>(
        &mut self,
        fp: &str,
        msg: MapiMessageLazy,
        reader: &mut MapiStore<R>,
        w: &mut MapiStoreMut<'_, IO>,
        part_stats: &mut ArchiveStats,
        total: &mut ArchiveStats,
    ) -> PstResult<()> {
        let fnid = match self.folder_nids.get(fp).copied() {
            Some(id) => id,
            None => {
                let id = if fp.is_empty() {
                    w.ipm_subtree_nid
                } else {
                    w.ensure_folder_path(fp)?
                };
                self.folder_nids.insert(fp.to_string(), id);
                part_stats.folders_processed += 1;
                id
            }
        };
        if let Some((prev_fnid, _, _)) = &self.current_folder
            && *prev_fnid != fnid
            && let Some((pf, rows, unread)) = self.current_folder.take()
        {
            w.commit_folder_rows(pf, rows, unread)?;
        }
        let (_nid, row, unread) = w.add_message_lazy_deferred(fnid, &msg, reader)?;
        part_stats.attachments_copied += msg.attachments.len();
        part_stats.messages_copied += 1;
        total.attachments_copied += msg.attachments.len();
        total.messages_copied += 1;
        drop(msg);

        let entry = self
            .current_folder
            .get_or_insert_with(|| (fnid, Vec::new(), 0));
        entry.1.push(row);
        if unread {
            entry.2 += 1;
        }
        if entry.1.len() >= ROW_COMMIT_CHUNK {
            let (pf, rows, u) = self.current_folder.take().unwrap();
            w.commit_folder_rows(pf, rows, u)?;
        }
        Ok(())
    }

    fn finish<IO: RimIO>(&mut self, w: &mut MapiStoreMut<'_, IO>) -> PstResult<u64> {
        if let Some((pf, rows, unread)) = self.current_folder.take() {
            w.commit_folder_rows(pf, rows, unread)?;
        }
        w.flush()?;
        Ok(w.ndb.amap.file_eof())
    }
}

/// Writes a list of `(folder_path, msg_nids)` groups into a single lazily-created output part.
#[allow(clippy::too_many_arguments)]
fn write_single_part<R: RimRead, IO: RimIO, M: FnMut(&str) -> PstResult<IO>>(
    reader: &mut MapiStore<R>,
    groups: &[(String, Vec<u32>)],
    label: &str,
    part_display_name: &str,
    nameid: Option<&PropertyContext>,
    filter: &PstFilter,
    crypt: CryptMethod,
    cancel: Option<&AtomicBool>,
    seen_keys: &mut BTreeSet<String>,
    result: &mut SplitStats,
    make_part_io: &mut M,
) -> PstResult<()> {
    let mut part_stats = ArchiveStats::default();
    let mut first: Option<(String, MapiMessageLazy, usize, usize)> = None;

    'find_first: for (gi, (fp, nids)) in groups.iter().enumerate() {
        for (mi, &mid) in nids.iter().enumerate() {
            check_cancelled(cancel)?;
            match try_read_filtered_message_lazy(reader, mid, filter, seen_keys)? {
                ReadLazyDecision::Copy(m) => {
                    first = Some((fp.clone(), *m, gi, mi + 1));
                    break 'find_first;
                }
                ReadLazyDecision::SkippedFilter => {
                    part_stats.messages_skipped_filter += 1;
                    result.total.messages_skipped_filter += 1;
                }
                ReadLazyDecision::SkippedDuplicate => {
                    part_stats.messages_skipped_duplicate += 1;
                    result.total.messages_skipped_duplicate += 1;
                }
                ReadLazyDecision::Failed => {
                    part_stats.messages_failed += 1;
                    result.total.messages_failed += 1;
                }
            }
        }
    }

    let Some((first_fp, first_msg, start_gi, start_mi)) = first else {
        return Ok(());
    };

    let mut io = make_part_io(label)?;
    let mut writer = MapiStoreMut::create(&mut io, part_display_name, crypt)?;
    if let Some(nmap) = nameid {
        let _ = writer.set_name_to_id_map(nmap);
    }
    let mut state = OpenPartState::new();
    state.push(
        &first_fp,
        first_msg,
        reader,
        &mut writer,
        &mut part_stats,
        &mut result.total,
    )?;

    for (gi, (fp, nids)) in groups.iter().enumerate().skip(start_gi) {
        let skip = if gi == start_gi { start_mi } else { 0 };
        for &mid in nids.iter().skip(skip) {
            check_cancelled(cancel)?;
            let msg = match try_read_filtered_message_lazy(reader, mid, filter, seen_keys)? {
                ReadLazyDecision::Copy(m) => *m,
                ReadLazyDecision::SkippedFilter => {
                    part_stats.messages_skipped_filter += 1;
                    result.total.messages_skipped_filter += 1;
                    continue;
                }
                ReadLazyDecision::SkippedDuplicate => {
                    part_stats.messages_skipped_duplicate += 1;
                    result.total.messages_skipped_duplicate += 1;
                    continue;
                }
                ReadLazyDecision::Failed => {
                    part_stats.messages_failed += 1;
                    result.total.messages_failed += 1;
                    continue;
                }
            };
            state.push(
                fp,
                msg,
                reader,
                &mut writer,
                &mut part_stats,
                &mut result.total,
            )?;
        }
    }

    check_cancelled(cancel)?;
    let size_bytes = state.finish(&mut writer)?;
    result.total.folders_processed += part_stats.folders_processed;
    result.parts.push(SplitPartStats {
        label: label.to_string(),
        size_bytes,
        stats: part_stats,
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn split_by_year<
    R: RimRead,
    IO: RimIO,
    M: FnMut(&str) -> PstResult<IO>,
    F: FnMut(&ArchiveProgress<'_>),
>(
    reader: &mut MapiStore<R>,
    folders: &[(String, u32)],
    nameid: Option<&PropertyContext>,
    filter: &PstFilter,
    display_name: &str,
    crypt: CryptMethod,
    cancel: Option<&AtomicBool>,
    mut make_part_io: M,
    mut on_progress: F,
) -> PstResult<SplitStats> {
    let mut by_year: BTreeMap<String, BTreeMap<String, Vec<u32>>> = BTreeMap::new();
    for (folder_path, folder_nid) in folders {
        check_cancelled(cancel)?;
        if !folder_path.is_empty() && !filter.matches_folder(folder_path) {
            continue;
        }
        for hdr in reader.list_message_headers(*folder_nid)? {
            let label = hdr
                .timestamp
                .and_then(|ts| time::OffsetDateTime::from_unix_timestamp(ts).ok())
                .map(|dt| format!("{}", dt.year()))
                .unwrap_or_else(|| String::from("undated"));
            by_year
                .entry(label)
                .or_default()
                .entry(folder_path.clone())
                .or_default()
                .push(hdr.nid);
        }
    }

    let mut result = SplitStats::default();
    let mut seen_keys = BTreeSet::new();
    let total_groups = by_year.len();

    for (idx, (year_label, folder_map)) in by_year.into_iter().enumerate() {
        check_cancelled(cancel)?;
        let groups: Vec<(String, Vec<u32>)> = folder_map.into_iter().collect();
        let part_name = format!("{display_name} ({year_label})");
        write_single_part(
            reader,
            &groups,
            &year_label,
            &part_name,
            nameid,
            filter,
            crypt,
            cancel,
            &mut seen_keys,
            &mut result,
            &mut make_part_io,
        )?;
        on_progress(&ArchiveProgress {
            current_folder: &year_label,
            folders_done: idx + 1,
            total_folders: total_groups,
            messages_copied: result.total.messages_copied,
            messages_skipped: result.total.messages_skipped_filter
                + result.total.messages_skipped_duplicate,
        });
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn split_by_folder<
    R: RimRead,
    IO: RimIO,
    M: FnMut(&str) -> PstResult<IO>,
    F: FnMut(&ArchiveProgress<'_>),
>(
    reader: &mut MapiStore<R>,
    folders: &[(String, u32)],
    nameid: Option<&PropertyContext>,
    filter: &PstFilter,
    display_name: &str,
    crypt: CryptMethod,
    cancel: Option<&AtomicBool>,
    mut make_part_io: M,
    mut on_progress: F,
) -> PstResult<SplitStats> {
    let mut result = SplitStats::default();
    let mut seen_keys = BTreeSet::new();
    let total_folders = folders.len();

    for (idx, (folder_path, folder_nid)) in folders.iter().enumerate() {
        check_cancelled(cancel)?;
        if !folder_path.is_empty() && !filter.matches_folder(folder_path) {
            continue;
        }
        let nids = reader.list_message_nids(*folder_nid)?;
        if !nids.is_empty() {
            let label = if folder_path.is_empty() {
                String::from("root")
            } else {
                sanitize_label(folder_path)
            };
            let part_name = if folder_path.is_empty() {
                format!("{display_name} - Root")
            } else {
                format!("{display_name} - {folder_path}")
            };
            let groups = [(folder_path.clone(), nids)];
            write_single_part(
                reader,
                &groups,
                &label,
                &part_name,
                nameid,
                filter,
                crypt,
                cancel,
                &mut seen_keys,
                &mut result,
                &mut make_part_io,
            )?;
        }
        on_progress(&ArchiveProgress {
            current_folder: folder_path,
            folders_done: idx + 1,
            total_folders,
            messages_copied: result.total.messages_copied,
            messages_skipped: result.total.messages_skipped_filter
                + result.total.messages_skipped_duplicate,
        });
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn split_by_limit<
    R: RimRead,
    IO: RimIO,
    M: FnMut(&str) -> PstResult<IO>,
    F: FnMut(&ArchiveProgress<'_>),
>(
    reader: &mut MapiStore<R>,
    folders: &[(String, u32)],
    nameid: Option<&PropertyContext>,
    filter: &PstFilter,
    display_name: &str,
    crypt: CryptMethod,
    limit_bytes: Option<u64>,
    limit_msgs: Option<usize>,
    cancel: Option<&AtomicBool>,
    mut make_part_io: M,
    mut on_progress: F,
) -> PstResult<SplitStats> {
    let mut result = SplitStats::default();
    let mut seen_keys = BTreeSet::new();
    let mut queue: Vec<(String, Vec<u32>)> = Vec::new();
    for (fp, fnid) in folders {
        check_cancelled(cancel)?;
        if !fp.is_empty() && !filter.matches_folder(fp) {
            continue;
        }
        let nids = reader.list_message_nids(*fnid)?;
        if !nids.is_empty() {
            queue.push((fp.clone(), nids));
        }
    }

    let mut part_index = 0usize;
    let mut q_idx = 0usize;
    let mut m_idx = 0usize;

    while q_idx < queue.len() {
        let mut first_accepted: Option<(String, MapiMessageLazy)> = None;
        while q_idx < queue.len() {
            check_cancelled(cancel)?;
            if m_idx >= queue[q_idx].1.len() {
                on_progress(&ArchiveProgress {
                    current_folder: &queue[q_idx].0,
                    folders_done: q_idx + 1,
                    total_folders: queue.len(),
                    messages_copied: result.total.messages_copied,
                    messages_skipped: result.total.messages_skipped_filter
                        + result.total.messages_skipped_duplicate,
                });
                q_idx += 1;
                m_idx = 0;
                continue;
            }
            let mid = queue[q_idx].1[m_idx];
            m_idx += 1;
            match try_read_filtered_message_lazy(reader, mid, filter, &mut seen_keys)? {
                ReadLazyDecision::Copy(m) => {
                    first_accepted = Some((queue[q_idx].0.clone(), *m));
                    break;
                }
                ReadLazyDecision::SkippedFilter => result.total.messages_skipped_filter += 1,
                ReadLazyDecision::SkippedDuplicate => result.total.messages_skipped_duplicate += 1,
                ReadLazyDecision::Failed => result.total.messages_failed += 1,
            }
        }

        let Some((first_fp, first_msg)) = first_accepted else {
            break;
        };

        part_index += 1;
        let label = format!("part_{part_index:03}");
        let mut io = make_part_io(&label)?;
        let part_name = format!("{display_name} ({label})");
        let mut writer = MapiStoreMut::create(&mut io, &part_name, crypt)?;
        if let Some(nmap) = nameid {
            let _ = writer.set_name_to_id_map(nmap);
        }
        let mut part_stats = ArchiveStats::default();
        let mut state = OpenPartState::new();
        state.push(
            &first_fp,
            first_msg,
            reader,
            &mut writer,
            &mut part_stats,
            &mut result.total,
        )?;

        while q_idx < queue.len() {
            check_cancelled(cancel)?;
            let hit_size = limit_bytes.is_some_and(|lim| writer.ndb.amap.file_eof() >= lim);
            let hit_count = limit_msgs.is_some_and(|lim| part_stats.messages_copied >= lim);
            if hit_size || hit_count {
                break;
            }
            if m_idx >= queue[q_idx].1.len() {
                on_progress(&ArchiveProgress {
                    current_folder: &queue[q_idx].0,
                    folders_done: q_idx + 1,
                    total_folders: queue.len(),
                    messages_copied: result.total.messages_copied,
                    messages_skipped: result.total.messages_skipped_filter
                        + result.total.messages_skipped_duplicate,
                });
                q_idx += 1;
                m_idx = 0;
                continue;
            }
            let mid = queue[q_idx].1[m_idx];
            m_idx += 1;
            let msg = match try_read_filtered_message_lazy(reader, mid, filter, &mut seen_keys)? {
                ReadLazyDecision::Copy(m) => *m,
                ReadLazyDecision::SkippedFilter => {
                    part_stats.messages_skipped_filter += 1;
                    result.total.messages_skipped_filter += 1;
                    continue;
                }
                ReadLazyDecision::SkippedDuplicate => {
                    part_stats.messages_skipped_duplicate += 1;
                    result.total.messages_skipped_duplicate += 1;
                    continue;
                }
                ReadLazyDecision::Failed => {
                    part_stats.messages_failed += 1;
                    result.total.messages_failed += 1;
                    continue;
                }
            };
            let fp = queue[q_idx].0.clone();
            state.push(
                &fp,
                msg,
                reader,
                &mut writer,
                &mut part_stats,
                &mut result.total,
            )?;
        }

        check_cancelled(cancel)?;
        let size_bytes = state.finish(&mut writer)?;
        result.total.folders_processed += part_stats.folders_processed;
        result.parts.push(SplitPartStats {
            label,
            size_bytes,
            stats: part_stats,
        });
    }

    Ok(result)
}

fn sanitize_label(path: &str) -> String {
    let s: String = path
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        String::from("folder")
    } else {
        trimmed.to_string()
    }
}
