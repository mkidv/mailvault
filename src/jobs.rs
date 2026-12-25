// SPDX-License-Identifier: MIT

//! Fluent builder API (`ArchiveJob`, `MergeJob`, `SplitJob`, `CompactJob`) and attachment extraction.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::AtomicBool;

use crate::archive::split::split_pst_with_control;
use crate::archive::stream::{merge_psts_with_control, ost_to_pst_with_control};
use crate::archive::{ArchiveProgress, ArchiveStats, SplitStats, SplitStrategy};
use crate::crypt::CryptMethod;
use crate::error::MailResult;
use crate::filter::MailFilter;
use rimio::{RimIO, RimRead};

/// Fluent builder for archiving messages from a `.pst` / `.ost` source into a `.pst` destination.
pub struct ArchiveJob<'a, R: RimRead + ?Sized, IO: RimIO + ?Sized> {
    src: &'a mut R,
    dst: &'a mut IO,
    filter: MailFilter,
    append: bool,
    display_name: String,
    crypt: CryptMethod,
    cancel: Option<&'a AtomicBool>,
}

impl<'a, R: RimRead + ?Sized, IO: RimIO + ?Sized> ArchiveJob<'a, R, IO> {
    pub fn new(src: &'a mut R, dst: &'a mut IO) -> Self {
        Self {
            src,
            dst,
            filter: MailFilter::new(),
            append: false,
            display_name: String::from("MailVault Archive"),
            crypt: CryptMethod::Permute,
            cancel: None,
        }
    }

    pub fn filter(mut self, filter: MailFilter) -> Self {
        self.filter = filter;
        self
    }

    pub fn append(mut self, append: bool) -> Self {
        self.append = append;
        self
    }

    pub fn display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = name.into();
        self
    }

    pub fn crypt(mut self, crypt: CryptMethod) -> Self {
        self.crypt = crypt;
        self
    }

    /// Attaches a cooperative cancellation flag; setting it to `true` aborts with [`crate::MailError::Cancelled`].
    pub fn cancel_flag(mut self, flag: &'a AtomicBool) -> Self {
        self.cancel = Some(flag);
        self
    }

    pub fn run(self) -> MailResult<ArchiveStats> {
        self.run_with_progress(|_| {})
    }

    pub fn run_with_progress<F: FnMut(&ArchiveProgress<'_>)>(
        self,
        on_progress: F,
    ) -> MailResult<ArchiveStats> {
        ost_to_pst_with_control(
            self.src,
            self.dst,
            &self.filter,
            self.append,
            &self.display_name,
            self.crypt,
            self.cancel,
            on_progress,
        )
    }
}

/// Fluent builder for merging multiple `.pst` / `.ost` archives into a single `.pst`.
pub struct MergeJob<'a, IO: RimIO + ?Sized> {
    sources: Vec<&'a mut dyn RimRead>,
    dst: &'a mut IO,
    filter: MailFilter,
    append: bool,
    display_name: String,
    crypt: CryptMethod,
    cancel: Option<&'a AtomicBool>,
}

impl<'a, IO: RimIO + ?Sized> MergeJob<'a, IO> {
    pub fn new(dst: &'a mut IO) -> Self {
        Self {
            sources: Vec::new(),
            dst,
            filter: MailFilter::new(),
            append: false,
            display_name: String::from("Merged Archive"),
            crypt: CryptMethod::Permute,
            cancel: None,
        }
    }

    pub fn add_source(mut self, src: &'a mut dyn RimRead) -> Self {
        self.sources.push(src);
        self
    }

    pub fn filter(mut self, filter: MailFilter) -> Self {
        self.filter = filter;
        self
    }

    pub fn append(mut self, append: bool) -> Self {
        self.append = append;
        self
    }

    pub fn display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = name.into();
        self
    }

    pub fn crypt(mut self, crypt: CryptMethod) -> Self {
        self.crypt = crypt;
        self
    }

    /// Attaches a cooperative cancellation flag; setting it to `true` aborts with [`crate::MailError::Cancelled`].
    pub fn cancel_flag(mut self, flag: &'a AtomicBool) -> Self {
        self.cancel = Some(flag);
        self
    }

    pub fn run(self) -> MailResult<ArchiveStats> {
        self.run_with_progress(|_| {})
    }

    pub fn run_with_progress<F: FnMut(&ArchiveProgress<'_>)>(
        mut self,
        on_progress: F,
    ) -> MailResult<ArchiveStats> {
        merge_psts_with_control(
            &mut self.sources,
            self.dst,
            &self.filter,
            self.append,
            &self.display_name,
            self.crypt,
            self.cancel,
            on_progress,
        )
    }
}

/// Fluent builder for splitting a `.pst` / `.ost` archive into multiple `.pst` parts.
pub struct SplitJob<'a, R: RimRead + ?Sized> {
    src: &'a mut R,
    strategy: SplitStrategy,
    filter: MailFilter,
    display_name: String,
    crypt: CryptMethod,
    overwrite: bool,
    cancel: Option<&'a AtomicBool>,
}

impl<'a, R: RimRead + ?Sized> SplitJob<'a, R> {
    pub fn new(src: &'a mut R, strategy: SplitStrategy) -> Self {
        Self {
            src,
            strategy,
            filter: MailFilter::new(),
            display_name: String::from("Split Archive"),
            crypt: CryptMethod::Permute,
            overwrite: false,
            cancel: None,
        }
    }

    pub fn filter(mut self, filter: MailFilter) -> Self {
        self.filter = filter;
        self
    }

    pub fn display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = name.into();
        self
    }

    pub fn crypt(mut self, crypt: CryptMethod) -> Self {
        self.crypt = crypt;
        self
    }

    /// Allow overwriting existing part files in [`Self::run_to_dir`] (default: `false`).
    pub fn overwrite(mut self, enabled: bool) -> Self {
        self.overwrite = enabled;
        self
    }

    /// Attaches a cooperative cancellation flag; setting it to `true` aborts with [`crate::MailError::Cancelled`].
    pub fn cancel_flag(mut self, flag: &'a AtomicBool) -> Self {
        self.cancel = Some(flag);
        self
    }

    pub fn run_with_factory<IO: RimIO, M: FnMut(&str) -> MailResult<IO>>(
        self,
        make_part_io: M,
    ) -> MailResult<SplitStats> {
        split_pst_with_control(
            self.src,
            self.strategy,
            &self.filter,
            &self.display_name,
            self.crypt,
            self.cancel,
            make_part_io,
            |_| {},
        )
    }

    #[cfg(feature = "std")]
    pub fn run_to_dir(
        self,
        out_dir: impl AsRef<std::path::Path>,
        prefix: &str,
    ) -> MailResult<SplitStats> {
        let dir = out_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)?;
        let clean_pfx = prefix.trim().trim_end_matches('_');
        let pfx = if clean_pfx.is_empty() {
            String::new()
        } else {
            crate::io_ext::fs_io::sanitize_path_segment(clean_pfx)
        };
        let overwrite = self.overwrite;
        let mut staged_parts: Vec<crate::io_ext::fs_io::StagedFile> = Vec::new();
        let stats = self.run_with_factory(|label| {
            let clean_label = crate::io_ext::fs_io::sanitize_path_segment(label);
            let file_name = if pfx.is_empty() {
                alloc::format!("{clean_label}.pst")
            } else {
                alloc::format!("{pfx}_{clean_label}.pst")
            };
            let (staged, io) =
                crate::io_ext::fs_io::StagedFile::create(dir.join(file_name), overwrite)?;
            staged_parts.push(staged);
            Ok(io)
        })?;
        for staged in staged_parts {
            staged.commit()?;
        }
        Ok(stats)
    }
}

/// Fluent builder for compacting / deduplicating a `.pst` / `.ost` into a fresh `.pst`.
pub struct CompactJob<'a, R: RimRead + ?Sized, IO: RimIO + ?Sized> {
    src: &'a mut R,
    dst: &'a mut IO,
    filter: MailFilter,
    crypt: CryptMethod,
    cancel: Option<&'a AtomicBool>,
}

impl<'a, R: RimRead + ?Sized, IO: RimIO + ?Sized> CompactJob<'a, R, IO> {
    pub fn new(src: &'a mut R, dst: &'a mut IO) -> Self {
        Self {
            src,
            dst,
            filter: MailFilter::new(),
            crypt: CryptMethod::Permute,
            cancel: None,
        }
    }

    pub fn filter(mut self, filter: MailFilter) -> Self {
        self.filter = filter;
        self
    }

    pub fn deduplicate(mut self, enabled: bool) -> Self {
        self.filter = self.filter.deduplicate(enabled);
        self
    }

    pub fn skip_corrupted(mut self, enabled: bool) -> Self {
        self.filter = self.filter.skip_corrupted(enabled);
        self
    }

    pub fn crypt(mut self, crypt: CryptMethod) -> Self {
        self.crypt = crypt;
        self
    }

    /// Attaches a cooperative cancellation flag; setting it to `true` aborts with [`crate::MailError::Cancelled`].
    pub fn cancel_flag(mut self, flag: &'a AtomicBool) -> Self {
        self.cancel = Some(flag);
        self
    }

    pub fn run(self) -> MailResult<ArchiveStats> {
        self.run_with_progress(|_| {})
    }

    pub fn run_with_progress<F: FnMut(&ArchiveProgress<'_>)>(
        self,
        on_progress: F,
    ) -> MailResult<ArchiveStats> {
        let display_name = {
            let reader = crate::mapi::MapiStore::open(&mut *self.src)?;
            reader.display_name.clone()
        };
        ost_to_pst_with_control(
            self.src,
            self.dst,
            &self.filter,
            false,
            &display_name,
            self.crypt,
            self.cancel,
            on_progress,
        )
    }
}

/// Statistics returned by [`extract_attachments`].
#[cfg(feature = "std")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractStats {
    pub messages_scanned: usize,
    pub attachments_extracted: usize,
    pub bytes_written: u64,
    pub messages_failed: usize,
}

/// Extracts all matching attachments from a `.pst`/`.ost` into `out_dir` (preserving folder hierarchy).
#[cfg(feature = "std")]
pub fn extract_attachments<R: RimRead + ?Sized>(
    src_io: &mut R,
    out_dir: impl AsRef<std::path::Path>,
    filter: &MailFilter,
) -> MailResult<ExtractStats> {
    use crate::mapi::MapiStore;
    use std::fs;
    use std::path::PathBuf;

    let base = out_dir.as_ref();
    fs::create_dir_all(base)?;
    let mut reader = MapiStore::open(src_io)?;
    reader.set_read_mode(filter.read_mode);
    let mut stats = ExtractStats::default();
    let mut folders: Vec<(String, u32)> = Vec::new();
    let root_nid = reader.ipm_subtree_nid;
    if !reader.list_message_nids(root_nid)?.is_empty() {
        folders.push((String::from("Root"), root_nid));
    }
    for (p, fi) in reader.walk_folders()? {
        folders.push((p, fi.nid));
    }

    for (folder_path, folder_nid) in folders {
        if folder_path != "Root" && !filter.matches_folder(&folder_path) {
            continue;
        }
        let nids = match reader.list_message_nids(folder_nid) {
            Ok(n) => n,
            Err(_) if filter.skip_corrupted => {
                stats.messages_failed += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        for mid in nids {
            let summary = match reader.read_message_summary(mid) {
                Ok(s) => s,
                Err(_) if filter.skip_corrupted => {
                    stats.messages_failed += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if !summary.has_attachments || !filter.matches_summary(&summary) {
                continue;
            }
            let attachments = match reader.list_message_attachments(mid) {
                Ok(atts) => atts,
                Err(_) if filter.skip_corrupted => {
                    stats.messages_failed += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            stats.messages_scanned += 1;
            if attachments.is_empty() {
                continue;
            }
            let mut folder_dir = PathBuf::from(base);
            for seg in folder_path.split('/') {
                if !seg.is_empty() {
                    folder_dir.push(crate::io_ext::fs_io::sanitize_path_segment(seg));
                }
            }
            fs::create_dir_all(&folder_dir)?;

            let mut chunk_buf = alloc::vec![0u8; 64 * 1024];
            for (idx, att) in attachments.into_iter().enumerate() {
                let safe_name = crate::io_ext::fs_io::sanitize_path_segment(&att.filename);
                let fname = alloc::format!("{mid:08x}_{idx}_{safe_name}");
                let dest = folder_dir.join(fname);
                if !dest.starts_with(base) {
                    return Err(crate::error::MailError::InvalidOperation(
                        "extracted attachment path escapes output directory",
                    ));
                }

                match att.data {
                    crate::mapi::AttachmentDataRef::StreamBid(bid) => {
                        let mut stream = reader.open_attachment_stream(bid)?;
                        let total = stream.total_size()?;
                        if total == 0 {
                            continue;
                        }
                        let mut out = std::io::BufWriter::new(fs::File::create(&dest)?);
                        let mut off = 0u64;
                        while off < total {
                            let n = ((total - off) as usize).min(chunk_buf.len());
                            stream.read_at(off, &mut chunk_buf[..n])?;
                            std::io::Write::write_all(&mut out, &chunk_buf[..n])?;
                            off += n as u64;
                        }
                        std::io::Write::flush(&mut out)?;
                        stats.attachments_extracted += 1;
                        stats.bytes_written += total;
                    }
                    crate::mapi::AttachmentDataRef::Inline(data) => {
                        if data.is_empty() {
                            continue;
                        }
                        fs::write(&dest, &data)?;
                        stats.attachments_extracted += 1;
                        stats.bytes_written += data.len() as u64;
                    }
                    crate::mapi::AttachmentDataRef::Embedded(emb) => {
                        let data = crate::eml::write_eml(&emb);
                        if data.is_empty() {
                            continue;
                        }
                        fs::write(&dest, &data)?;
                        stats.attachments_extracted += 1;
                        stats.bytes_written += data.len() as u64;
                    }
                }
            }
        }
    }

    Ok(stats)
}
