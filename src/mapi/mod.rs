// SPDX-License-Identifier: MIT

//! Layer 3 (`[MS-PST]` Messaging Layer): MAPI Store, Folders, Messages, Recipients, Attachments.

pub mod items;
pub mod nameid;
pub mod props;
pub mod reader;
pub mod rtf;
pub mod types;
pub mod writer;

pub use items::{MapiAppointment, MapiContact, MapiTask};
pub use nameid::{
    NameIdMap, NamedPropGuid, NamedPropKey, NamedPropKind, remap_lazy_message_props,
    remap_message_props,
};
pub use reader::{AttachmentDataRef, AttachmentStreamRef, MapiMessageLazy, MapiStore, ReadMode};
pub use rtf::{decompress_rtf, extract_html_from_rtf};
pub use types::{FolderInfo, MapiAttachment, MapiMessage, MapiRecipient, RecipientType};
pub use writer::MapiStoreMut;
