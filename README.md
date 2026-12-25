# MailVault

**MailVault** is a fast, pure-Rust engine and CLI for **reading, creating, archiving, merging, splitting, compacting, converting, extracting, and verifying** Microsoft Outlook `.pst` / `.ost`, `.eml`, `.mbox`, and `Maildir` mail archives — **without ever touching Outlook, MAPI COM, or Windows APIs**.

Designed from the ground up for **crash-safe Copy-on-Write writes**, **bounded-memory streaming**, multi-gigabyte archives (> 4 GiB), cross-platform portability (Linux, macOS, Windows), and resource-constrained environments (`no_std + alloc`, WebAssembly), powered by [`rimio`](https://crates.io/crates/rimio).

[![CI](https://github.com/mkidv/mailvault/actions/workflows/ci.yml/badge.svg)](https://github.com/mkidv/mailvault/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/mailvault.svg)](https://crates.io/crates/mailvault)
[![Docs.rs](https://docs.rs/mailvault/badge.svg)](https://docs.rs/mailvault)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![no_std](https://img.shields.io/badge/no__std-alloc-green.svg)](#cargo-features)

> ⚡ **Validated on real-world enterprise archives & Microsoft Outlook Classic:**
> Every `.pst` produced by **MailVault** (created from scratch, archived from a live `.ost` v36, merged, split, or imported from `.eml`/`.mbox`/`Maildir`) opens natively in **Microsoft Outlook Classic**, passes **`SCANPST.EXE`** NDB validation with **0 errors**, and roundtrips cleanly through `outlook-pst`.

---

## ⚡ Key Features

- **Zero Outlook / Zero C Dependencies**:
  - 100% pure Rust userspace engine: runs identically on **Linux**, **macOS** (Apple Silicon & Intel), and **Windows** — safe inside Docker containers, CI/CD, headless servers, and forensic pipelines.
- **Full `.pst` Unicode v23 (R/W + Append), `.pst` ANSI v14/v15 (Read), & `.ost` 2013–365 v36 (Read)**:
  - Complete `[MS-PST]` NDB (`AMap`/`PMap`/`FMap`/`FPMap` beyond 4 GiB, O(1)-amortized `AMapManager`, CoW `BBT`/`NBT`, `XBLOCK`/`XXBLOCK`, deferred block GC), LTP (`HeapOnNode`, `BTH`, `PropertyContext`, `TableContext`), and MAPI/PIM stack.
  - Real-world Outlook 365 `.ost` v36 support: `"SO"` client magic, 4 KiB pages (24-byte trailers), 512-byte aligned 64 KiB blocks with transparent zlib decompression (`miniz_oxide`), and 14-bit HID addressing.
  - Canonical `[MS-PST]` §2.4.7 Named Property (`0x0061`) merging & property ID remapping across multi-source merges and appends (GUID/Entry/String streams + §2.4.7.6 CRC-32 hash buckets).
- **Crash-Safe & Non-Destructive by Default**:
  - True Copy-on-Write `NdbStore::flush()`: new BBT/NBT trees are written on disjoint offsets and old pages/blocks are reclaimed only *after* header commit.
  - CLI commands refuse to overwrite existing destinations or source files without `--overwrite`, staging fresh outputs in unique `O_EXCL` `.tmp` files before atomic rename.
  - `ReadMode::Strict` (default) surfaces corrupted recipient tables, attachments, and embedded messages instead of silently producing truncated archives; `ReadMode::BestEffort` and `--skip-corrupted` enable explicit recovery.
  - Native `OverlayRimIO` support for zero-write in-memory `--dry-run` simulations.
- **Bounded-Memory Streaming & Fast Pre-Filtering**:
  - Processes messages one by one directly to NDB storage (`add_message_deferred` + chunked `Contents Table` commits) without loading full archives into RAM (BBT/NBT indexes and optional deduplication keys stay in memory).
  - PC-only lightweight pre-filtering (`MessageSummary`) skips filtered-out and duplicate messages **before** reading a single attachment block.
  - `PstBlockRimRead` streams large subnode-backed attachments in 64 KiB chunks during `extract_attachments`, with strict path-traversal and Windows reserved-name sanitization.

---

## 🚀 Installation

Install the **`mailvault`** CLI via Cargo:

```bash
cargo install mailvault
```

Add **`mailvault`** as a library dependency:

```bash
# Default (std + CLI helpers)
cargo add mailvault

# Library-only (std, without CLI dependencies)
cargo add mailvault --no-default-features --features std

# Embedded / WebAssembly (no_std + alloc)
cargo add mailvault --no-default-features --features alloc
```

---

## 🛠️ CLI Usage (`mailvault`)

The `mailvault` CLI provides 9 subcommands with colored output, progress bars, `-q/--quiet`, and non-destructive defaults:

### 1. Inspect an Archive (`inspect`)

Display format, encoding, password lock status, NDB index stats, and folder counts:

```bash
mailvault inspect "Archives 2024.pst"
mailvault inspect mailbox.ost
```

### 2. Verify Integrity (`check`)

Run structural (`--fast`) or deep CRC-32 + message verification on `.pst`, `.ost`, `.eml`, `.mbox`, or `Maildir`:

```bash
mailvault check "Archives 2024.pst"
mailvault check "Archives 2024.pst" --fast
mailvault check export.mbox
mailvault check ./maildir_root/
mailvault check message.eml
```

### 3. Archive & Filter (`archive`)

Stream matching messages from a `.pst`/`.ost` into a fresh or existing Unicode v23 `.pst`:

```bash
# Archive 2024 emails, excluding Deleted Items, deduplicated, rescuing healthy messages
mailvault archive mailbox.ost archive_2024.pst \
  --year 2024 --exclude "Deleted Items" --dedup --skip-corrupted

# Incremental append with cross-run deduplication
mailvault archive mailbox.ost archive_2024.pst --append --dedup

# In-memory dry-run simulation (zero disk writes)
mailvault archive mailbox.ost archive_2024.pst --year 2024 --dry-run
```

### 4. Merge Multiple Archives (`merge`)

Combine N `.pst`/`.ost` files into one deduplicated `.pst` with automatic Named Property (`0x0061`) remapping:

```bash
mailvault merge 2022.pst 2023.pst 2024.pst -o all.pst --dedup
```

### 5. Split an Archive (`split`)

Partition a `.pst`/`.ost` by calendar year, max size, folder, or message count (output filenames default to `<source_stem>_<label>.pst`):

```bash
# One PST per calendar year (e.g. mailbox_2023.pst, mailbox_2024.pst)
mailvault split mailbox.pst -o parts/ --by-year

# Cap each part at 2 GiB (e.g. archive_part_001.pst, archive_part_002.pst)
mailvault split big.pst -o parts/ --by-size 2G --prefix archive

# One PST per non-empty folder
mailvault split mailbox.pst -o parts/ --by-folder
```

### 6. Compact & Deduplicate (`compact`)

Reconstruct a bloated or fragmented `.pst`/`.ost` into a clean, unfragmented `.pst` in one pass:

```bash
mailvault compact bloated.pst -o clean.pst --dedup
```

### 7. Cross-Format Conversion (`convert`)

Convert between `.pst`/`.ost`, `.mbox`, and `Maildir`:

```bash
mailvault convert mailbox.ost -o mailbox.mbox
mailvault convert mailbox.ost -o ./maildir_out
mailvault convert export.mbox -o imported.pst --target-folder "Imported"
mailvault convert ./maildir_out -o imported.pst
```

### 8. Extract Attachments & Unlock (`extract`, `unlock`)

```bash
# Extract all attachments from 2024 invoices (streamed in 64 KiB chunks)
mailvault extract mailbox.pst -o ./attachments --year 2024 --subject "invoice"

# Clear PR_PST_PASSWORD CRC lock on a Unicode v23 PST
mailvault unlock locked.pst
```

Common filter flags across `archive`, `merge`, `split`, `compact`, `convert`, and `extract`:
`--year`, `--folder`, `--exclude`, `--sender`, `--subject`, `--has-attachments`, `--unread-only`, `--dedup`, `--skip-corrupted`.  
Use `--overwrite` to explicitly replace existing output files.

---

## 💻 Library Usage

### Archive, Merge & Split with Fluent Jobs

```rust
use mailvault::prelude::*;

fn archive_and_split() -> MailResult<()> {
    let mut src = fs_io::open_readonly("mailbox.ost")?;
    let (staged, mut dst) = fs_io::StagedFile::create("archive_2024.pst", false)?;

    let stats = ArchiveJob::new(&mut src, &mut dst)
        .filter(
            MailFilter::new()
                .year(2024)
                .exclude_folder("Deleted Items")
                .deduplicate(true)
                .skip_corrupted(true),
        )
        .display_name("Archive 2024")
        .run()?;
    drop(dst);
    staged.commit()?;

    println!("Copied {} msgs ({} attachments)", stats.messages_copied, stats.attachments_copied);

    let mut arch_ro = fs_io::open_readonly("archive_2024.pst")?;
    let split = SplitJob::new(&mut arch_ro, SplitStrategy::by_size_gib(2))
        .run_to_dir("parts/", "archive")?;
    println!("Created {} parts", split.parts_created());
    Ok(())
}
```

### Unified Integrity Verification (`MailChecker`)

```rust
use mailvault::prelude::*;

fn verify_pst(path: &str) -> MailResult<()> {
    let mut io = fs_io::open_readonly(path)?;
    let report = PstChecker::new(&mut io).full_check()?;
    assert!(!report.has_errors(), "Findings: {:?}", report.findings);
    Ok(())
}
```

### Zero-Write Dry-Run Simulation (`OverlayRimIO`)

```rust
use mailvault::prelude::*;

fn dry_run_append(path: &str) -> MailResult<()> {
    let mut base = fs_io::open_readonly(path)?;
    let size = base.total_size()?;
    let mut overlay = OverlayRimIO::new(&mut base, size);

    let mut store = MapiStoreMut::open_append(&mut overlay)?;
    let inbox = store.inbox_nid.unwrap();
    store.add_message(inbox, &MapiMessage::new("Simulated").body_plain("No disk writes!"))?;
    store.flush()?;
    Ok(())
}
```

---

## 📊 Support Matrix

| Format | Read | Write | Append | Checker | `no_std + alloc` | Known limitations |
|---|:---:|:---:|:---:|:---:|:---:|---|
| **Outlook `.pst` Unicode (v23+)** | ✅ | ✅ | ✅ | `PstChecker` | ✅ | `None`/`Permute`/`Cyclic` encoding; `AMap`/`PMap`/`FMap`/`FPMap` (> 4 GiB); BBT/NBT indexes reside in memory. |
| **Outlook `.ost` 2013–365 (v36)** | ✅ | — | — | `PstChecker` | ✅ | Read-only (4 KiB pages, 64 KiB zlib blocks, 14-bit HIDs); output archives are written as Unicode v23 `.pst`. |
| **RFC 5322 `.eml` / MIME** | ✅ | ✅ | — | `EmlChecker` | ✅ | Multipart, RFC 2047, RFC 2231 `filename*=`, Base64, QP, UTF-8 & Win-1252, `message/rfc822`; S/MIME decryption not included. |
| **RFC 4155 `.mbox`** | ✅ | ✅ | ✅ | `MboxChecker` | Core helpers | MBOXRD `From ` / `>From ` escaping; streaming file I/O helpers require `std`. |
| **`Maildir` (`cur`/`new`/`tmp`)** | ✅ | ✅ | ✅ | `MaildirChecker` | `std` only | Preserves `:2,S` read/unread flags & nested folder hierarchies; filesystem-backed. |
| **Outlook `.pst` ANSI (v14/v15)** | ✅ | — | — | `PstChecker` | ✅ | Read-only (32-bit `ib`/`bid`, 12 B trailers); migrate directly to Unicode v23 via `archive` / `compact`. |

### MAPI & PIM Fidelity

| Capability | Read | Write | Details |
|---|:---:|:---:|---|
| Folders & IPM hierarchy | ✅ | ✅ | Hierarchy, Contents & Associated Tables |
| Plain text & HTML bodies | ✅ | ✅ | `PR_BODY`, `PR_BODY_HTML` (UTF-16LE / UTF-8) |
| Compressed RTF (`PR_RTF_COMPRESSED`) | ✅ | Preserved | `[MS-OXRTFCP]` LZFu decompressor + `\fromhtml1` HTML extraction |
| Attachments (`ATTACH_BY_VALUE`) | ✅ | ✅ | Inline `Content-ID` + `PstBlockRimRead` 64 KiB streaming extraction |
| Embedded messages (`ATTACH_EMBEDDED_MSG`) | ✅ | ✅ | Nested `.eml` / `message/rfc822` attachments |
| Named Properties (`0x0061`) | ✅ | Merged & remapped | Canonical `(GUID, kind)` merge, §2.4.7.6 CRC-32 hash buckets, `PT_MV_*` |
| Contacts / Appointments / Tasks | ✅ | ✅ | Typed `MapiContact`, `MapiAppointment`, `MapiTask` builders |

---

## 🏗️ Architecture

```text
mailvault
├── ndb/            Layer 1 ([MS-PST] NDB): Header (v23/v36), AMap/PMap/FMap/FPMap, Blocks/XBLOCK, BBT/NBT, CoW NdbStore
├── ltp/            Layer 2 ([MS-PST] LTP): HeapOnNode (v23 + v36 14-bit HID), BTH, PropertyContext, TableContext
├── mapi/           Layer 3 (MAPI & PIM):   MapiStore (ReadMode), MapiStoreMut (writer/), NameIdMap (0x0061), LZFu RTF, PIM
├── eml/            RFC 5322 / MIME parser & serializer
├── mbox.rs         RFC 4155 streaming .mbox reader & writer
├── maildir.rs      Maildir (cur/new/tmp) reader & writer
├── filter.rs       MailFilter + lightweight MessageSummary pre-filtering
├── archive/        Bounded-memory ost_to_pst, merge_psts, split_pst, compact_pst, deduplicate_pst
├── jobs.rs         Fluent ArchiveJob, MergeJob, SplitJob, CompactJob & streaming extract_attachments
├── checker/        Unified MailChecker trait, CheckOptions & PstChecker / EmlChecker / MboxChecker / MaildirChecker
├── io_ext.rs       PstBlockRimRead (streaming RimRead) & fs_io (StagedFile, same-file & path-traversal guards)
└── bin/mailvault/  Modular CLI (args, commands/, ui/)
```

---

## 🧩 Cargo Features

| Feature | Default | Dependencies | Enables |
|---|:---:|---|---|
| `alloc` | via `std` | `rimio/alloc`, `time`, `miniz_oxide` | Full `no_std + alloc` PST/OST/EML/MBOX core, `MailChecker` (`PstChecker`, `EmlChecker`), `NameIdMap`, `*Job`, `OverlayRimIO` |
| `std` | ✅ | `alloc`, `rimio/std` | `fs_io` (`StagedFile`, path guards), `SplitJob::run_to_dir`, `MboxChecker`/`mbox`, `MaildirChecker`/`Maildir`, `extract_attachments` |
| `cli` | ✅ | `std`, `clap`, `colored`, `indicatif` | Builds the `mailvault` CLI binary |

---

## 📄 License

This project is licensed under the MIT License — see the [LICENSE](LICENSE) file for details.
