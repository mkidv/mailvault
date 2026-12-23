// SPDX-License-Identifier: MIT

//! Read-Write MAPI Store (`MapiStoreMut`) supporting creation from scratch and incremental append.
//!
//! Produces `[MS-PST]` v23 compliant Unicode PSTs with all mandatory Outlook Classic
//! system NIDs, folder tables, EntryIDs, counters, recipients, and attachments.

mod columns;
mod folders;
mod messages;

use alloc::string::String;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::crypt::CryptMethod;
use crate::error::{PstError, PstResult};
use crate::ltp::{PT_LONG, PropertyContext};
use crate::mapi::props::*;
use crate::ndb::NdbStore;
use rimio::RimIO;

static KEY_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generates a unique 16-byte MAPI key (`PR_RECORD_KEY` / `PR_SEARCH_KEY`) using SplitMix64.
pub fn generate_unique_key16(seed_str: &str) -> [u8; 16] {
    let mut s = KEY_COUNTER
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in seed_str.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    s ^= h;
    #[cfg(feature = "std")]
    {
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            s ^= d.as_nanos() as u64;
            s ^= (d.as_nanos() >> 64) as u64;
        }
        s ^= (std::process::id() as u64).rotate_left(17);
    }
    let next = |x: &mut u64| -> u64 {
        *x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let a = next(&mut s);
    let b = next(&mut s);
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&a.to_le_bytes());
    out[8..16].copy_from_slice(&b.to_le_bytes());
    out
}

/// Read-Write Unicode v23 PST MAPI Store supporting creation and incremental append.
pub struct MapiStoreMut<'a, IO: RimIO + ?Sized> {
    pub ndb: NdbStore<'a, IO>,
    pub record_key: [u8; 16],
    pub display_name: String,
    pub ipm_subtree_nid: u32,
    pub inbox_nid: Option<u32>,
    pub outbox_nid: u32,
    pub sent_items_nid: u32,
    pub wastebasket_nid: u32,
    pub finder_nid: u32,
}

impl<'a, IO: RimIO + ?Sized> MapiStoreMut<'a, IO> {
    /// Creates a brand-new, Outlook-Classic-ready Unicode v23 PST archive with a unique `PR_RECORD_KEY`.
    pub fn create(io: &'a mut IO, display_name: &str, crypt: CryptMethod) -> PstResult<Self> {
        let record_key = generate_unique_key16(display_name);
        Self::create_with_record_key(io, display_name, crypt, record_key)
    }

    /// Creates a brand-new Unicode v23 PST archive with an explicit 16-byte `PR_RECORD_KEY`.
    pub fn create_with_record_key(
        io: &'a mut IO,
        display_name: &str,
        crypt: CryptMethod,
        record_key: [u8; 16],
    ) -> PstResult<Self> {
        let ndb = NdbStore::create(io, crypt)?;
        let mut writer = Self {
            ndb,
            record_key,
            display_name: String::from(display_name),
            ipm_subtree_nid: 0,
            inbox_nid: None,
            outbox_nid: 0,
            sent_items_nid: 0,
            wastebasket_nid: 0,
            finder_nid: 0,
        };

        writer.init_empty_store()?;
        Ok(writer)
    }

    /// Opens an existing Unicode v23 PST for incremental append / modification.
    pub fn open_append(io: &'a mut IO) -> PstResult<Self> {
        let mut ndb = NdbStore::open_rw(io)?;
        let store_entry = *ndb
            .nbt
            .get(&NID_MESSAGE_STORE)
            .ok_or(PstError::NotFound("NID_MESSAGE_STORE"))?;
        let store_pc =
            PropertyContext::read_from_store(&mut ndb, store_entry.bid_data, store_entry.bid_sub)?;

        let display_name = store_pc
            .get_string(PR_DISPLAY_NAME)
            .unwrap_or_else(|| String::from("Personal Folders"));
        let mut record_key = [0u8; 16];
        if let Some(rk) = store_pc.get_binary(PR_RECORD_KEY) {
            let n = rk.len().min(16);
            record_key[..n].copy_from_slice(&rk[..n]);
        }
        let ipm_subtree_nid = store_pc
            .get_binary(PR_IPM_SUBTREE_ENTRYID)
            .and_then(entry_id_nid)
            .ok_or(PstError::NotFound("PR_IPM_SUBTREE_ENTRYID"))?;
        let wastebasket_nid = store_pc
            .get_binary(PR_IPM_WASTEBASKET_ENTRYID)
            .and_then(entry_id_nid)
            .unwrap_or(ipm_subtree_nid);
        let outbox_nid = store_pc
            .get_binary(PR_IPM_OUTBOX_ENTRYID)
            .and_then(entry_id_nid)
            .unwrap_or(ipm_subtree_nid);
        let sent_items_nid = store_pc
            .get_binary(PR_IPM_SENTMAIL_ENTRYID)
            .and_then(entry_id_nid)
            .unwrap_or(ipm_subtree_nid);
        let finder_nid = store_pc
            .get_binary(PR_FINDER_ENTRYID)
            .and_then(entry_id_nid)
            .unwrap_or(NID_ROOT_FOLDER);

        let mut writer = Self {
            ndb,
            record_key,
            display_name,
            ipm_subtree_nid,
            inbox_nid: None,
            outbox_nid,
            sent_items_nid,
            wastebasket_nid,
            finder_nid,
        };
        writer.inbox_nid = writer.find_subfolder(ipm_subtree_nid, "Inbox")?;
        Ok(writer)
    }

    /// Flushes all pending NDB blocks, B-Trees, AMap pages, and the Header.
    pub fn flush(&mut self) -> PstResult<()> {
        self.ndb.flush()
    }

    /// Reads the store's current `NID_NAME_TO_ID_MAP` (`0x0061`) Property Context.
    pub fn read_name_to_id_map(&mut self) -> PstResult<PropertyContext> {
        let entry = *self
            .ndb
            .nbt
            .get(&NID_NAME_TO_ID_MAP)
            .ok_or(PstError::NotFound("NID_NAME_TO_ID_MAP (0x0061)"))?;
        PropertyContext::read_from_store(&mut self.ndb, entry.bid_data, entry.bid_sub)
    }

    /// Replaces the store's `NID_NAME_TO_ID_MAP` (`0x0061`) with a Named Property map
    /// copied or merged from source `.ost`/`.pst` stores.
    pub fn set_name_to_id_map(&mut self, pc: &PropertyContext) -> PstResult<()> {
        self.write_pc_node(NID_NAME_TO_ID_MAP, 0, pc)
    }

    /// Resets `PR_PST_PASSWORD` (`0x67FF`) to `0` (removes Outlook's PST password CRC lock).
    pub fn clear_password(&mut self) -> PstResult<()> {
        let store_entry = *self
            .ndb
            .nbt
            .get(&NID_MESSAGE_STORE)
            .ok_or(PstError::NotFound("NID_MESSAGE_STORE"))?;
        let mut pc = PropertyContext::read_from_store(
            &mut self.ndb,
            store_entry.bid_data,
            store_entry.bid_sub,
        )?;
        pc.set(PR_PST_PASSWORD, PT_LONG, 0u32.to_le_bytes().to_vec());
        self.write_pc_node(NID_MESSAGE_STORE, 0, &pc)
    }
}
