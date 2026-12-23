# MailVault

**MailVault** is a fast, pure-Rust engine and CLI for **reading, creating, archiving, merging, splitting, compacting, converting, and verifying** Microsoft Outlook `.pst` / `.ost`, `.eml`, `.mbox`, and `Maildir` mail archives — **without ever touching Outlook, MAPI COM, or Windows APIs**.

Designed from the ground up for **bounded-memory streaming**, multi-gigabyte archives (> 4 GiB), cross-platform portability (Linux, macOS, Windows), and constrained environments (`no_std + alloc`, WebAssembly), powered by [`rimio`](https://crates.io/crates/rimio).

[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Pure Rust](https://img.shields.io/badge/rust-100%25%20pure-orange.svg)](#)
[![no_std](https://img.shields.io/badge/no__std-alloc-green.svg)](#cargo-features)
[![Powered by rimio](https://img.shields.io/badge/I%2FO-rimio-6c5ce7.svg)](https://github.com/mkidv/rim)

> ⚡ **Validated on real-world enterprise archives & Microsoft Outlook Classic:**
> Every `.pst` produced by **MailVault** (created from scratch, archived from a live `.ost` v36, merged, split, or imported from `.eml`/`.mbox`/`Maildir`) opens natively in **Microsoft Outlook Classic**, passes **`SCANPST.EXE`** NDB validation with **0 errors**, and roundtrips cleanly through `outlook-pst`.

---

## ⚡ Key Highlights

- **Zero Outlook / Zero C Dependencies**:
  - 100% pure Rust userspace engine: runs identically on **Linux**, **macOS**, and **Windows** — safe inside Docker containers, CI/CD, headless servers, and forensic pipelines.
- **Full Read + Write `.pst` (Unicode v23) & Read `.ost` 2013–365 (v36)**:
  - Complete `[MS-PST]` NDB (`AMap`/`PMap`/`FMap`/`FPMap` beyond 4 GiB, CoW `BBT`/`NBT`, `XBLOCK`/`XXBLOCK`, block GC) + LTP (`HeapOnNode`, `BTH`, `PropertyContext`, `TableContext`) + MAPI stack.
  - Real-world Outlook 365 `.ost` v36 support: `"SO"` client magic, 4 KiB pages (24-byte trailers), 512-byte aligned 64 KiB blocks with transparent zlib decompression (`miniz_oxide`), and 14-bit HID addressing.
- **Bounded-Memory Streaming & Fast Pre-Filtering**:
  - Processes messages one by one directly to NDB storage (`add_message_deferred` + chunked `Contents Table` commits) without loading full archives into RAM (BBT/NBT indexes and optional deduplication keys stay in memory).
  - PC-only lightweight pre-filtering (`MessageSummary`) skips filtered-out and duplicate messages **before** reading a single attachment block.
  - `PstBlockRimRead` (`RimRead`) provides leaf-by-leaf streaming over multi-megabyte NDB block trees.
- **Resilient Recovery & Dry-Run**:
  - `--skip-corrupted` (`MailFilter::skip_corrupted(true)`) rescues every healthy message from damaged `.pst`/`.ost` files and reports `messages_failed`.
  - Native `OverlayRimIO` support for zero-write in-memory `--dry-run` simulations.

---

## 📊 Format Compatibility Matrix

| Format | Read | Write | Incremental Append | Integrity Checker | O(1)-RAM Streaming | `no_std + alloc` | Highlights |
|---|:---:|:---:|:---:|:---:|:---:|:---:|---|
| **Outlook `.pst` Unicode (v23+)** | ✅ | ✅ | ✅ | `PstChecker` | ✅ | ✅ | `AMap`/`PMap`/`FMap`/`FPMap` (> 4 GiB), `None`/`Permute`/`Cyclic`, unique `PR_RECORD_KEY`, `PR_PST_PASSWORD` unlock |
| **Outlook `.ost` 2013–365 (v36)** | ✅ | — | — | `PstChecker` | ✅ | ✅ | `"SO"` magic, 4 KiB pages (24 B trailer), 64 KiB zlib blocks, 14-bit HIDs |
| **RFC 5322 `.eml` / MIME** | ✅ | ✅ | — | `EmlChecker` | ✅ | ✅ | Multipart, RFC 2047, RFC 2231 `filename*=`, Base64, QP, UTF-8 & Win-1252, `message/rfc822` |
| **RFC 4155 `.mbox`** | ✅ | ✅ | ✅ | `MboxChecker` | ✅ | Core helpers | Thunderbird, Apple Mail & Google Takeout compatible, `From ` / `>From ` MBOXRD escaping |
| **`Maildir` (`cur`/`new`/`tmp`)** | ✅ | ✅ | ✅ | `MaildirChecker` | ✅ | `std` only | Preserves read/unread (`:2,S`) flags & nested folder hierarchy |
| **Outlook `.pst` ANSI (v14/v15)** | 🚧 | — | — | 🚧 | — | — | Legacy Outlook 97–2002 (planned) |

---

## 📬 MAPI & PIM Fidelity

| Capability | Read | Write | Implementation Details |
|---|:---:|:---:|---|
| Folders & nested hierarchy | ✅ | ✅ | Full IPM subtree, Hierarchy / Contents / Associated tables |
| Plain text & HTML bodies | ✅ | ✅ | `PR_BODY`, `PR_BODY_HTML` (UTF-16LE / UTF-8) |
| Compressed RTF (`PR_RTF_COMPRESSED`) | ✅ | Preserved | `[MS-OXRTFCP]` LZFu decompressor + `\fromhtml1` HTML extraction |
| Attachments (`ATTACH_BY_VALUE`) | ✅ | ✅ | Binary + inline `Content-ID` + `PstBlockRimRead` streaming |
| Embedded messages (`ATTACH_EMBEDDED_MSG`) | ✅ | ✅ | Nested `.eml` / `message/rfc822` attachments |
| Named Properties (`0x0061`) | ✅ | Preserved | Multi-valued `PT_MV_UNICODE` categories, follow-up flags, custom props |
| Contacts (`IPM.Contact`) | ✅ | ✅ | Typed `MapiContact` builder & lossless roundtrip |
| Appointments (`IPM.Appointment`) | ✅ | ✅ | Typed `MapiAppointment` builder & lossless roundtrip |
| Tasks (`IPM.Task`) | ✅ | ✅ | Typed `MapiTask` builder & lossless roundtrip |

---

## 🚀 Performance

Measured on real-world archives and Criterion benchmarks (release build, single thread):

| Workload | Throughput / Time |
|---|---|
| Batch message write (`Permute` encoding) | **~11,000 msgs/s** |
| Batch message read (`Permute` decoding) | **~28,000 msgs/s** |
| 10 MiB attachment write (next-fit `AMap`) | **143.7 MiB/s** |
| 10 MiB attachment read (`XBLOCK`) | **190+ MiB/s** |
| Real 601 MiB `.pst` full archive copy (869 msgs, 3,854 attachments) | **~35 s** (0 errors) |
| Real 217 MiB `.ost` v36 full scan & CRC check (2,478 items, 710 attachments) | **~3 s** (0 errors) |

---

## 🏗️ Architecture

```text
mailvault
├── ndb/        Layer 1 ([MS-PST] NDB): Header (v23/v36), AMap/PMap/FMap/FPMap, Blocks/XBLOCK/XXBLOCK, BBT/NBT, NdbStore
├── ltp/        Layer 2 ([MS-PST] LTP): HeapOnNode (v23 + v36 14-bit HID), BTH, PropertyContext, TableContext
├── mapi/       Layer 3 (MAPI & PIM):   MapiStore, MapiStoreMut (writer/{columns,folders,messages}), LZFu RTF, PIM items
├── eml/        RFC 5322 / MIME parser & serializer
├── mbox.rs     RFC 4155 streaming .mbox reader, writer & checker
├── maildir.rs  Maildir (cur/new/tmp) reader, writer & checker
├── filter.rs   MailFilter + lightweight MessageSummary pre-filtering
├── archive/    O(1)-RAM ost_to_pst, merge_psts, split_pst, compact_pst, deduplicate_pst
├── jobs.rs     Fluent ArchiveJob, MergeJob, SplitJob, CompactJob & extract_attachments
├── checker/    Unified MailChecker trait, CheckOptions & PstChecker / EmlChecker / MboxChecker / MaildirChecker
├── io_ext.rs   PstBlockRimRead (streaming RimRead) & fs_io helpers
└── bin/mailvault/  CLI (args, commands/, ui/)
```

---

## 🛠️ Installation & CLI Usage (`mailvault`)

```bash
cargo install mailvault
```

| Command | Description | Example |
|---|---|---|
| `inspect` | Inspect PST/OST format, password lock, folders & counts | `mailvault inspect "Archives 2024.pst"` |
| `check` | Verify `.pst`, `.ost`, `.eml`, `.mbox`, or `Maildir` integrity | `mailvault check "Archives 2024.pst"` |
| `archive` | Archive PST/OST → PST with filters, dedup & recovery | `mailvault archive box.ost 2024.pst --year 2024 --dedup --skip-corrupted` |
| `merge` | Merge N PST/OST files into one deduplicated PST | `mailvault merge a.pst b.pst -o merged.pst --dedup` |
| `split` | Split PST/OST by size, year, folder, or message count | `mailvault split big.pst -o parts/ --by-size 2G --prefix archive` |
| `compact` | Compact & deduplicate a bloated PST/OST in one pass | `mailvault compact bloated.pst -o clean.pst --dedup` |
| `convert` | Convert between PST/OST, MBOX, and Maildir | `mailvault convert box.ost -o box.mbox` |
| `extract` | Extract matching attachments into a directory | `mailvault extract box.pst -o atts/ --year 2024` |
| `unlock` | Clear `PR_PST_PASSWORD` CRC lock on a Unicode v23 PST | `mailvault unlock locked.pst` |

Common filter flags supported across `archive`, `merge`, `split`, `compact`, `convert`, and `extract`:
`--year`, `--folder`, `--exclude`, `--sender`, `--subject`, `--has-attachments`, `--unread-only`, `--dedup`, `--skip-corrupted`.

Global & execution flags: `--overwrite` (non-destructive by default with atomic `.tmp` staging & same-file protection), `--dry-run` (in-memory simulation on `archive`/`merge`/`compact` via `OverlayRimIO`), `--fast` (structural check on `check`), and `-q`/`--quiet` (suppress progress bars & spinners).

---

## 💻 Rust Library Examples

### 1. Archive & Deduplicate an `.ost` into a `.pst`

```rust
use mailvault::prelude::*;

fn main() -> MailResult<()> {
    let mut src = fs_io::open_readonly("mailbox.ost")?;
    let mut dst = fs_io::create_rw("archive_2024.pst")?;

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

    println!(
        "Copied {} msgs ({} attachments, {} duplicates skipped, {} corrupted skipped)",
        stats.messages_copied,
        stats.attachments_copied,
        stats.messages_skipped_duplicate,
        stats.messages_failed,
    );
    Ok(())
}
```

### 2. Merge & Split Archives in Streaming O(1) RAM

```rust
use mailvault::prelude::*;

fn merge_and_split() -> MailResult<()> {
    let mut a = fs_io::open_readonly("2023.pst")?;
    let mut b = fs_io::open_readonly("2024.pst")?;
    let mut merged = fs_io::create_rw("all.pst")?;

    MergeJob::new(&mut merged)
        .add_source(&mut a)
        .add_source(&mut b)
        .filter(MailFilter::new().deduplicate(true))
        .run()?;

    let mut all_ro = fs_io::open_readonly("all.pst")?;
    let split = SplitJob::new(&mut all_ro, SplitStrategy::by_size_gib(2))
        .run_to_dir("parts/", "archive")?;

    println!("Created {} parts", split.parts_created());
    Ok(())
}
```

### 3. Dry-Run Simulation with `OverlayRimIO` (Zero Disk Writes)

```rust
use mailvault::prelude::*;

fn dry_run_append() -> MailResult<()> {
    let mut base = fs_io::open_readonly("existing.pst")?;
    let size = base.total_size()?;
    let mut overlay = OverlayRimIO::new(&mut base, size);

    let mut store = MapiStoreMut::open_append(&mut overlay)?;
    let inbox = store.inbox_nid.unwrap();
    store.add_message(inbox, &MapiMessage::new("Simulated Mail").body_plain("No disk writes!"))?;
    store.flush()?;
    Ok(())
}
```

---

## 🧩 Cargo Features

| Feature | Default | Dependencies | Enables |
|---|:---:|---|---|
| `alloc` | via `std` | `rimio/alloc`, `time`, `miniz_oxide` | Full `no_std + alloc` PST/OST/EML/MBOX core, `MailChecker` (`PstChecker`, `EmlChecker`), `ArchiveJob`/`MergeJob`/`SplitJob`/`CompactJob`, `OverlayRimIO` |
| `std` | ✅ | `alloc`, `rimio/std` | `fs_io` file helpers, `SplitJob::run_to_dir`, `pst_to_mbox`/`mbox_to_pst`/`MboxChecker`, `Maildir`/`MaildirChecker`, `extract_attachments` |
| `cli` | ✅ | `std`, `clap`, `colored`, `indicatif` | Builds the `mailvault` CLI binary |

Library-only `no_std + alloc` usage (no `clap`, no `std`):

```toml
[dependencies]
mailvault = { version = "0.7", default-features = false, features = ["alloc"] }
```

---

## 📄 License

Licensed under the [MIT License](LICENSE).
