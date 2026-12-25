// SPDX-License-Identifier: MIT

//! `mailvault`: Pure-Rust Microsoft Outlook `.pst`/`.ost`, `.eml`, `.mbox`, and `Maildir`
//! archive engine & CLI powered by `rimio`.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod archive;
pub mod checker;
pub mod crc;
pub mod crypt;
pub mod eml;
pub mod error;
pub mod filter;
pub mod io_ext;
pub mod jobs;
pub mod ltp;
#[cfg(feature = "std")]
pub mod maildir;
pub mod mapi;
pub mod mbox;
pub mod ndb;

pub use archive::{
    ArchiveProgress, ArchiveStats, SplitPartStats, SplitStats, SplitStrategy, compact_pst,
    compact_pst_with_filter, compact_pst_with_progress, deduplicate_pst, eml_to_pst, merge_psts,
    merge_psts_with_progress, message_dedup_key, ost_to_pst, ost_to_pst_with_progress, pst_to_eml,
    split_pst, split_pst_with_progress,
};
pub use checker::{
    CheckFinding, CheckOptions, CheckReport, CheckSeverity, EmlChecker, MailChecker, PstChecker,
};
#[cfg(feature = "std")]
pub use checker::{MaildirChecker, MboxChecker};
pub use crypt::CryptMethod;
pub use eml::{parse_eml, write_eml};
pub use error::{MailError, MailResult, PstError, PstResult};
pub use filter::{MailFilter, MessageSummary, PstFilter};
pub use io_ext::PstBlockRimRead;
#[cfg(feature = "std")]
pub use io_ext::fs_io;
pub use jobs::{ArchiveJob, CompactJob, MergeJob, SplitJob};
#[cfg(feature = "std")]
pub use jobs::{ExtractStats, extract_attachments};
#[cfg(feature = "std")]
pub use maildir::{maildir_to_pst, pst_to_maildir};
pub use mapi::{
    AttachmentDataRef, AttachmentStreamRef, FolderInfo, MapiAppointment, MapiAttachment,
    MapiContact, MapiMessage, MapiMessageLazy, MapiRecipient, MapiStore, MapiStoreMut, MapiTask,
    NameIdMap, NamedPropGuid, NamedPropKey, NamedPropKind, ReadMode, RecipientType, decompress_rtf,
    extract_html_from_rtf, remap_lazy_message_props, remap_message_props,
};
pub use mbox::{format_mbox_entry, split_mbox_bytes};
#[cfg(feature = "std")]
pub use mbox::{mbox_to_pst, pst_to_mbox};

pub mod prelude {
    #[cfg(feature = "std")]
    pub use super::fs_io;
    pub use super::{
        ArchiveJob, ArchiveProgress, ArchiveStats, AttachmentDataRef, AttachmentStreamRef,
        CheckFinding, CheckOptions, CheckReport, CheckSeverity, CompactJob, CryptMethod,
        EmlChecker, FolderInfo, MailChecker, MailError, MailFilter, MailResult, MapiAppointment,
        MapiAttachment, MapiContact, MapiMessage, MapiMessageLazy, MapiRecipient, MapiStore,
        MapiStoreMut, MapiTask, MergeJob, MessageSummary, NameIdMap, NamedPropGuid, NamedPropKey,
        NamedPropKind, PstBlockRimRead, PstChecker, PstError, PstFilter, PstResult, ReadMode,
        RecipientType, SplitJob, SplitPartStats, SplitStats, SplitStrategy, compact_pst,
        compact_pst_with_filter, compact_pst_with_progress, decompress_rtf, deduplicate_pst,
        eml_to_pst, extract_html_from_rtf, format_mbox_entry, merge_psts, merge_psts_with_progress,
        message_dedup_key, ost_to_pst, ost_to_pst_with_progress, parse_eml, pst_to_eml,
        remap_lazy_message_props, remap_message_props, split_mbox_bytes, split_pst,
        split_pst_with_progress, write_eml,
    };
    #[cfg(feature = "std")]
    pub use super::{
        ExtractStats, MaildirChecker, MboxChecker, extract_attachments, maildir_to_pst,
        mbox_to_pst, pst_to_maildir, pst_to_mbox,
    };
    pub use rimio::prelude::*;
}
