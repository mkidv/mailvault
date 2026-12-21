// SPDX-License-Identifier: MIT

//! RFC 4155 / Thunderbird / Apple Mail `.mbox` streaming reader & writer.
//!
//! Supports:
//! - `pst_to_mbox`: streams matching messages from `.pst`/`.ost` into an `.mbox` file (O(1) RAM)
//! - `mbox_to_pst`: streams messages from `.mbox` into a Unicode v23 `.pst` (O(1) RAM)
//! - `write_mbox_message` / `iter_mbox_messages`: pure `no_std + alloc` byte-level helpers

use alloc::string::String;
use alloc::vec::Vec;

#[cfg(feature = "std")]
use crate::archive::ArchiveStats;
#[cfg(feature = "std")]
use crate::crypt::CryptMethod;
#[cfg(feature = "std")]
use crate::eml::parse_eml;
use crate::eml::write_eml;
#[cfg(feature = "std")]
use crate::error::MailResult;
#[cfg(feature = "std")]
use crate::filter::MailFilter;
use crate::mapi::MapiMessage;
#[cfg(feature = "std")]
use crate::mapi::{MapiStore, MapiStoreMut};
#[cfg(feature = "std")]
use rimio::{RimIO, RimRead};

/// Formats a single [`MapiMessage`] as an MBOX entry (`From <sender> <ctime>\n` + `>From ` escaping).
pub fn format_mbox_entry(msg: &MapiMessage) -> Vec<u8> {
    let sender = msg
        .sender_email
        .as_deref()
        .filter(|s| !s.is_empty() && !s.contains(' '))
        .unwrap_or("MAILER-DAEMON");
    let ts = msg.timestamp().unwrap_or(0);
    let date_str = format_ctime_utc(ts);
    let eml = write_eml(msg);

    let mut out = Vec::with_capacity(eml.len() + 64);
    out.extend_from_slice(b"From ");
    out.extend_from_slice(sender.as_bytes());
    out.push(b' ');
    out.extend_from_slice(date_str.as_bytes());
    out.push(b'\n');

    // Escape any line beginning with "From " (MBOXO / MBOXRD style) and normalize CRLF -> LF
    for line in eml.split(|&b| b == b'\n') {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        if trimmed.starts_with(b"From ") || is_gt_from(trimmed) {
            out.push(b'>');
        }
        out.extend_from_slice(trimmed);
        out.push(b'\n');
    }
    out.push(b'\n');
    out
}

/// Splits an in-memory `.mbox` buffer into individual unescaped RFC 5322 `.eml` payloads.
pub fn split_mbox_bytes(data: &[u8]) -> Vec<Vec<u8>> {
    let mut messages = Vec::new();
    let mut current: Option<Vec<u8>> = None;

    for raw_line in data.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.starts_with(b"From ") {
            if let Some(mut msg) = current.take() {
                while msg.ends_with(b"\r\n\r\n") {
                    msg.truncate(msg.len() - 2);
                }
                if !msg.is_empty() {
                    messages.push(msg);
                }
            }
            current = Some(Vec::new());
            continue;
        }
        if let Some(ref mut buf) = current {
            // Unescape MBOXRD `>From ` -> `From `
            let unescaped = if is_gt_from(line) { &line[1..] } else { line };
            buf.extend_from_slice(unescaped);
            buf.extend_from_slice(b"\r\n");
        }
    }

    if let Some(mut msg) = current {
        while msg.ends_with(b"\r\n\r\n") {
            msg.truncate(msg.len() - 2);
        }
        if !msg.is_empty() {
            messages.push(msg);
        }
    }
    messages
}

fn is_gt_from(line: &[u8]) -> bool {
    let stripped = line.iter().skip_while(|&&b| b == b'>');
    let rest: Vec<u8> = stripped.take(5).copied().collect();
    line.starts_with(b">") && rest.as_slice() == b"From "
}

fn format_ctime_utc(unix_secs: i64) -> String {
    let Ok(dt) = time::OffsetDateTime::from_unix_timestamp(unix_secs) else {
        return String::from("Thu Jan  1 00:00:00 1970");
    };
    let wday = match dt.weekday() {
        time::Weekday::Monday => "Mon",
        time::Weekday::Tuesday => "Tue",
        time::Weekday::Wednesday => "Wed",
        time::Weekday::Thursday => "Thu",
        time::Weekday::Friday => "Fri",
        time::Weekday::Saturday => "Sat",
        time::Weekday::Sunday => "Sun",
    };
    let mon = match dt.month() {
        time::Month::January => "Jan",
        time::Month::February => "Feb",
        time::Month::March => "Mar",
        time::Month::April => "Apr",
        time::Month::May => "May",
        time::Month::June => "Jun",
        time::Month::July => "Jul",
        time::Month::August => "Aug",
        time::Month::September => "Sep",
        time::Month::October => "Oct",
        time::Month::November => "Nov",
        time::Month::December => "Dec",
    };
    alloc::format!(
        "{wday} {mon} {:2} {:02}:{:02}:{:02} {:04}",
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        dt.year()
    )
}

/// Streams all matching messages from a `.pst` / `.ost` archive into a `std::io::Write` `.mbox` sink (O(1) RAM).
#[cfg(feature = "std")]
pub fn pst_to_mbox<R: RimRead + ?Sized, W: std::io::Write>(
    src_io: &mut R,
    dst: &mut W,
    filter: &MailFilter,
) -> MailResult<ArchiveStats> {
    let mut reader = MapiStore::open(src_io)?;
    let mut stats = ArchiveStats::default();
    let mut seen_keys = alloc::collections::BTreeSet::new();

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
        let mut copied_in_folder = 0usize;
        for mid in nids {
            let summary = match reader.read_message_summary(mid) {
                Ok(s) => s,
                Err(_) if filter.skip_corrupted => {
                    stats.messages_failed += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if !filter.matches_summary(&summary) {
                stats.messages_skipped_filter += 1;
                continue;
            }
            if filter.deduplicate {
                let key = if let Some(imid) = summary.internet_message_id.as_deref()
                    && !imid.is_empty()
                {
                    alloc::format!("mid:{}", imid.trim())
                } else {
                    alloc::format!(
                        "sig:{}:{}:{}",
                        summary.subject,
                        summary.timestamp.unwrap_or(0),
                        summary.size
                    )
                };
                if !seen_keys.insert(key) {
                    stats.messages_skipped_duplicate += 1;
                    continue;
                }
            }
            let msg = match reader.read_message(mid) {
                Ok(m) => m,
                Err(_) if filter.skip_corrupted => {
                    stats.messages_failed += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let entry = format_mbox_entry(&msg);
            dst.write_all(&entry)?;
            stats.attachments_copied += msg.attachments.len();
            stats.messages_copied += 1;
            copied_in_folder += 1;
        }
        if copied_in_folder > 0 {
            stats.folders_processed += 1;
        }
    }
    dst.flush()?;
    Ok(stats)
}

/// Streams messages from a `std::io::BufRead` `.mbox` file directly into a `.pst` folder (O(1) RAM).
#[cfg(feature = "std")]
pub fn mbox_to_pst<B: std::io::BufRead, IO: RimIO + ?Sized>(
    src: &mut B,
    dst_io: &mut IO,
    folder_path: &str,
    append: bool,
    display_name: &str,
    crypt: CryptMethod,
) -> MailResult<ArchiveStats> {
    let mut writer = if append {
        MapiStoreMut::open_append(dst_io)?
    } else {
        MapiStoreMut::create(dst_io, display_name, crypt)?
    };
    let fnid = writer.ensure_folder_path(folder_path)?;
    let mut stats = ArchiveStats {
        folders_processed: 1,
        ..ArchiveStats::default()
    };
    let mut pending_rows = Vec::new();
    let mut unread_added = 0u32;

    let mut current: Option<Vec<u8>> = None;
    let mut line_buf = Vec::new();

    let flush_one = |raw: Vec<u8>,
                     w: &mut MapiStoreMut<'_, IO>,
                     rows: &mut Vec<crate::ltp::TcRow>,
                     unread: &mut u32,
                     st: &mut ArchiveStats|
     -> MailResult<()> {
        if raw.is_empty() {
            return Ok(());
        }
        let msg = parse_eml(&raw)?;
        let (_nid, row, is_unread) = w.add_message_deferred(fnid, &msg)?;
        if is_unread {
            *unread += 1;
        }
        st.attachments_copied += msg.attachments.len();
        st.messages_copied += 1;
        rows.push(row);
        if rows.len() >= 512 {
            let batch = core::mem::take(rows);
            w.commit_folder_rows(fnid, batch, *unread)?;
            *unread = 0;
        }
        Ok(())
    };

    loop {
        line_buf.clear();
        let n = src.read_until(b'\n', &mut line_buf)?;
        if n == 0 {
            break;
        }
        let line = line_buf
            .strip_suffix(b"\n")
            .unwrap_or(&line_buf)
            .strip_suffix(b"\r")
            .unwrap_or_else(|| line_buf.strip_suffix(b"\n").unwrap_or(&line_buf));

        if line.starts_with(b"From ") {
            if let Some(raw) = current.take() {
                flush_one(
                    raw,
                    &mut writer,
                    &mut pending_rows,
                    &mut unread_added,
                    &mut stats,
                )?;
            }
            current = Some(Vec::new());
            continue;
        }
        if let Some(ref mut buf) = current {
            let unescaped = if is_gt_from(line) { &line[1..] } else { line };
            buf.extend_from_slice(unescaped);
            buf.extend_from_slice(b"\r\n");
        }
    }

    if let Some(raw) = current.take() {
        flush_one(
            raw,
            &mut writer,
            &mut pending_rows,
            &mut unread_added,
            &mut stats,
        )?;
    }
    if !pending_rows.is_empty() {
        writer.commit_folder_rows(fnid, pending_rows, unread_added)?;
    }
    writer.flush()?;
    Ok(stats)
}

/// Verifies structural & RFC 5322 integrity of an `.mbox` stream, returning a [`crate::checker::CheckReport`].
#[cfg(feature = "std")]
pub fn check_mbox<B: std::io::BufRead>(src: &mut B) -> MailResult<crate::checker::CheckReport> {
    use crate::checker::{CheckFinding, CheckReport};

    let mut rep = CheckReport::default();
    let mut current: Option<Vec<u8>> = None;
    let mut line_buf = Vec::new();
    let mut msg_count = 0usize;
    let mut saw_any_non_empty = false;

    loop {
        line_buf.clear();
        let n = src.read_until(b'\n', &mut line_buf)?;
        if n == 0 {
            break;
        }
        let line = line_buf
            .strip_suffix(b"\n")
            .unwrap_or(&line_buf)
            .strip_suffix(b"\r")
            .unwrap_or_else(|| line_buf.strip_suffix(b"\n").unwrap_or(&line_buf));

        if !line.is_empty() {
            saw_any_non_empty = true;
        }
        if line.starts_with(b"From ") {
            if let Some(raw) = current.take()
                && !raw.is_empty()
                && parse_eml(&raw).is_err()
            {
                rep.push(CheckFinding::err(
                    "MBOX.PARSE",
                    "Failed to parse RFC 5322 message inside MBOX",
                ));
            }
            msg_count += 1;
            current = Some(Vec::new());
            continue;
        }
        if let Some(ref mut buf) = current {
            let unescaped = if is_gt_from(line) { &line[1..] } else { line };
            buf.extend_from_slice(unescaped);
            buf.extend_from_slice(b"\r\n");
        } else if saw_any_non_empty {
            rep.push(CheckFinding::err(
                "MBOX.PREAMBLE",
                "Non-empty content before first 'From ' separator line",
            ));
            break;
        }
    }

    if let Some(raw) = current.take()
        && !raw.is_empty()
        && parse_eml(&raw).is_err()
    {
        rep.push(CheckFinding::err(
            "MBOX.PARSE",
            "Failed to parse final RFC 5322 message inside MBOX",
        ));
    }

    if saw_any_non_empty && msg_count == 0 {
        rep.push(CheckFinding::err(
            "MBOX.EMPTY",
            "No 'From ' message separator found in non-empty MBOX",
        ));
    }
    Ok(rep)
}
