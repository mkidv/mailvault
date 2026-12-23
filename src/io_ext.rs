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
    use std::fs::{self, OpenOptions};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::error::{MailError, MailResult};
    use rimio::{FileRimIO, ReadOnlyFileRimIO};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Sanitizes a single path segment (folder or attachment filename) against path traversal
    /// (`.`, `..`), control characters, illegal filesystem characters, and Windows reserved device names.
    pub fn sanitize_path_segment(raw: &str) -> String {
        let mut s: String = raw
            .chars()
            .map(|c| {
                if c.is_control()
                    || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        while s.ends_with(['.', ' ']) {
            s.pop();
        }
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
            return String::from("_");
        }
        let stem = trimmed
            .split('.')
            .next()
            .unwrap_or(trimmed)
            .to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return format!("_{trimmed}");
        }
        trimmed.to_string()
    }

    /// Returns `true` if `a` and `b` refer to the same file path (canonicalized when possible).
    pub fn is_same_file(a: &Path, b: &Path) -> bool {
        if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
            return ca == cb;
        }
        let norm = |p: &Path| -> PathBuf {
            if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
                let pdir = if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                };
                if let Ok(cp) = fs::canonicalize(pdir) {
                    return cp.join(name);
                }
            }
            p.to_path_buf()
        };
        norm(a) == norm(b)
    }

    /// Ensures `dst` does not point to any source file and refuses overwriting an existing file
    /// unless `overwrite` is `true`.
    pub fn ensure_safe_output(sources: &[&Path], dst: &Path, overwrite: bool) -> MailResult<()> {
        for src in sources {
            if is_same_file(src, dst) {
                return Err(MailError::InvalidOperation(
                    "destination path cannot be the same file as a source",
                ));
            }
        }
        if dst.exists() && !overwrite {
            return Err(MailError::InvalidOperation(
                "destination file already exists (pass --overwrite to replace it)",
            ));
        }
        Ok(())
    }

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

    /// Creates a brand-new `.pst` / `.mbox` file for read-write, failing if it already exists.
    pub fn create_new_rw(path: impl AsRef<Path>) -> MailResult<FileRimIO> {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        Ok(FileRimIO::new(f))
    }

    /// Opens an existing `.pst` file for read-write (incremental append / edit) via `FileRimIO`.
    pub fn open_rw(path: impl AsRef<Path>) -> MailResult<FileRimIO> {
        let f = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(FileRimIO::new(f))
    }

    /// Writes output into an adjacent temporary file and atomically renames it into place on [`Self::commit`].
    ///
    /// If dropped without committing, the temporary file is automatically removed so the
    /// destination is never left half-written.
    pub struct StagedFile {
        tmp_path: PathBuf,
        dst_path: PathBuf,
        overwrite: bool,
        committed: bool,
    }

    impl StagedFile {
        /// Creates a unique temporary sibling file (using `create_new` so it never clobbers an
        /// existing file) for `dst` and returns `(StagedFile, FileRimIO)`.
        pub fn create(dst: impl AsRef<Path>, overwrite: bool) -> MailResult<(Self, FileRimIO)> {
            let dst_path = dst.as_ref().to_path_buf();
            if dst_path.exists() && !overwrite {
                return Err(MailError::InvalidOperation(
                    "destination file already exists (pass --overwrite to replace it)",
                ));
            }
            if let Some(parent) = dst_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            let pid = std::process::id();
            let base_name = dst_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("mailvault");

            let (tmp_path, io) = loop {
                let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let tmp_name = format!(".{base_name}.mailvault.tmp.{pid}.{seq}");
                let candidate = dst_path.with_file_name(tmp_name);
                match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&candidate)
                {
                    Ok(f) => break (candidate, FileRimIO::new(f)),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e.into()),
                }
            };

            Ok((
                Self {
                    tmp_path,
                    dst_path,
                    overwrite,
                    committed: false,
                },
                io,
            ))
        }

        /// Path of the temporary staging file.
        pub fn tmp_path(&self) -> &Path {
            &self.tmp_path
        }

        /// Atomically moves the staged file into its final destination without a delete-before-rename
        /// data-loss window.
        ///
        /// Call this only *after* dropping the associated `FileRimIO` handle.
        pub fn commit(mut self) -> MailResult<()> {
            if self.dst_path.exists() && !self.overwrite {
                return Err(MailError::InvalidOperation(
                    "destination file already exists (pass --overwrite to replace it)",
                ));
            }

            // Try direct atomic rename first (replaces destination atomically on Unix; succeeds on
            // Windows when destination does not exist).
            match fs::rename(&self.tmp_path, &self.dst_path) {
                Ok(()) => {
                    self.committed = true;
                    return Ok(());
                }
                Err(_) if self.overwrite && self.dst_path.exists() => {}
                Err(e) => return Err(e.into()),
            }

            // Fallback (e.g. Windows overwrite): park the existing destination under a unique
            // sibling backup name, rename staged file into place, and restore the backup on error.
            let pid = std::process::id();
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let base_name = self
                .dst_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("mailvault");
            let bak_path = self
                .dst_path
                .with_file_name(format!(".{base_name}.mailvault.bak.{pid}.{seq}"));

            fs::rename(&self.dst_path, &bak_path)?;
            match fs::rename(&self.tmp_path, &self.dst_path) {
                Ok(()) => {
                    self.committed = true;
                    let _ = fs::remove_file(&bak_path);
                    Ok(())
                }
                Err(e) => {
                    let _ = fs::rename(&bak_path, &self.dst_path);
                    Err(e.into())
                }
            }
        }
    }

    impl Drop for StagedFile {
        fn drop(&mut self) {
            if !self.committed {
                let _ = fs::remove_file(&self.tmp_path);
            }
        }
    }
}
