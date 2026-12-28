# Changelog

All notable changes to **MailVault** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.8.2] - 2026-12-28

### Changed
- **Updated `rimio` to `0.11.0`**:
  - Upgraded `rimio` dependency (and dev-dependency) from `0.10.1` to `0.11.0`.
  - Preserved structured OS I/O errors (`RimIOError::StdIo { kind, raw_os_error }`) in `From<std::io::Error> for MailError`, switched `MailError::Io` display formatting to `RimIOError`'s human-readable `Display`, and implemented `std::error::Error::source` for `MailError::Io`.

## [0.8.1] - 2026-12-25

### Fixed
- **Parser Hardening & Anti-Panic / Anti-OOM Guards**:
  - `decompress_rtf`: fixed slice panic when `comp_size < 12` (`payload_end < 16`), avoided integer overflow on `comp_size + 4`, and capped LZFu expansion at 64 MiB.
  - `ndb::btree`: validated `c_ent * cb_ent <= entry_area_len` in `read_btpage` before indexing page slices.
  - `ndb::store`: capped `XBLOCK` `Vec::with_capacity` pre-allocation at 1 MiB to prevent OOM on corrupted `lcbTotal` values.
  - `ndb::block`: bounded OST v36 zlib decompression via `decompress_to_vec_zlib_with_limit` (1 MiB per block).
  - `ltp::bth`: enforced `MAX_BTH_LEVELS = 16` and `MAX_BTH_VISITED_NODES = 65_536` against cyclic HID DoS.
  - `ltp::pc`: used checked multiplication/addition in `decode_mv_unicode` / `decode_mv_string8`.
  - `ltp::tc`: rejected malformed `row_size < 4` preventing out-of-bounds `dwRowID` reads.

### Changed
- **Zero-Copy Table Context Row Slicing (`ltp::tc`)**: Eliminated per-row `Vec<u8>` heap allocations when parsing large folder Contents Tables (`row_slices: Vec<&[u8]>`).
- **CI & Robustness Tests**: Added `wasm32-unknown-unknown` (`no_std + alloc`) target verification in `ci.yml` and fuzz/truncation/bit-flip regression tests in `tests/integration.rs`.

## [0.8.0] - 2026-12-25

### Added
- **Outlook `.pst` ANSI (v14/v15) Read-Only & Migration Support**:
  - Full 32-bit ANSI NDB parsing (`PstFormat::Ansi14`, 512-byte ANSI header, 12-byte `BLOCKTRAILER`/`PAGETRAILER`, 12/16-byte BBT/NBT entries, 32-bit `XBLOCK`/`SLBLOCK`/`SIBLOCK`) + `PstChecker` support and direct migration to Unicode v23 via `archive` / `compact`.
- **Lazy Message Reading & Bounded Previews (`MapiMessageLazy`)**:
  - Added `MapiStore::read_message_lazy`, `MapiStore::read_recipients`, `MapiStore::read_attachment_bytes(data, max_bytes)`, and `AttachmentStreamRef::size_bytes` (`PR_ATTACH_SIZE` `0x0E20`).
- **End-to-End Streaming PST → PST Attachment Copy**:
  - `MapiStoreMut::add_message_lazy_deferred` and `PropertyContext::write_to_store_with_external_props` stream large subnode-backed attachments directly via `PstBlockRimRead` → `NdbStore::write_data_tree_from_reader` during `archive`, `merge`, `split`, and `compact`.
- **Cooperative Job Cancellation (`MailError::Cancelled`)**:
  - Added `.cancel_flag(&AtomicBool)` on `ArchiveJob`, `MergeJob`, `SplitJob`, and `CompactJob`.
- **Best-Effort CLI & Filter Mode**:
  - Exposed `MailFilter::read_mode` / `.best_effort(bool)` and CLI `--best-effort` flag across `archive`, `merge`, `split`, `compact`, `convert`, and `extract`.
- **End-to-End CLI Test Suite (`tests/cli_e2e.rs`)**:
  - Validates the real `mailvault` binary across `inspect`, `check`, `archive` (same-file guard, `--dry-run`, `--overwrite`, `--best-effort`), `split`, `convert`, `extract`, `unlock`, and exit codes.

### Changed
- **Breaking API Change — Owned `NdbReader<R>`, `MapiStore<R>`, and `PstChecker<R>`**:
  - Removed the mandatory lifetime parameter `'a`; readers now accept either an owned `RimRead` (e.g. `ReadOnlyFileRimIO`, eliminating self-referencing wrappers like `ouroboros`) or a mutable borrow (`&mut R`), with `into_inner(self) -> R`.

### Fixed
- **Outlook `PR_SUBJECT` Prefix (`[MS-PST]` §2.5.3.1.1.1)**: Automatically strips the `\u{0001}<len>` prefix stored by Outlook in `PR_SUBJECT` across `list_message_headers`, `read_message_summary`, `read_message`, and `read_message_lazy`.
- **Exchange SMTP Address Resolution**: Added `PR_SENDER_SMTP_ADDRESS` (`0x5D01`), `PR_SENT_REPRESENTING_SMTP_ADDRESS` (`0x5D02`), and `PR_SMTP_ADDRESS` (`0x39FE`), preferring real SMTP addresses over Exchange X.500 DNs (`/O=...`).
- **Root-Level `ipm_subtree_nid` Messages**: Messages stored directly at the archive root (`ipm_subtree_nid`) are now preserved and deduplicated during `archive`, `merge`, `split`, `compact`, and `extract_attachments`.

## [0.7.2] - 2026-12-25

### Changed
- **Smart & Safe `split` Output Naming (`SplitJob`, CLI)**:
  - `mailvault split` now defaults `--prefix` to the sanitized source archive stem (producing e.g. `Archives_2024.pst`, `Archives_part_001.pst`, `Archives_Inbox.pst` instead of `part_part_001.pst`).
  - `SplitJob::run_to_dir` now stages every part via `StagedFile` and refuses to overwrite existing part files unless `.overwrite(true)` / `--overwrite` is explicitly set.
- **Documentation & CI**:
  - Refreshed `README.md` with dynamic badges, per-command CLI examples, transparent Support Matrix, and version-independent Cargo install/add commands (`cargo install mailvault`, `cargo add mailvault`).
  - Added `actions-rust-lang/audit` security check to `.github/workflows/ci.yml`.

## [0.7.1] - 2026-12-23

### Fixed
- **`[MS-PST]` §2.4.7.6 Named Properties Hash Buckets (`NameIdMap::to_pc`)**: Hash bucket entries (`0x1000+`) for string-named properties now store the UTF-16LE CRC-32 (`hash_base`) in `dwPropertyID`, while the Entry Stream (`0x0003`) continues to store the byte offset into `PR_NAMEID_STREAM_STRING`.
- **Non-Destructive Temp Staging & Safe Replacement (`fs_io::StagedFile`)**:
  - `StagedFile::create` now allocates unique sibling paths using `create_new` (`O_EXCL`), preventing accidental truncation of existing temporary files.
  - `StagedFile::commit` attempts direct atomic `rename` first and, on platforms requiring replacement fallback (e.g. Windows), parks the previous destination under a sibling backup with rollback on error instead of deleting before renaming.

## [0.7.0] - 2026-12-23

### Added
- **Non-Destructive Output & Atomic Staging (`fs_io`, CLI)**:
  - `fs_io::is_same_file`, `fs_io::ensure_safe_output`, `fs_io::create_new_rw`, and `fs_io::StagedFile` (writes to an adjacent `.tmp` file and atomically renames on commit, removing the `.tmp` on drop).
  - Explicit `--overwrite` flag on `archive`, `merge`, `compact`, and `convert` (refuses to overwrite existing files or source files by default).
- **Configurable Read Strictness (`ReadMode`)**:
  - `ReadMode::Strict` (default) now propagates recipient-table, attachment, and embedded-message read errors instead of silently returning incomplete messages; `ReadMode::BestEffort` opts into partial message recovery.
- **Path Traversal Hardening (`fs_io::sanitize_path_segment`)**:
  - Neutralizes `.`, `..`, control characters, illegal path characters, and Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1-9`, `LPT1-9`) in `extract_attachments` and `pst_to_maildir`, with output-directory confinement checks.
- **Named Properties Lookup & Remapping (`NameIdMap`)**:
  - Full `[MS-PST]` §2.4.7 parser, serializer (GUID/Entry/String + `0x1000+` hash buckets), canonical `(GUID, kind)` merger, and `remap_message_props` wired into `merge_psts` and append-mode `ost_to_pst`.
- **Streaming Attachment Extraction (`PstBlockRimRead`)**:
  - Added `MapiStore::list_message_attachments` (`AttachmentStreamRef` / `AttachmentDataRef::StreamBid`) and `MapiStore::open_attachment_stream`; `extract_attachments` now streams large subnode-backed attachments in bounded 64 KiB chunks directly to disk without full-payload RAM allocation.

### Fixed
- **Copy-on-Write Crash Safety (`NdbStore::flush`)**: Previous BBT/NBT pages are now freed in `AMap` only *after* new BBT/NBT trees are written on disjoint offsets, preserving old roots on disk if a crash occurs before header commit.
- **Fallback Deduplication Collisions (`message_dedup_key`)**: Included normalized `sender_email` in fallback `sig:` keys when `PR_INTERNET_MESSAGE_ID` is absent.

## [0.6.0] - 2026-12-21

### Added
- **Unified Integrity Checker Architecture (`src/checker/`)**:
  - Common `MailChecker` trait (`check(&CheckOptions)`, `fast_check()`, `full_check()`) and shared `CheckOptions` (`fast()` / `full()`).
  - `EmlChecker` (`no_std + alloc` RFC 5322 header & MIME integrity verifier).
  - `MboxChecker` (`BufRead`-based `.mbox` verifier with fast framing-only and full RFC 5322 modes).
  - `MaildirChecker` (recursive Maildir tree verifier supporting both single folders and nested Maildir hierarchies).
- **CLI `mailvault check`**: Now supports `.eml` alongside `.pst`, `.ost`, `.mbox`, and `Maildir`, honoring `--fast` uniformly across all formats.

### Changed
- **Breaking API Changes**:
  - Unified `PstChecker` under the `MailChecker` trait (`check(&CheckOptions)`, `fast_check()`, `full_check()`).
  - Replaced `PstCheckerOptions`, `PstChecker::check_full`, `check_mbox`, and `check_maildir` with `CheckOptions`, `MailChecker`, `MboxChecker`, and `MaildirChecker`.

## [0.5.0] - 2026-12-21

### Added
- **Modular CLI (`mailvault`)**: 9 subcommands (`inspect`, `check`, `archive`, `merge`, `split`, `compact`, `convert`, `extract`, `unlock`) split into `args.rs`, `commands/`, and `ui/`.
- **Rich Terminal UX**: Colored format/status badges (`colored`), aligned folder and summary tables, live progress bars & spinners (`indicatif`), `-q/--quiet`, `--fast` checks, and zero-write `--dry-run` simulation via `OverlayRimIO`.
- **CI & Release Pipelines**: GitHub Actions `ci.yml` (`fmt`, `clippy -D warnings`, `no_std + alloc`, `std`, `rustdoc -D warnings`, cross-OS test matrix) and `release.yml` (prebuilt Linux/Windows/macOS binaries on `v*` tags).

### Changed
- **O(1)-Amortized `AMapManager`**: Cached per-page `free_units` counters and removed `% len` wrap-around rescans, eliminating the O(N²) allocation bottleneck on multi-gigabyte PST writes.
- **Modular Library Layout**: Split `archive` (`mod`, `stats`, `dedup`, `stream`, `split`) and `mapi::writer` (`mod`, `columns`, `folders`, `messages`) into focused single-responsibility modules.

## [0.4.0] - 2026-12-21

### Added
- **Multi-Format Mail Support**:
  - Streaming RFC 4155 `.mbox` reader, writer, and checker (`pst_to_mbox`, `mbox_to_pst`, `check_mbox`, MBOXRD `From ` escaping).
  - `Maildir` (`cur/`/`new/`/`tmp/`) exporter, importer, and checker (`pst_to_maildir`, `maildir_to_pst`, `check_maildir`) preserving read/unread flags and nested folders.
- **Fluent Job Builders (`jobs.rs`)**: `ArchiveJob`, `MergeJob`, `SplitJob`, `CompactJob`, and `extract_attachments` with progress callbacks (`ArchiveProgress`).
- **Password Lock Management**: `has_password` detection and `clear_password` (`PR_PST_PASSWORD` CRC unlock) on Unicode v23 `.pst` stores.

## [0.3.0] - 2026-12-21

### Added
- **O(1)-RAM Streaming Engine**:
  - `merge_psts`, `split_pst` (`BySize`, `ByYear`, `ByFolder`, `ByMessageCount`), `compact_pst`, and `deduplicate_pst`.
  - Zero-copy `PstBlockRimRead` (`RimRead` adapter over NDB block trees) and `NdbStore::write_data_tree_from_reader`.
- **Rich `MailFilter` & Fast Pre-Filtering**:
  - Filter by year/date range, folder include/exclude, sender, recipient, subject, attachment presence, unread status, and size bounds.
  - Lightweight PC-only `MessageSummary` pre-filtering skips filtered-out and duplicate messages before reading attachment blocks, plus cross-run deduplication in append mode.
- **Resilient Recovery**: `skip_corrupted` mode with `ArchiveStats::messages_failed` reporting for rescuing damaged archives.

## [0.2.0] - 2026-12-21

### Added
- **Outlook `.ost` 2013–365 v36 (Read-Only)**: `"SO"` client magic, 4 KiB pages (24-byte trailers), 512-byte aligned 64 KiB blocks with transparent zlib decompression (`miniz_oxide`), and 14-bit HID addressing.
- **Archives Beyond 4 GiB**: `FMap` and `FPMap` allocation map generation and validation (verified on sparse multi-GiB layouts).
- **MAPI & PIM Fidelity**:
  - `[MS-OXRTFCP]` LZFu `PR_RTF_COMPRESSED` decompression and `\fromhtml1` HTML extraction.
  - Embedded messages (`ATTACH_EMBEDDED_MSG`), Named Properties (`0x0061`, `PT_MV_*`), and typed `MapiContact`, `MapiAppointment`, and `MapiTask` builders.

### Fixed
- **Outlook Classic & `SCANPST.EXE` Compliance**: Enforced strict 8,176-byte `XBLOCK` leaf stride padding, unique per-store `PR_RECORD_KEY` generation, and block GC on delete/update.

## [0.1.0] - 2026-12-21

### Added
- **Initial `no_std + alloc` Core** powered by `rimio` (compatible with `OverlayRimIO` and `SparseRimIO`).
- **Outlook `.pst` Unicode v23 Engine**: Full NDB (`PstHeader`, `AMap`/`PMap`, CoW `BBT`/`NBT`, `XBLOCK`/`XXBLOCK`, `SLBLOCK`/`SIBLOCK`), LTP (`HeapOnNode`, `BTH`, `PropertyContext`, `TableContext`), and MAPI (`MapiStore`, `MapiStoreMut`, batch deferred ingestion) layers.
- **RFC 5322 `.eml` / MIME Engine**: Multipart parser & serializer (RFC 2047, RFC 2231 `filename*=`, Base64, Quoted-Printable, UTF-8 & Windows-1252).
- **Integrity Verification**: `PstChecker` returning a unified `CheckReport`.
