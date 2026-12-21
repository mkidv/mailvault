// SPDX-License-Identifier: MIT

//! Pure-Rust RFC 5322 / MIME `.eml` serializer from `MapiMessage`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::mapi::{MapiMessage, RecipientType};

/// Serializes a `MapiMessage` into a valid RFC 5322 / MIME `.eml` byte buffer.
pub fn write_eml(msg: &MapiMessage) -> Vec<u8> {
    let mut out = String::new();

    // From
    if let Some(email) = &msg.sender_email {
        if let Some(name) = &msg.sender_name
            && !name.is_empty()
            && name != email
        {
            out.push_str(&format!(
                "From: {} <{}>\r\n",
                encode_header_value(name),
                email
            ));
        } else {
            out.push_str(&format!("From: <{email}>\r\n"));
        }
    } else if let Some(name) = &msg.sender_name {
        out.push_str(&format!("From: {}\r\n", encode_header_value(name)));
    }

    // To / Cc / Bcc
    for (hdr, rtype) in [
        ("To", RecipientType::To),
        ("Cc", RecipientType::Cc),
        ("Bcc", RecipientType::Bcc),
    ] {
        let list: Vec<String> = msg
            .recipients
            .iter()
            .filter(|r| r.recipient_type == rtype)
            .map(|r| {
                if !r.display_name.is_empty() && r.display_name != r.email_address {
                    format!(
                        "{} <{}>",
                        encode_header_value(&r.display_name),
                        r.email_address
                    )
                } else {
                    format!("<{}>", r.email_address)
                }
            })
            .collect();
        if !list.is_empty() {
            out.push_str(&format!("{hdr}: {}\r\n", list.join(", ")));
        }
    }

    // Subject
    out.push_str(&format!(
        "Subject: {}\r\n",
        encode_header_value(&msg.subject)
    ));

    // Date
    if let Some(ts) = msg.timestamp()
        && let Some(date_str) = format_rfc2822_date(ts)
    {
        out.push_str(&format!("Date: {date_str}\r\n"));
    }

    // Message-ID / In-Reply-To
    if let Some(mid) = &msg.internet_message_id {
        out.push_str(&format!("Message-ID: {mid}\r\n"));
    }
    if let Some(irt) = &msg.in_reply_to {
        out.push_str(&format!("In-Reply-To: {irt}\r\n"));
    }

    out.push_str("MIME-Version: 1.0\r\n");

    let has_attachments = !msg.attachments.is_empty();
    let has_plain = msg.body_plain.is_some();
    let has_html = msg.body_html.is_some();

    if has_attachments {
        let mixed_boundary = "----=_RimFsPst_Mixed_001";
        out.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=\"{mixed_boundary}\"\r\n\r\n"
        ));

        // Body part
        out.push_str(&format!("--{mixed_boundary}\r\n"));
        write_body_part(&mut out, msg, has_plain, has_html);
        out.push_str("\r\n");

        // Attachments
        for att in &msg.attachments {
            out.push_str(&format!("--{mixed_boundary}\r\n"));
            let encoded_name = encode_header_value(&att.filename);
            out.push_str(&format!(
                "Content-Type: {}; name=\"{encoded_name}\"\r\n",
                att.mime_type
            ));
            out.push_str("Content-Transfer-Encoding: base64\r\n");
            if let Some(cid) = &att.content_id {
                out.push_str(&format!("Content-ID: <{cid}>\r\n"));
                out.push_str(&format!(
                    "Content-Disposition: inline; filename=\"{encoded_name}\"\r\n\r\n"
                ));
            } else {
                out.push_str(&format!(
                    "Content-Disposition: attachment; filename=\"{encoded_name}\"\r\n\r\n"
                ));
            }
            if let Some(emb) = &att.embedded_message {
                let emb_bytes = write_eml(emb);
                out.push_str(&encode_base64_wrapped(&emb_bytes));
            } else {
                out.push_str(&encode_base64_wrapped(&att.data));
            }
            out.push_str("\r\n");
        }

        out.push_str(&format!("--{mixed_boundary}--\r\n"));
    } else {
        write_body_part(&mut out, msg, has_plain, has_html);
    }

    out.into_bytes()
}

fn write_body_part(out: &mut String, msg: &MapiMessage, has_plain: bool, has_html: bool) {
    if has_plain && has_html {
        let alt_boundary = "----=_RimFsPst_Alt_002";
        out.push_str(&format!(
            "Content-Type: multipart/alternative; boundary=\"{alt_boundary}\"\r\n\r\n"
        ));
        out.push_str(&format!("--{alt_boundary}\r\n"));
        out.push_str("Content-Type: text/plain; charset=\"utf-8\"\r\n");
        out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        out.push_str(&encode_base64_wrapped(
            msg.body_plain.as_deref().unwrap_or("").as_bytes(),
        ));
        out.push_str("\r\n");

        out.push_str(&format!("--{alt_boundary}\r\n"));
        out.push_str("Content-Type: text/html; charset=\"utf-8\"\r\n");
        out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        out.push_str(&encode_base64_wrapped(
            msg.body_html.as_deref().unwrap_or("").as_bytes(),
        ));
        out.push_str("\r\n");
        out.push_str(&format!("--{alt_boundary}--\r\n"));
    } else if has_html {
        out.push_str("Content-Type: text/html; charset=\"utf-8\"\r\n");
        out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        out.push_str(&encode_base64_wrapped(
            msg.body_html.as_deref().unwrap_or("").as_bytes(),
        ));
        out.push_str("\r\n");
    } else {
        out.push_str("Content-Type: text/plain; charset=\"utf-8\"\r\n");
        out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        out.push_str(&encode_base64_wrapped(
            msg.body_plain.as_deref().unwrap_or("").as_bytes(),
        ));
        out.push_str("\r\n");
    }
}

/// Encodes a header value using RFC 2047 UTF-8 Base64 if it contains non-ASCII characters.
fn encode_header_value(s: &str) -> String {
    if s.is_ascii() && !s.contains('\r') && !s.contains('\n') {
        String::from(s)
    } else {
        format!("=?UTF-8?B?{}?=", encode_base64_single_line(s.as_bytes()))
    }
}

const B64_CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes bytes to single-line Base64.
pub fn encode_base64_single_line(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_CHARS[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_CHARS[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_CHARS[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_CHARS[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Encodes bytes to Base64 wrapped at 76 characters per line with CRLF.
pub fn encode_base64_wrapped(data: &[u8]) -> String {
    let raw = encode_base64_single_line(data);
    let mut out = String::with_capacity(raw.len() + (raw.len() / 76) * 2);
    for (i, chunk) in raw.as_bytes().chunks(76).enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        out.push_str(core::str::from_utf8(chunk).unwrap_or(""));
    }
    out
}

fn format_rfc2822_date(unix_secs: i64) -> Option<String> {
    let dt = time::OffsetDateTime::from_unix_timestamp(unix_secs).ok()?;
    let wday = match dt.weekday() {
        time::Weekday::Monday => "Mon",
        time::Weekday::Tuesday => "Tue",
        time::Weekday::Wednesday => "Wed",
        time::Weekday::Thursday => "Thu",
        time::Weekday::Friday => "Fri",
        time::Weekday::Saturday => "Sat",
        time::Weekday::Sunday => "Sun",
    };
    let month = match dt.month() {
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
    Some(format!(
        "{wday}, {:02} {month} {:04} {:02}:{:02}:{:02} +0000",
        dt.day(),
        dt.year(),
        dt.hour(),
        dt.minute(),
        dt.second()
    ))
}
