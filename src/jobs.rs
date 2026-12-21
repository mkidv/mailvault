// SPDX-License-Identifier: MIT

//! Fluent builder API (`ArchiveJob`, `MergeJob`, `SplitJob`, `CompactJob`) and attachment extraction.

use alloc::string::String;
use alloc::vec::Vec;

use crate::archive::{
    ArchiveProgress, ArchiveStats, SplitStats, SplitStrategy, compact_pst_with_progress,
    merge_psts_with_progress, ost_to_pst_with_progress, split_pst_with_progress,
};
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

    pub fn run(self) -> MailResult<ArchiveStats> {
        ost_to_pst_with_progress(
            self.src,
            self.dst,
            &self.filter,
            self.append,
            &self.display_name,
            self.crypt,
            |_| {},
        )
    }

    pub fn run_with_progress<F: FnMut(&ArchiveProgress<'_>)>(
        self,
        on_progress: F,
    ) -> MailResult<ArchiveStats> {
        ost_to_pst_with_progress(
            self.src,
            self.dst,
            &self.filter,
            self.append,
            &self.display_name,
            self.crypt,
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

    pub fn run(mut self) -> MailResult<ArchiveStats> {
        merge_psts_with_progress(
            &mut self.sources,
            self.dst,
            &self.filter,
            self.append,
            &self.display_name,
            self.crypt,
            |_| {},
        )
    }

    pub fn run_with_progress<F: FnMut(&ArchiveProgress<'_>)>(
        mut self,
        on_progress: F,
    ) -> MailResult<ArchiveStats> {
        merge_psts_with_progress(
            &mut self.sources,
            self.dst,
            &self.filter,
            self.append,
            &self.display_name,
            self.crypt,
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
}

impl<'a, R: RimRead + ?Sized> SplitJob<'a, R> {
    pub fn new(src: &'a mut R, strategy: SplitStrategy) -> Self {
        Self {
            src,
            strategy,
            filter: MailFilter::new(),
            display_name: String::from("Split Archive"),
            crypt: CryptMethod::Permute,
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

    pub fn run_with_factory<IO: RimIO, M: FnMut(&str) -> MailResult<IO>>(
        self,
        make_part_io: M,
    ) -> MailResult<SplitStats> {
        split_pst_with_progress(
            self.src,
            self.strategy,
            &self.filter,
            &self.display_name,
            self.crypt,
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
        let pfx = String::from(prefix);
        self.run_with_factory(move |label| {
            let file_name = alloc::format!("{pfx}_{label}.pst");
            crate::io_ext::fs_io::create_rw(dir.join(file_name))
        })
    }
}

/// Fluent builder for compacting / deduplicating a `.pst` / `.ost` into a fresh `.pst`.
pub struct CompactJob<'a, R: RimRead + ?Sized, IO: RimIO + ?Sized> {
    src: &'a mut R,
    dst: &'a mut IO,
    filter: MailFilter,
    crypt: CryptMethod,
}

impl<'a, R: RimRead + ?Sized, IO: RimIO + ?Sized> CompactJob<'a, R, IO> {
    pub fn new(src: &'a mut R, dst: &'a mut IO) -> Self {
        Self {
            src,
            dst,
            filter: MailFilter::new(),
            crypt: CryptMethod::Permute,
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

    pub fn run(self) -> MailResult<ArchiveStats> {
        compact_pst_with_progress(self.src, self.dst, &self.filter, self.crypt, |_| {})
    }

    pub fn run_with_progress<F: FnMut(&ArchiveProgress<'_>)>(
        self,
        on_progress: F,
    ) -> MailResult<ArchiveStats> {
        compact_pst_with_progress(self.src, self.dst, &self.filter, self.crypt, on_progress)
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
    let mut stats = ExtractStats::default();

    for (folder_path, folder_info) in reader.walk_folders()? {
        if !filter.matches_folder(&folder_path) {
            continue;
        }
        let nids = match reader.list_message_nids(folder_info.nid) {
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
            let msg = match reader.read_message(mid) {
                Ok(m) => m,
                Err(_) if filter.skip_corrupted => {
                    stats.messages_failed += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            stats.messages_scanned += 1;
            if msg.attachments.is_empty() {
                continue;
            }
            let mut folder_dir = PathBuf::from(base);
            for seg in folder_path.split('/') {
                let clean: String = seg
                    .chars()
                    .map(|c| {
                        if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                            '_'
                        } else {
                            c
                        }
                    })
                    .collect();
                if !clean.is_empty() {
                    folder_dir.push(clean);
                }
            }
            fs::create_dir_all(&folder_dir)?;

            for (idx, att) in msg.attachments.iter().enumerate() {
                let data = if let Some(emb) = &att.embedded_message {
                    crate::eml::write_eml(emb)
                } else {
                    att.data.clone()
                };
                if data.is_empty() {
                    continue;
                }
                let safe_name: String = att
                    .filename
                    .chars()
                    .map(|c| {
                        if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                            '_'
                        } else {
                            c
                        }
                    })
                    .collect();
                let fname = alloc::format!("{mid:08x}_{idx}_{safe_name}");
                let dest = folder_dir.join(fname);
                fs::write(&dest, &data)?;
                stats.attachments_extracted += 1;
                stats.bytes_written += data.len() as u64;
            }
        }
    }

    Ok(stats)
}
