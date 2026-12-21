// SPDX-License-Identifier: MIT

//! Layer 1 (`[MS-PST]` NDB): Header, AMap, Blocks, BBT/NBT B-Trees, and `NdbStore`.

pub mod amap;
pub mod block;
pub mod btree;
pub mod header;
pub mod store;

pub use amap::{AMAP_COVERAGE_BYTES, AMAP_PAGE_SIZE, AMAP_UNIT, AMapManager, AMapPage};
pub use block::{
    BlockTrailer, MAX_BLOCK_PAYLOAD, SiEntry, SlEntry, is_internal_bid, normalize_bid,
    pad_xblock_leaves,
};
pub use btree::{BbtEntry, NbtEntry, PTYPE_BBT, PTYPE_NBT};
pub use header::{Bref, FIRST_AMAP_OFFSET, HEADER_SIZE, PstFormat, PstHeader, PstRoot};
pub use store::{NdbReader, NdbStore};
