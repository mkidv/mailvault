# Changelog

All notable changes to `mailvault` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-21

### Added
- **Outlook `.pst` Unicode v23 engine (read + write + incremental append)**:
  - Full NDB layer (`PstHeader`, `AMap`/`PMap`/`FMap`/`FPMap` beyond 4 GiB, CoW `BBT`/`NBT`, `XBLOCK`/`XXBLOCK`/`SLBLOCK`/`SIBLOCK`, block GC, unique `PR_RECORD_KEY`).
  - Full LTP layer (`HeapOnNode`, `BTH`, `PropertyContext`, `TableContext` with `PT_MV_*` multi-valued properties and strict `XBLOCK` leaf padding).
  - Full MAPI layer (`MapiStore`, `MapiStoreMut`, LZFu `PR_RTF_COMPRESSED` decompression + `\fromhtml1` HTML extraction, embedded messages, Named Properties `0x0061`, `MapiContact`, `MapiAppointment`, `MapiTask`, `has_password`/`clear_password`).
- **Outlook `.ost` 2013–365 v36 engine (read-only)**:
  - `"SO"` client magic, 4 KiB pages (24-byte trailers), 512-byte aligned 64 KiB blocks with transparent zlib decompression (`miniz_oxide`), and 14-bit HID addressing.
- **Multi-format mail support**:
  - RFC 5322 `.eml` / MIME parser & serializer (multipart, RFC 2047, RFC 2231 `filename*=`, Base64, Quoted-Printable, UTF-8 & Windows-1252, `message/rfc822`).
  - Streaming RFC 4155 `.mbox` reader & writer (`pst_to_mbox`, `mbox_to_pst`, `format_mbox_entry`, `split_mbox_bytes`).
  - `Maildir` (`cur/`/`new/`/`tmp/`) exporter & importer (`pst_to_maildir`, `maildir_to_pst`).
- **O(1)-RAM streaming operations & fluent builders**:
  - `ArchiveJob`, `MergeJob`, `SplitJob` (`BySize`, `ByYear`, `ByFolder`, `ByMessageCount`), `CompactJob`, `deduplicate_pst`, `extract_attachments`.
  - `PstBlockRimRead` (`RimRead` adapter over NDB block trees) and `NdbStore::write_data_tree_from_reader`.
  - `MailFilter` with fast PC-only pre-filtering (`MessageSummary`), cross-run deduplication, and resilient `skip_corrupted` mode (`ArchiveStats::messages_failed`).
- **Integrity checkers**:
  - `PstChecker` (header, maps, BBT/NBT, block CRCs/signatures, `XBLOCK` strides, message trees), `check_mbox`, and `check_maildir` returning a unified `CheckReport`.
- **CLI binary (`mailvault`)**:
  - `inspect`, `check`, `archive`, `merge`, `split`, `compact`, `convert`, `extract`, and `unlock`.
- **`no_std + alloc` core** powered by `rimio` (compatible with `OverlayRimIO` dry-run and `SparseRimIO`).
