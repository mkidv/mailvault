// SPDX-License-Identifier: MIT

//! Ergonomic file helpers (`std`) and streaming `RimRead` adapter over NDB data trees.

use alloc::vec::Vec;
use rimio::{RimIOError, RimIOResult, RimRead};

use crate::crypt::CryptMethod;
use crate::ndb::block::read_raw_block;
use crate::ndb::header::PstFormat;

/// A single leaf data block descriptor inside an NDB `XBLOCK`/`XXBLOCK` tree.
#[derive(Debug, Clone, Copy)]
struct LeafBlock {
    ib: u64,
    cb: u16,
    bid: u64,
    logical_start: u64,
    logical_len: usize,
}

/// Zero-copy / O(1)-RAM streaming [`RimRead`] over any NDB block tree (e.g. a 50 MiB PST attachment).
///
/// Only caches a single decoded leaf block (`8176` B in v23 / up to `65512` B in OST v36) in memory.
pub struct PstBlockRimRead<'a, R: RimRead + ?Sized> {
    io: &'a mut R,
    crypt: CryptMethod,
    format: PstFormat,
    leaves: Vec<LeafBlock>,
    total_len: u64,
    cached_idx: Option<usize>,
    cached_data: Vec<u8>,
}

impl<'a, R: RimRead + ?Sized> PstBlockRimRead<'a, R> {
    pub(crate) fn from_parts(
        io: &'a mut R,
        crypt: CryptMethod,
        format: PstFormat,
        leaves: Vec<(u64, u16, u64, u64, usize)>,
        total_len: u64,
    ) -> Self {
        Self {
            io,
            crypt,
            format,
            leaves: leaves
                .into_iter()
                .map(|(ib, cb, bid, logical_start, logical_len)| LeafBlock {
                    ib,
                    cb,
                    bid,
                    logical_start,
                    logical_len,
                })
                .collect(),
            total_len,
            cached_idx: None,
            cached_data: Vec::new(),
        }
    }
}

impl<R: RimRead + ?Sized> RimRead for PstBlockRimRead<'_, R> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> RimIOResult {
        if offset.saturating_add(buf.len() as u64) > self.total_len {
            return Err(RimIOError::OutOfBounds);
        }
        let mut pos = 0usize;
        let mut cur_off = offset;
        while pos < buf.len() {
            // Binary search for leaf containing cur_off
            let idx = self
                .leaves
                .partition_point(|l| l.logical_start + l.logical_len as u64 <= cur_off);
            let leaf = *self.leaves.get(idx).ok_or(RimIOError::OutOfBounds)?;
            if self.cached_idx != Some(idx) {
                let decoded =
                    read_raw_block(self.io, leaf.ib, leaf.cb, leaf.bid, self.crypt, self.format)
                        .map_err(|_| RimIOError::Other("failed to decode PST leaf block"))?;
                self.cached_data = decoded;
                self.cached_idx = Some(idx);
            }
            let in_leaf = (cur_off - leaf.logical_start) as usize;
            let avail = self.cached_data.len().saturating_sub(in_leaf);
            if avail == 0 {
                return Err(RimIOError::OutOfBounds);
            }
            let to_copy = (buf.len() - pos).min(avail);
            buf[pos..pos + to_copy].copy_from_slice(&self.cached_data[in_leaf..in_leaf + to_copy]);
            pos += to_copy;
            cur_off += to_copy as u64;
        }
        Ok(())
    }

    fn total_size(&mut self) -> RimIOResult<u64> {
        Ok(self.total_len)
    }
}

/// Convenience file-opening helpers when `std` feature is enabled.
#[cfg(feature = "std")]
pub mod fs_io {
    use std::fs::OpenOptions;
    use std::path::Path;

    use crate::error::MailResult;
    use rimio::{FileRimIO, ReadOnlyFileRimIO};

    /// Opens an existing `.pst` / `.ost` / `.mbox` file read-only via `ReadOnlyFileRimIO`.
    pub fn open_readonly(path: impl AsRef<Path>) -> MailResult<ReadOnlyFileRimIO> {
        Ok(ReadOnlyFileRimIO::open(path)?)
    }

    /// Creates (or truncates) a `.pst` / `.mbox` file for read-write via `FileRimIO`.
    pub fn create_rw(path: impl AsRef<Path>) -> MailResult<FileRimIO> {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        Ok(FileRimIO::new(f))
    }

    /// Opens an existing `.pst` file for read-write (incremental append / edit) via `FileRimIO`.
    pub fn open_rw(path: impl AsRef<Path>) -> MailResult<FileRimIO> {
        let f = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(FileRimIO::new(f))
    }
}
