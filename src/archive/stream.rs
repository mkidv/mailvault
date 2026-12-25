// SPDX-License-Identifier: MIT

//! Bounded-memory streaming archive, merge, compact, deduplicate, and EML helpers.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::crypt::CryptMethod;
use crate::eml::{parse_eml, write_eml};
use crate::error::{PstError, PstResult};
use crate::filter::PstFilter;
use crate::ltp::TcRow;
use crate::mapi::{MapiStore, MapiStoreMut, NameIdMap, remap_lazy_message_props};
use rimio::{RimIO, RimRead};

use super::ROW_COMMIT_CHUNK;
use super::dedup::{ReadLazyDecision, index_existing_keys, try_read_filtered_message_lazy};
use super::stats::{ArchiveProgress, ArchiveStats};

#[inline]
fn check_cancelled(cancel: Option<&AtomicBool>) -> PstResult<()> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(PstError::Cancelled);
    }
    Ok(())
}

/// Streams all matching messages (including root-level `ipm_subtree_nid` messages) from `reader`
/// into an already-open `writer`, streaming large attachments directly via `PstBlockRimRead`.
#[allow(clippy::too_many_arguments)]
fn stream_store_into_writer<R: RimRead, IO: RimIO + ?Sized, F: FnMut(&ArchiveProgress<'_>)>(
    reader: &mut MapiStore<R>,
    writer: &mut MapiStoreMut<'_, IO>,
    filter: &PstFilter,
    prop_remap: &BTreeMap<u16, u16>,
    seen_keys: &mut BTreeSet<String>,
    stats: &mut ArchiveStats,
    cancel: Option<&AtomicBool>,
    on_progress: &mut F,
) -> PstResult<()> {
    reader.set_read_mode(filter.read_mode);
    let mut folders: Vec<(String, u32)> = Vec::new();
    let root_nid = reader.ipm_subtree_nid;
    if !reader.list_message_nids(root_nid)?.is_empty() {
        folders.push((String::new(), root_nid));
    }
    for (p, fi) in reader.walk_folders()? {
        folders.push((p, fi.nid));
    }
    let total_folders = folders.len();

    for (folder_idx, (folder_path, folder_nid)) in folders.into_iter().enumerate() {
        check_cancelled(cancel)?;
        if !folder_path.is_empty() && !filter.matches_folder(&folder_path) {
            continue;
        }
        let msg_nids = match reader.list_message_nids(folder_nid) {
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
            check_cancelled(cancel)?;
            let mut msg = match try_read_filtered_message_lazy(reader, msg_nid, filter, seen_keys)?
            {
                ReadLazyDecision::Copy(m) => *m,
                ReadLazyDecision::SkippedFilter => {
                    stats.messages_skipped_filter += 1;
                    continue;
                }
                ReadLazyDecision::SkippedDuplicate => {
                    stats.messages_skipped_duplicate += 1;
                    continue;
                }
                ReadLazyDecision::Failed => {
                    stats.messages_failed += 1;
                    continue;
                }
            };
            if !prop_remap.is_empty() {
                remap_lazy_message_props(&mut msg, prop_remap);
            }

            let dst_nid = match target_folder_nid {
                Some(id) => id,
                None => {
                    let id = if folder_path.is_empty() {
                        writer.ipm_subtree_nid
                    } else {
                        writer.ensure_folder_path(&folder_path)?
                    };
                    target_folder_nid = Some(id);
                    stats.folders_processed += 1;
                    id
                }
            };

            let (_new_nid, row, is_unread) =
                writer.add_message_lazy_deferred(dst_nid, &msg, reader)?;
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

/// Archives messages from a source `.ost` or `.pst` (`src_io`) into a target Unicode v23 `.pst` (`dst_io`).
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
/// invoking `on_progress` after each folder and using bounded-memory streaming writes + cross-run deduplication.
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
    on_progress: F,
) -> PstResult<ArchiveStats> {
    ost_to_pst_with_control(
        src_io,
        dst_io,
        filter,
        append,
        display_name,
        crypt,
        None,
        on_progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ost_to_pst_with_control<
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
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> PstResult<ArchiveStats> {
    check_cancelled(cancel)?;
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    if append && filter.deduplicate {
        index_existing_keys(dst_io, &mut seen_keys)?;
    }

    let mut reader = MapiStore::open(src_io)?;
    let mut prop_remap: BTreeMap<u16, u16> = BTreeMap::new();
    let mut writer = if append {
        let mut w = MapiStoreMut::open_append(dst_io)?;
        if let Ok(src_pc) = reader.read_name_to_id_map() {
            let src_map = NameIdMap::from_pc(&src_pc);
            if !src_map.is_empty() {
                let mut dst_map = w
                    .read_name_to_id_map()
                    .map(|pc| NameIdMap::from_pc(&pc))
                    .unwrap_or_default();
                let before = dst_map.len();
                prop_remap = dst_map.merge_from(&src_map);
                if dst_map.len() != before {
                    let _ = w.set_name_to_id_map(&dst_map.to_pc());
                }
            }
        }
        w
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
        &prop_remap,
        &mut seen_keys,
        &mut stats,
        cancel,
        &mut on_progress,
    )?;

    check_cancelled(cancel)?;
    writer.flush()?;
    Ok(stats)
}

/// Merges multiple `.pst` / `.ost` archives into a single target Unicode v23 `.pst` (`dst_io`)
/// in one session with cross-source deduplication and bounded-memory streaming.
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
    on_progress: F,
) -> PstResult<ArchiveStats> {
    merge_psts_with_control(
        sources,
        dst_io,
        filter,
        append,
        display_name,
        crypt,
        None,
        on_progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_psts_with_control<IO: RimIO + ?Sized, F: FnMut(&ArchiveProgress<'_>)>(
    sources: &mut [&mut dyn RimRead],
    dst_io: &mut IO,
    filter: &PstFilter,
    append: bool,
    display_name: &str,
    crypt: CryptMethod,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> PstResult<ArchiveStats> {
    check_cancelled(cancel)?;
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    if append && filter.deduplicate {
        index_existing_keys(dst_io, &mut seen_keys)?;
    }

    let mut writer = if append {
        MapiStoreMut::open_append(dst_io)?
    } else {
        MapiStoreMut::create(dst_io, display_name, crypt)?
    };
    let mut dst_nameid = if append {
        writer
            .read_name_to_id_map()
            .map(|pc| NameIdMap::from_pc(&pc))
            .unwrap_or_default()
    } else {
        NameIdMap::new()
    };
    let mut nameid_dirty = false;
    let mut stats = ArchiveStats::default();

    for src in sources.iter_mut() {
        check_cancelled(cancel)?;
        let mut reader = MapiStore::open(&mut **src)?;
        let prop_remap = if let Ok(src_pc) = reader.read_name_to_id_map() {
            let src_map = NameIdMap::from_pc(&src_pc);
            if !src_map.is_empty() {
                let before = dst_nameid.len();
                let remap = dst_nameid.merge_from(&src_map);
                if dst_nameid.len() != before {
                    nameid_dirty = true;
                }
                remap
            } else {
                BTreeMap::new()
            }
        } else {
            BTreeMap::new()
        };
        stream_store_into_writer(
            &mut reader,
            &mut writer,
            filter,
            &prop_remap,
            &mut seen_keys,
            &mut stats,
            cancel,
            &mut on_progress,
        )?;
    }

    check_cancelled(cancel)?;
    if nameid_dirty {
        let _ = writer.set_name_to_id_map(&dst_nameid.to_pc());
    }

    writer.flush()?;
    Ok(stats)
}

/// Losslessly compacts / reconstructs a `.pst` or `.ost` (`src_io`) into a fresh, unfragmented
/// Unicode v23 `.pst` (`dst_io`).
pub fn compact_pst<R: RimRead + ?Sized, IO: RimIO + ?Sized>(
    src_io: &mut R,
    dst_io: &mut IO,
    crypt: CryptMethod,
) -> PstResult<ArchiveStats> {
    compact_pst_with_filter(src_io, dst_io, &PstFilter::default(), crypt)
}

/// Compacts / reconstructs a `.pst` or `.ost` (`src_io`) into a fresh Unicode v23 `.pst` (`dst_io`)
/// applying `filter`.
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
        let reader = MapiStore::open(&mut *src_io)?;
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
/// in a single call.
pub fn deduplicate_pst<R: RimRead + ?Sized, IO: RimIO + ?Sized>(
    src_io: &mut R,
    dst_io: &mut IO,
    crypt: CryptMethod,
) -> PstResult<ArchiveStats> {
    let filter = PstFilter::new().deduplicate(true);
    compact_pst_with_filter(src_io, dst_io, &filter, crypt)
}

/// Parses an `.eml` byte slice and appends it into `folder_path` inside `store`.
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
pub fn pst_to_eml<R: RimRead>(store: &mut MapiStore<R>, message_nid: u32) -> PstResult<Vec<u8>> {
    let msg = store.read_message(message_nid)?;
    Ok(write_eml(&msg))
}
