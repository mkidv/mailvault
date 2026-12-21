// SPDX-License-Identifier: MIT

//! Direct archiving, merging, splitting, and maintenance operations (O(1)-RAM streaming).

mod dedup;
mod split;
mod stats;
mod stream;

/// Maximum Contents Table `TcRow`s buffered before committing a folder's Contents Table.
/// Actual message bodies & attachments are written to disk immediately (O(1) message RAM).
pub(super) const ROW_COMMIT_CHUNK: usize = 512;

pub use dedup::message_dedup_key;
pub use split::{SplitPartStats, SplitStats, SplitStrategy, split_pst, split_pst_with_progress};
pub use stats::{ArchiveProgress, ArchiveStats};
pub use stream::{
    compact_pst, compact_pst_with_filter, compact_pst_with_progress, deduplicate_pst, eml_to_pst,
    merge_psts, merge_psts_with_progress, ost_to_pst, ost_to_pst_with_progress, pst_to_eml,
};
