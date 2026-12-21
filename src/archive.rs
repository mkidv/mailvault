// SPDX-License-Identifier: MIT

//! Direct archiving, merging, splitting, and maintenance operations (O(1)-RAM streaming):
//! - `.ost`/`.pst` → `.pst` (`ost_to_pst`, `ost_to_pst_with_progress`)
//! - Multi-archive merge (`merge_psts`, `merge_psts_with_progress`)
//! - Single-archive split (`split_pst`, `split_pst_with_progress` with `SplitStrategy`)
//! - `.eml` → `.pst` and `.pst`/`.ost` → `.eml` (`eml_to_pst`, `pst_to_eml`)
//! - `compact_pst`: lossless defragmentation/reconstruction of a bloated or fragmented `.pst`

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::crypt::CryptMethod;
use crate::eml::{parse_eml, write_eml};
use crate::error::PstResult;
use crate::filter::PstFilter;
use crate::ltp::TcRow;
use crate::mapi::{MapiMessage, MapiStore, MapiStoreMut};
use rimio::{RimIO, RimRead};

/// Summary statistics returned by archiving, merging, and compaction operations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveStats {
    pub folders_processed: usize,
    pub messages_copied: usize,
    pub messages_skipped_filter: usize,
    pub messages_skipped_duplicate: usize,
    /// Count of unreadable/corrupted messages skipped when `PstFilter::skip_corrupted` is enabled.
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
    /// Splits into parts of at most `max_bytes` bytes (minimum 1 MiB clamped internally).
    #[inline]
    pub const fn by_size(max_bytes: u64) -> Self {
        Self::BySize(max_bytes)
    }

    /// Splits into parts of at most `max_mib` MiB.
    #[inline]
    pub const fn by_size_mib(max_mib: u64) -> Self {
        Self::BySize(max_mib.saturating_mul(1024 * 1024))
    }

    /// Splits into parts of at most `max_gib` GiB.
    #[inline]
    pub const fn by_size_gib(max_gib: u64) -> Self {
        Self::BySize(max_gib.saturating_mul(1024 * 1024 * 1024))
    }

    /// Splits by message calendar year (`"2021"`, `"2022"`, ..., `"undated"`).
    #[inline]
    pub const fn by_year() -> Self {
        Self::ByYear
    }

    /// Splits into one `.pst` per matching non-empty folder.
    #[inline]
    pub const fn by_folder() -> Self {
        Self::ByFolder
    }

    /// Splits into parts containing at most `max_messages` messages each.
    #[inline]
    pub const fn by_message_count(max_messages: usize) -> Self {
        Self::ByMessageCount(max_messages)
    }
}

/// Per-part statistics returned inside [`SplitStats`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SplitPartStats {
    /// Part identifier passed to the `make_part_io` callback (e.g. `"part_001"`, `"2021"`, folder name).
    pub label: String,
    /// Resulting PST size in bytes (`file_eof`).
    pub size_bytes: u64,
    /// Archiving statistics for this part.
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

/// Computes the deduplication key from lightweight message metadata.
fn dedup_key_from_parts(
    internet_message_id: Option<&str>,
    subject: &str,
    timestamp: Option<i64>,
    size: u32,
) -> String {
    if let Some(mid) = internet_message_id
        && !mid.is_empty()
    {
        return format!("mid:{}", mid.trim());
    }
    format!("sig:{}:{}:{}", subject, timestamp.unwrap_or(0), size)
}

/// Computes the deduplication key for a `MapiMessage`.
pub fn message_dedup_key(msg: &MapiMessage) -> String {
    dedup_key_from_parts(
        msg.internet_message_id.as_deref(),
        &msg.subject,
        msg.timestamp(),
        msg.estimated_size(),
    )
}

/// Pre-indexes existing message deduplication keys in `dst_io` using lightweight PC summaries
/// (never reads message bodies or attachments).
fn index_existing_keys<IO: RimIO + ?Sized>(
    dst_io: &mut IO,
    seen_keys: &mut BTreeSet<String>,
) -> PstResult<()> {
    let mut dst_reader = MapiStore::open(dst_io)?;
    for (_fpath, finfo) in dst_reader.walk_folders()? {
        for mid in dst_reader.list_message_nids(finfo.nid)? {
            if let Ok(s) = dst_reader.read_message_summary(mid) {
                seen_keys.insert(dedup_key_from_parts(
                    s.internet_message_id.as_deref(),
                    &s.subject,
                    s.timestamp,
                    s.size,
                ));
            }
        }
    }
    Ok(())
}

/// Maximum Contents Table `TcRow`s buffered before committing a folder's Contents Table.
/// Note: actual message bodies & attachments are written to disk immediately (O(1) RAM).
const ROW_COMMIT_CHUNK: usize = 512;

/// Lightweight pre-filter + deduplication + resilient read helper.
///
/// Reads ONLY the message Property Context summary first (no subnodes/attachments I/O),
/// skipping filtered-out or duplicate messages before touching any attachment blocks.
enum ReadDecision {
    Copy(alloc::boxed::Box<MapiMessage>),
    SkippedFilter,
    SkippedDuplicate,
    Failed,
}

fn try_read_filtered_message<R: RimRead + ?Sized>(
    reader: &mut MapiStore<'_, R>,
    msg_nid: u32,
    filter: &PstFilter,
    seen_keys: &mut BTreeSet<String>,
) -> PstResult<ReadDecision> {
    // 1. Fast path: read only the message PC summary (0 subnode/attachment I/O)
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

    // 2. Load full message (body + recipients + attachments) only for accepted, non-duplicate messages
    let msg = match reader.read_message(msg_nid) {
        Ok(m) => m,
        Err(_) if filter.skip_corrupted => return Ok(ReadDecision::Failed),
        Err(e) => return Err(e),
    };

    if let Some(k) = summary_key {
        seen_keys.insert(k);
    }
    Ok(ReadDecision::Copy(alloc::boxed::Box::new(msg)))
}

/// Streams all matching messages from `reader` into an already-open `writer` with O(1) message RAM.
fn stream_store_into_writer<
    R: RimRead + ?Sized,
    IO: RimIO + ?Sized,
    F: FnMut(&ArchiveProgress<'_>),
>(
    reader: &mut MapiStore<'_, R>,
    writer: &mut MapiStoreMut<'_, IO>,
    filter: &PstFilter,
    seen_keys: &mut BTreeSet<String>,
    stats: &mut ArchiveStats,
    on_progress: &mut F,
) -> PstResult<()> {
    let folders = reader.walk_folders()?;
    let total_folders = folders.len();

    for (folder_idx, (folder_path, folder_info)) in folders.into_iter().enumerate() {
        if !filter.matches_folder(&folder_path) {
            continue;
        }
        let msg_nids = match reader.list_message_nids(folder_info.nid) {
            Ok(n) => n,
            Err(_) if filter.skip_corrupted => {
                stats.messages_failed += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut target_folder_nid: Option<u32> = None;
        let mut pending_rows: Vec<TcRow> = Vec::new();
        let mut unread_added = 0u32;

        for msg_nid in msg_nids {
            let msg = match try_read_filtered_message(reader, msg_nid, filter, seen_keys)? {
                ReadDecision::Copy(m) => *m,
                ReadDecision::SkippedFilter => {
                    stats.messages_skipped_filter += 1;
                    continue;
                }
                ReadDecision::SkippedDuplicate => {
                    stats.messages_skipped_duplicate += 1;
                    continue;
                }
                ReadDecision::Failed => {
                    stats.messages_failed += 1;
                    continue;
                }
            };

            let dst_nid = match target_folder_nid {
                Some(id) => id,
                None => {
                    let id = writer.ensure_folder_path(&folder_path)?;
                    target_folder_nid = Some(id);
                    stats.folders_processed += 1;
                    id
                }
            };

            // Stream message directly to NDB storage; drop msg immediately after to keep RAM O(1)
            let (_new_nid, row, is_unread) = writer.add_message_deferred(dst_nid, &msg)?;
            if is_unread {
                unread_added += 1;
            }
            stats.attachments_copied += msg.attachments.len();
            stats.messages_copied += 1;
            pending_rows.push(row);
            drop(msg);

            if pending_rows.len() >= ROW_COMMIT_CHUNK {
                let rows = core::mem::take(&mut pending_rows);
                writer.commit_folder_rows(dst_nid, rows, unread_added)?;
                unread_added = 0;
            }
        }

        if let Some(dst_nid) = target_folder_nid
            && !pending_rows.is_empty()
        {
            writer.commit_folder_rows(dst_nid, pending_rows, unread_added)?;
        }

        on_progress(&ArchiveProgress {
            current_folder: &folder_path,
            folders_done: folder_idx + 1,
            total_folders,
            messages_copied: stats.messages_copied,
            messages_skipped: stats.messages_skipped_filter + stats.messages_skipped_duplicate,
        });
    }

    Ok(())
}

/// Archives messages from a source `.ost` or `.pst` (`src_io`) into a target Unicode v23 `.pst` (`dst_io`)
/// using O(1)-RAM streaming writes.
pub fn ost_to_pst<R: RimRead + ?Sized, IO: RimIO + ?Sized>(
    src_io: &mut R,
    dst_io: &mut IO,
    filter: &PstFilter,
    append: bool,
    display_name: &str,
    crypt: CryptMethod,
) -> PstResult<ArchiveStats> {
    ost_to_pst_with_progress(src_io, dst_io, filter, append, display_name, crypt, |_| {})
}

/// Archives messages from a source `.ost` or `.pst` (`src_io`) into a target Unicode v23 `.pst` (`dst_io`),
/// invoking `on_progress` after each folder and using O(1)-RAM streaming writes + cross-run deduplication.
pub fn ost_to_pst_with_progress<
    R: RimRead + ?Sized,
    IO: RimIO + ?Sized,
    F: FnMut(&ArchiveProgress<'_>),
>(
    src_io: &mut R,
    dst_io: &mut IO,
    filter: &PstFilter,
    append: bool,
    display_name: &str,
    crypt: CryptMethod,
    mut on_progress: F,
) -> PstResult<ArchiveStats> {
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    if append && filter.deduplicate {
        index_existing_keys(dst_io, &mut seen_keys)?;
    }

    let mut reader = MapiStore::open(src_io)?;
    let mut writer = if append {
        MapiStoreMut::open_append(dst_io)?
    } else {
        let mut w = MapiStoreMut::create(dst_io, display_name, crypt)?;
        if let Ok(nameid) = reader.read_name_to_id_map() {
            let _ = w.set_name_to_id_map(&nameid);
        }
        w
    };

    let mut stats = ArchiveStats::default();
    stream_store_into_writer(
        &mut reader,
        &mut writer,
        filter,
        &mut seen_keys,
        &mut stats,
        &mut on_progress,
    )?;

    writer.flush()?;
    Ok(stats)
}

/// Merges multiple `.pst` / `.ost` archives into a single target Unicode v23 `.pst` (`dst_io`)
/// in one session with cross-source deduplication and O(1)-RAM streaming.
pub fn merge_psts<IO: RimIO + ?Sized>(
    sources: &mut [&mut dyn RimRead],
    dst_io: &mut IO,
    filter: &PstFilter,
    append: bool,
    display_name: &str,
    crypt: CryptMethod,
) -> PstResult<ArchiveStats> {
    merge_psts_with_progress(sources, dst_io, filter, append, display_name, crypt, |_| {})
}

/// Merges multiple `.pst` / `.ost` archives into a single target Unicode v23 `.pst` (`dst_io`),
/// reporting progress after each folder.
pub fn merge_psts_with_progress<IO: RimIO + ?Sized, F: FnMut(&ArchiveProgress<'_>)>(
    sources: &mut [&mut dyn RimRead],
    dst_io: &mut IO,
    filter: &PstFilter,
    append: bool,
    display_name: &str,
    crypt: CryptMethod,
    mut on_progress: F,
) -> PstResult<ArchiveStats> {
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    if append && filter.deduplicate {
        index_existing_keys(dst_io, &mut seen_keys)?;
    }

    let mut writer = if append {
        MapiStoreMut::open_append(dst_io)?
    } else {
        MapiStoreMut::create(dst_io, display_name, crypt)?
    };
    let mut copied_nameid = append;
    let mut stats = ArchiveStats::default();

    for src in sources.iter_mut() {
        let mut reader = MapiStore::open(*src)?;
        if !copied_nameid {
            if let Ok(nameid) = reader.read_name_to_id_map() {
                let _ = writer.set_name_to_id_map(&nameid);
            }
            copied_nameid = true;
        }
        stream_store_into_writer(
            &mut reader,
            &mut writer,
            filter,
            &mut seen_keys,
            &mut stats,
            &mut on_progress,
        )?;
    }

    writer.flush()?;
    Ok(stats)
}

/// Splits a `.pst` or `.ost` archive (`src_io`) into multiple Unicode v23 `.pst` parts according
/// to `strategy` and `filter`, calling `make_part_io(label)` to obtain each output `RimIO`.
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

/// Splits a `.pst` or `.ost` archive (`src_io`) into multiple Unicode v23 `.pst` parts with
/// progress reporting and O(1)-RAM streaming.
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
    mut make_part_io: M,
    mut on_progress: F,
) -> PstResult<SplitStats> {
    let mut reader = MapiStore::open(src_io)?;
    let nameid = reader.read_name_to_id_map().ok();
    let folders = reader.walk_folders()?;
    let total_folders = folders.len();

    let mut result = SplitStats::default();
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();

    match strategy {
        SplitStrategy::ByYear => {
            // Lightweight pass 1: group (folder_path, msg_nid) by calendar year from Contents Table headers
            let mut by_year: BTreeMap<String, Vec<(String, u32)>> = BTreeMap::new();
            for (folder_path, folder_info) in &folders {
                if !filter.matches_folder(folder_path) {
                    continue;
                }
                for hdr in reader.list_message_headers(folder_info.nid)? {
                    let label = hdr
                        .timestamp
                        .and_then(|ts| time::OffsetDateTime::from_unix_timestamp(ts).ok())
                        .map(|dt| format!("{}", dt.year()))
                        .unwrap_or_else(|| String::from("undated"));
                    by_year
                        .entry(label)
                        .or_default()
                        .push((folder_path.clone(), hdr.nid));
                }
            }

            // Streaming pass 2: one output PST open at a time, O(1) message RAM
            let total_groups = by_year.len();
            for (grp_idx, (year_label, items)) in by_year.into_iter().enumerate() {
                let mut part_io: Option<IO> = None;
                let mut part_stats = ArchiveStats::default();
                let mut by_folder: BTreeMap<String, Vec<u32>> = BTreeMap::new();
                for (fp, mid) in items {
                    by_folder.entry(fp).or_default().push(mid);
                }

                // Collect filtered messages per folder, lazily creating part_io only if >= 1 matches
                let mut created_io = None;
                let mut pending_first: Option<(String, MapiMessage)> = None;
                let mut remaining_folders: Vec<(String, Vec<u32>)> = Vec::new();
                for (fp, nids) in by_folder {
                    let mut rest_nids = Vec::new();
                    for mid in nids {
                        if created_io.is_some() {
                            rest_nids.push(mid);
                            continue;
                        }
                        let msg = match try_read_filtered_message(
                            &mut reader,
                            mid,
                            filter,
                            &mut seen_keys,
                        )? {
                            ReadDecision::Copy(m) => *m,
                            ReadDecision::SkippedFilter => {
                                part_stats.messages_skipped_filter += 1;
                                result.total.messages_skipped_filter += 1;
                                continue;
                            }
                            ReadDecision::SkippedDuplicate => {
                                part_stats.messages_skipped_duplicate += 1;
                                result.total.messages_skipped_duplicate += 1;
                                continue;
                            }
                            ReadDecision::Failed => {
                                part_stats.messages_failed += 1;
                                result.total.messages_failed += 1;
                                continue;
                            }
                        };
                        created_io = Some(make_part_io(&year_label)?);
                        pending_first = Some((fp.clone(), msg));
                    }
                    if !rest_nids.is_empty() {
                        remaining_folders.push((fp, rest_nids));
                    }
                }

                if let Some(mut io) = created_io {
                    let part_name = format!("{display_name} ({year_label})");
                    let mut writer = MapiStoreMut::create(&mut io, &part_name, crypt)?;
                    if let Some(ref nmap) = nameid {
                        let _ = writer.set_name_to_id_map(nmap);
                    }
                    let mut folder_nid_cache: BTreeMap<String, u32> = BTreeMap::new();

                    if let Some((fp, first_msg)) = pending_first {
                        let fnid = writer.ensure_folder_path(&fp)?;
                        folder_nid_cache.insert(fp, fnid);
                        part_stats.folders_processed += 1;
                        let (_nid, row, unread) = writer.add_message_deferred(fnid, &first_msg)?;
                        writer.commit_folder_rows(fnid, alloc::vec![row], u32::from(unread))?;
                        part_stats.attachments_copied += first_msg.attachments.len();
                        part_stats.messages_copied += 1;
                    }

                    for (fp, nids) in remaining_folders {
                        let mut pending_rows = Vec::new();
                        let mut unread_added = 0u32;
                        let mut target_fnid = folder_nid_cache.get(&fp).copied();

                        for mid in nids {
                            let msg = match try_read_filtered_message(
                                &mut reader,
                                mid,
                                filter,
                                &mut seen_keys,
                            )? {
                                ReadDecision::Copy(m) => *m,
                                ReadDecision::SkippedFilter => {
                                    part_stats.messages_skipped_filter += 1;
                                    result.total.messages_skipped_filter += 1;
                                    continue;
                                }
                                ReadDecision::SkippedDuplicate => {
                                    part_stats.messages_skipped_duplicate += 1;
                                    result.total.messages_skipped_duplicate += 1;
                                    continue;
                                }
                                ReadDecision::Failed => {
                                    part_stats.messages_failed += 1;
                                    result.total.messages_failed += 1;
                                    continue;
                                }
                            };
                            let fnid = match target_fnid {
                                Some(id) => id,
                                None => {
                                    let id = writer.ensure_folder_path(&fp)?;
                                    folder_nid_cache.insert(fp.clone(), id);
                                    target_fnid = Some(id);
                                    part_stats.folders_processed += 1;
                                    id
                                }
                            };
                            let (_nid, row, unread) = writer.add_message_deferred(fnid, &msg)?;
                            if unread {
                                unread_added += 1;
                            }
                            part_stats.attachments_copied += msg.attachments.len();
                            part_stats.messages_copied += 1;
                            pending_rows.push(row);
                            drop(msg);

                            if pending_rows.len() >= ROW_COMMIT_CHUNK {
                                let rows = core::mem::take(&mut pending_rows);
                                writer.commit_folder_rows(fnid, rows, unread_added)?;
                                unread_added = 0;
                            }
                        }

                        if let Some(fnid) = target_fnid
                            && !pending_rows.is_empty()
                        {
                            writer.commit_folder_rows(fnid, pending_rows, unread_added)?;
                        }
                    }

                    writer.flush()?;
                    let size_bytes = writer.ndb.amap.file_eof();
                    drop(writer);
                    part_io = Some(io);

                    result.total.folders_processed += part_stats.folders_processed;
                    result.total.messages_copied += part_stats.messages_copied;
                    result.total.attachments_copied += part_stats.attachments_copied;
                    result.parts.push(SplitPartStats {
                        label: year_label.clone(),
                        size_bytes,
                        stats: part_stats,
                    });
                }
                drop(part_io);

                on_progress(&ArchiveProgress {
                    current_folder: &year_label,
                    folders_done: grp_idx + 1,
                    total_folders: total_groups,
                    messages_copied: result.total.messages_copied,
                    messages_skipped: result.total.messages_skipped_filter
                        + result.total.messages_skipped_duplicate,
                });
            }
        }

        SplitStrategy::ByFolder => {
            for (folder_idx, (folder_path, folder_info)) in folders.into_iter().enumerate() {
                if !filter.matches_folder(&folder_path) {
                    continue;
                }
                let msg_nids = reader.list_message_nids(folder_info.nid)?;
                if msg_nids.is_empty() {
                    continue;
                }
                let label = sanitize_label(&folder_path);
                let mut part_stats = ArchiveStats::default();
                let mut part_io: Option<IO> = None;
                let mut first_msg: Option<MapiMessage> = None;
                let mut rest_nids = Vec::new();

                for mid in msg_nids {
                    if part_io.is_some() {
                        rest_nids.push(mid);
                        continue;
                    }
                    let msg = match try_read_filtered_message(
                        &mut reader,
                        mid,
                        filter,
                        &mut seen_keys,
                    )? {
                        ReadDecision::Copy(m) => *m,
                        ReadDecision::SkippedFilter => {
                            part_stats.messages_skipped_filter += 1;
                            result.total.messages_skipped_filter += 1;
                            continue;
                        }
                        ReadDecision::SkippedDuplicate => {
                            part_stats.messages_skipped_duplicate += 1;
                            result.total.messages_skipped_duplicate += 1;
                            continue;
                        }
                        ReadDecision::Failed => {
                            part_stats.messages_failed += 1;
                            result.total.messages_failed += 1;
                            continue;
                        }
                    };
                    part_io = Some(make_part_io(&label)?);
                    first_msg = Some(msg);
                }

                if let Some(mut io) = part_io {
                    let part_name = format!("{display_name} - {folder_path}");
                    let mut writer = MapiStoreMut::create(&mut io, &part_name, crypt)?;
                    if let Some(ref nmap) = nameid {
                        let _ = writer.set_name_to_id_map(nmap);
                    }
                    let fnid = writer.ensure_folder_path(&folder_path)?;
                    part_stats.folders_processed = 1;
                    let mut pending_rows = Vec::new();
                    let mut unread_added = 0u32;

                    if let Some(msg) = first_msg {
                        let (_nid, row, unread) = writer.add_message_deferred(fnid, &msg)?;
                        if unread {
                            unread_added += 1;
                        }
                        part_stats.attachments_copied += msg.attachments.len();
                        part_stats.messages_copied += 1;
                        pending_rows.push(row);
                    }

                    for mid in rest_nids {
                        let msg = match try_read_filtered_message(
                            &mut reader,
                            mid,
                            filter,
                            &mut seen_keys,
                        )? {
                            ReadDecision::Copy(m) => *m,
                            ReadDecision::SkippedFilter => {
                                part_stats.messages_skipped_filter += 1;
                                result.total.messages_skipped_filter += 1;
                                continue;
                            }
                            ReadDecision::SkippedDuplicate => {
                                part_stats.messages_skipped_duplicate += 1;
                                result.total.messages_skipped_duplicate += 1;
                                continue;
                            }
                            ReadDecision::Failed => {
                                part_stats.messages_failed += 1;
                                result.total.messages_failed += 1;
                                continue;
                            }
                        };
                        let (_nid, row, unread) = writer.add_message_deferred(fnid, &msg)?;
                        if unread {
                            unread_added += 1;
                        }
                        part_stats.attachments_copied += msg.attachments.len();
                        part_stats.messages_copied += 1;
                        pending_rows.push(row);
                        drop(msg);

                        if pending_rows.len() >= ROW_COMMIT_CHUNK {
                            let rows = core::mem::take(&mut pending_rows);
                            writer.commit_folder_rows(fnid, rows, unread_added)?;
                            unread_added = 0;
                        }
                    }

                    if !pending_rows.is_empty() {
                        writer.commit_folder_rows(fnid, pending_rows, unread_added)?;
                    }
                    writer.flush()?;
                    let size_bytes = writer.ndb.amap.file_eof();
                    drop(writer);

                    result.total.folders_processed += 1;
                    result.total.messages_copied += part_stats.messages_copied;
                    result.total.attachments_copied += part_stats.attachments_copied;
                    result.parts.push(SplitPartStats {
                        label,
                        size_bytes,
                        stats: part_stats,
                    });
                }

                on_progress(&ArchiveProgress {
                    current_folder: &folder_path,
                    folders_done: folder_idx + 1,
                    total_folders,
                    messages_copied: result.total.messages_copied,
                    messages_skipped: result.total.messages_skipped_filter
                        + result.total.messages_skipped_duplicate,
                });
            }
        }

        SplitStrategy::BySize(_) | SplitStrategy::ByMessageCount(_) => {
            let (limit_bytes, limit_msgs) = match strategy {
                SplitStrategy::BySize(b) => (Some(b.max(512 * 1024)), None),
                SplitStrategy::ByMessageCount(c) => (None, Some(c.max(1))),
                _ => unreachable!(),
            };

            struct OpenPartState {
                folder_nids: BTreeMap<String, u32>,
                current_folder: Option<(u32, Vec<TcRow>, u32)>,
            }

            fn push_split_msg<IO: RimIO>(
                fp: &str,
                msg: MapiMessage,
                w: &mut MapiStoreMut<'_, IO>,
                state: &mut OpenPartState,
                part_stats: &mut ArchiveStats,
                total: &mut ArchiveStats,
            ) -> PstResult<()> {
                let fnid = match state.folder_nids.get(fp).copied() {
                    Some(id) => id,
                    None => {
                        let id = w.ensure_folder_path(fp)?;
                        state.folder_nids.insert(fp.to_string(), id);
                        part_stats.folders_processed += 1;
                        id
                    }
                };
                if let Some((prev_fnid, _, _)) = &state.current_folder
                    && *prev_fnid != fnid
                    && let Some((pf, rows, unread)) = state.current_folder.take()
                {
                    w.commit_folder_rows(pf, rows, unread)?;
                }
                let (_nid, row, unread) = w.add_message_deferred(fnid, &msg)?;
                part_stats.attachments_copied += msg.attachments.len();
                part_stats.messages_copied += 1;
                total.attachments_copied += msg.attachments.len();
                total.messages_copied += 1;
                drop(msg);

                let entry = state
                    .current_folder
                    .get_or_insert_with(|| (fnid, Vec::new(), 0));
                entry.1.push(row);
                if unread {
                    entry.2 += 1;
                }
                if entry.1.len() >= ROW_COMMIT_CHUNK {
                    let (pf, rows, u) = state.current_folder.take().unwrap();
                    w.commit_folder_rows(pf, rows, u)?;
                }
                Ok(())
            }

            let mut part_index = 0usize;
            let mut queue: Vec<(String, Vec<u32>)> = Vec::new();
            for (fp, fi) in folders {
                if !filter.matches_folder(&fp) {
                    continue;
                }
                let nids = reader.list_message_nids(fi.nid)?;
                if !nids.is_empty() {
                    queue.push((fp, nids));
                }
            }

            let mut q_idx = 0usize;
            let mut m_idx = 0usize;

            while q_idx < queue.len() {
                let mut first_accepted: Option<(String, MapiMessage)> = None;
                while q_idx < queue.len() {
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
                    let msg = match try_read_filtered_message(
                        &mut reader,
                        mid,
                        filter,
                        &mut seen_keys,
                    )? {
                        ReadDecision::Copy(m) => *m,
                        ReadDecision::SkippedFilter => {
                            result.total.messages_skipped_filter += 1;
                            continue;
                        }
                        ReadDecision::SkippedDuplicate => {
                            result.total.messages_skipped_duplicate += 1;
                            continue;
                        }
                        ReadDecision::Failed => {
                            result.total.messages_failed += 1;
                            continue;
                        }
                    };
                    first_accepted = Some((queue[q_idx].0.clone(), msg));
                    break;
                }

                let Some((first_fp, first_msg)) = first_accepted else {
                    break;
                };

                part_index += 1;
                let active_label = format!("part_{part_index:03}");
                let mut io = make_part_io(&active_label)?;
                let mut part_stats = ArchiveStats::default();
                let mut state = OpenPartState {
                    folder_nids: BTreeMap::new(),
                    current_folder: None,
                };

                let part_name = format!("{display_name} ({active_label})");
                let mut writer = MapiStoreMut::create(&mut io, &part_name, crypt)?;
                if let Some(ref nmap) = nameid {
                    let _ = writer.set_name_to_id_map(nmap);
                }

                push_split_msg(
                    &first_fp,
                    first_msg,
                    &mut writer,
                    &mut state,
                    &mut part_stats,
                    &mut result.total,
                )?;

                while q_idx < queue.len() {
                    let hit_size = limit_bytes
                        .map(|lim| writer.ndb.amap.file_eof() >= lim)
                        .unwrap_or(false);
                    let hit_count = limit_msgs
                        .map(|lim| part_stats.messages_copied >= lim)
                        .unwrap_or(false);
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
                    let msg = match try_read_filtered_message(
                        &mut reader,
                        mid,
                        filter,
                        &mut seen_keys,
                    )? {
                        ReadDecision::Copy(m) => *m,
                        ReadDecision::SkippedFilter => {
                            part_stats.messages_skipped_filter += 1;
                            result.total.messages_skipped_filter += 1;
                            continue;
                        }
                        ReadDecision::SkippedDuplicate => {
                            part_stats.messages_skipped_duplicate += 1;
                            result.total.messages_skipped_duplicate += 1;
                            continue;
                        }
                        ReadDecision::Failed => {
                            part_stats.messages_failed += 1;
                            result.total.messages_failed += 1;
                            continue;
                        }
                    };
                    let fp = queue[q_idx].0.clone();
                    push_split_msg(
                        &fp,
                        msg,
                        &mut writer,
                        &mut state,
                        &mut part_stats,
                        &mut result.total,
                    )?;
                }

                if let Some((pf, rows, unread)) = state.current_folder.take() {
                    writer.commit_folder_rows(pf, rows, unread)?;
                }
                writer.flush()?;
                let size_bytes = writer.ndb.amap.file_eof();
                drop(writer);

                result.total.folders_processed += part_stats.folders_processed;
                result.parts.push(SplitPartStats {
                    label: active_label,
                    size_bytes,
                    stats: part_stats,
                });
            }
        }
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

/// Losslessly compacts / reconstructs a `.pst` or `.ost` (`src_io`) into a fresh, unfragmented
/// Unicode v23 `.pst` (`dst_io`), preserving display name, Named Properties, folders, and all messages.
pub fn compact_pst<R: RimRead + ?Sized, IO: RimIO + ?Sized>(
    src_io: &mut R,
    dst_io: &mut IO,
    crypt: CryptMethod,
) -> PstResult<ArchiveStats> {
    compact_pst_with_filter(src_io, dst_io, &PstFilter::default(), crypt)
}

/// Compacts / reconstructs a `.pst` or `.ost` (`src_io`) into a fresh Unicode v23 `.pst` (`dst_io`)
/// applying `filter` (e.g. deduplication, date/folder pruning, or `skip_corrupted`).
pub fn compact_pst_with_filter<R: RimRead + ?Sized, IO: RimIO + ?Sized>(
    src_io: &mut R,
    dst_io: &mut IO,
    filter: &PstFilter,
    crypt: CryptMethod,
) -> PstResult<ArchiveStats> {
    compact_pst_with_progress(src_io, dst_io, filter, crypt, |_| {})
}

/// Compacts / reconstructs a `.pst` or `.ost` (`src_io`) into a fresh Unicode v23 `.pst` (`dst_io`)
/// with filtering and progress reporting.
pub fn compact_pst_with_progress<
    R: RimRead + ?Sized,
    IO: RimIO + ?Sized,
    F: FnMut(&ArchiveProgress<'_>),
>(
    src_io: &mut R,
    dst_io: &mut IO,
    filter: &PstFilter,
    crypt: CryptMethod,
    on_progress: F,
) -> PstResult<ArchiveStats> {
    let display_name = {
        let reader = MapiStore::open(src_io)?;
        reader.display_name.clone()
    };
    ost_to_pst_with_progress(
        src_io,
        dst_io,
        filter,
        false,
        &display_name,
        crypt,
        on_progress,
    )
}

/// Compacts and deduplicates a `.pst` or `.ost` (`src_io`) into a fresh Unicode v23 `.pst` (`dst_io`)
/// in a single call (pre-filtering duplicate messages without loading their attachments).
pub fn deduplicate_pst<R: RimRead + ?Sized, IO: RimIO + ?Sized>(
    src_io: &mut R,
    dst_io: &mut IO,
    crypt: CryptMethod,
) -> PstResult<ArchiveStats> {
    let filter = PstFilter::new().deduplicate(true);
    compact_pst_with_filter(src_io, dst_io, &filter, crypt)
}

/// Parses an `.eml` byte slice and appends it into `folder_path` inside `store`.
/// Returns the newly allocated message NID.
pub fn eml_to_pst<IO: RimIO + ?Sized>(
    eml_bytes: &[u8],
    store: &mut MapiStoreMut<'_, IO>,
    folder_path: &str,
) -> PstResult<u32> {
    let msg = parse_eml(eml_bytes)?;
    let folder_nid = store.ensure_folder_path(folder_path)?;
    store.add_message(folder_nid, &msg)
}

/// Exports a single message (`message_nid`) from a `.pst`/`.ost` store into RFC 5322 `.eml` bytes.
pub fn pst_to_eml<R: RimRead + ?Sized>(
    store: &mut MapiStore<'_, R>,
    message_nid: u32,
) -> PstResult<Vec<u8>> {
    let msg = store.read_message(message_nid)?;
    Ok(write_eml(&msg))
}
