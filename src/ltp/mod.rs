// SPDX-License-Identifier: MIT

//! Layer 2 (`[MS-PST]` LTP): Heap-on-Node (HN), B-Tree-on-Heap (BTH), Property Context (PC), Table Context (TC).

pub mod bth;
pub mod hn;
pub mod pc;
pub mod tc;

pub use hn::{CLIENT_SIG_BTH, CLIENT_SIG_PC, CLIENT_SIG_TC, HeapOnNode, HnBuilder, is_hid};
pub use pc::{
    PT_APPTIME, PT_BINARY, PT_BOOLEAN, PT_CLSID, PT_CURRENCY, PT_DOUBLE, PT_ERROR, PT_FLOAT, PT_I8,
    PT_LONG, PT_MV_BINARY, PT_MV_LONG, PT_MV_STRING8, PT_MV_UNICODE, PT_OBJECT, PT_SHORT,
    PT_STRING8, PT_SYSTIME, PT_UNICODE, PropertyContext, RawProp, decode_mv_string8, decode_mv_u32,
    decode_mv_unicode, decode_prop_string, encode_mv_u32, encode_mv_unicode, encode_utf16le,
};
pub use tc::{TableContext, TcColDesc, TcRow};
