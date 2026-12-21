// SPDX-License-Identifier: MIT

//! Pure-Rust RFC 5322 / MIME `.eml` parser producing `MapiMessage`.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::error::PstResult;
use crate::mapi::{MapiAttachment, MapiMessage, MapiRecipient, RecipientType};

/// Parses a raw RFC 5322 / MIME `.eml` byte slice into a `MapiMessage`.
pub fn parse_eml(raw: &[u8]) -> PstResult<MapiMessage> {
    let (header_bytes, body_bytes) = split_headers_body(raw);
    let headers = parse_headers(header_bytes);

    let mut msg = MapiMessage {
        transport_headers: Some(String::from_utf8_lossy(header_bytes).into_owned()),
        ..MapiMessage::default()
    };

    if let Some(subj) = get_header(&headers, "subject") {
        msg.subject = decode_rfc2047(subj);
    }

    if let Some(from) = get_header(&headers, "from") {
        let addrs = parse_address_list(from);
        if let Some((name, email)) = addrs.into_iter().next() {
            if !name.is_empty() {
                msg.sender_name = Some(name);
            }
            if !email.is_empty() {
                msg.sender_email = Some(email);
            }
        }
    }

    for (hdr_name, rtype) in [
        ("to", RecipientType::To),
        ("cc", RecipientType::Cc),
        ("bcc", RecipientType::Bcc),
    ] {
        for val in get_all_headers(&headers, hdr_name) {
            for (name, email) in parse_address_list(val) {
                msg.recipients.push(MapiRecipient::smtp(rtype, name, email));
            }
        }
    }

    if let Some(date_str) = get_header(&headers, "date")
        && let Some(ts) = parse_rfc2822_date(date_str)
    {
        msg.delivery_time = Some(ts);
        msg.submit_time = Some(ts);
    }

    if let Some(mid) = get_header(&headers, "message-id") {
        msg.internet_message_id = Some(mid.trim().to_string());
    }
    if let Some(irt) = get_header(&headers, "in-reply-to") {
        msg.in_reply_to = Some(irt.trim().to_string());
    }

    parse_mime_entity(&headers, body_bytes, &mut msg);

    Ok(msg)
}

fn split_headers_body(raw: &[u8]) -> (&[u8], &[u8]) {
    // Look for \r\n\r\n or \n\n
    for i in 0..raw.len() {
        if i + 3 < raw.len() && &raw[i..i + 4] == b"\r\n\r\n" {
            return (&raw[..i], &raw[i + 4..]);
        }
        if i + 1 < raw.len() && &raw[i..i + 2] == b"\n\n" {
            return (&raw[..i], &raw[i + 2..]);
        }
    }
    (raw, &[])
}

fn parse_headers(raw: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(raw);
    let mut headers: Vec<(String, String)> = Vec::new();

    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if (line.starts_with(' ') || line.starts_with('\t')) && !headers.is_empty() {
            let last = headers.last_mut().unwrap();
            last.1.push(' ');
            last.1.push_str(line.trim());
        } else if let Some(colon) = line.find(':') {
            let name = line[..colon].trim().to_ascii_lowercase();
            let value = line[colon + 1..].trim().to_string();
            headers.push((name, value));
        }
    }
    headers
}

fn get_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn get_all_headers<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .collect()
}

fn parse_mime_entity(headers: &[(String, String)], body: &[u8], msg: &mut MapiMessage) {
    let ct_raw = get_header(headers, "content-type").unwrap_or("text/plain; charset=utf-8");
    let (mime_type, ct_params) = parse_header_params(ct_raw);
    let mime_lower = mime_type.to_ascii_lowercase();

    if mime_lower.starts_with("multipart/")
        && let Some(boundary) = ct_params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("boundary"))
            .map(|(_, v)| v.as_str())
    {
        for part in split_multipart(body, boundary) {
            let (p_hdr_bytes, p_body) = split_headers_body(part);
            let p_hdrs = parse_headers(p_hdr_bytes);
            parse_mime_entity(&p_hdrs, p_body, msg);
        }
        return;
    }

    let cte = get_header(headers, "content-transfer-encoding")
        .unwrap_or("7bit")
        .trim()
        .to_ascii_lowercase();
    let decoded = match cte.as_str() {
        "base64" => decode_base64(body),
        "quoted-printable" => decode_quoted_printable(body),
        _ => body.to_vec(),
    };

    let cd_raw = get_header(headers, "content-disposition").unwrap_or("");
    let (cd_type, cd_params) = parse_header_params(cd_raw);
    let cd_lower = cd_type.to_ascii_lowercase();

    let filename = cd_params
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("filename*"))
        .map(|(_, v)| decode_rfc2231(v))
        .or_else(|| {
            cd_params
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("filename"))
                .map(|(_, v)| decode_rfc2047(v))
        })
        .or_else(|| {
            ct_params
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("name*"))
                .map(|(_, v)| decode_rfc2231(v))
        })
        .or_else(|| {
            ct_params
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("name"))
                .map(|(_, v)| decode_rfc2047(v))
        });

    let content_id = get_header(headers, "content-id").map(|s| {
        s.trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_string()
    });

    let is_attachment = cd_lower == "attachment"
        || filename.is_some()
        || (!mime_lower.starts_with("text/plain") && !mime_lower.starts_with("text/html"));

    if is_attachment {
        let fname = filename.unwrap_or_else(|| {
            let ext = mime_lower.split('/').nth(1).unwrap_or("bin");
            alloc::format!("attachment.{ext}")
        });
        msg.attachments.push(MapiAttachment {
            filename: fname,
            mime_type: mime_lower,
            content_id,
            data: decoded,
            embedded_message: None,
        });
    } else {
        let charset = ct_params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("charset"))
            .map(|(_, v)| v.to_ascii_lowercase())
            .unwrap_or_else(|| String::from("utf-8"));
        let text = decode_charset(&decoded, &charset);
        if mime_lower == "text/html" {
            if msg.body_html.is_none() {
                msg.body_html = Some(text);
            }
        } else if msg.body_plain.is_none() {
            msg.body_plain = Some(text);
        }
    }
}

fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delim = alloc::format!("--{boundary}");
    let delim_bytes = delim.as_bytes();
    let mut parts = Vec::new();
    let mut positions = Vec::new();

    let mut i = 0;
    while i + delim_bytes.len() <= body.len() {
        if &body[i..i + delim_bytes.len()] == delim_bytes {
            positions.push(i);
            i += delim_bytes.len();
        } else {
            i += 1;
        }
    }

    for w in positions.windows(2) {
        let mut start = w[0] + delim_bytes.len();
        // Check closing "--"
        if body.get(start..start + 2) == Some(b"--") {
            break;
        }
        // Skip CRLF or LF after boundary
        if body.get(start..start + 2) == Some(b"\r\n") {
            start += 2;
        } else if body.get(start) == Some(&b'\n') {
            start += 1;
        }
        let mut end = w[1];
        if end >= 2 && &body[end - 2..end] == b"\r\n" {
            end -= 2;
        } else if end >= 1 && body[end - 1] == b'\n' {
            end -= 1;
        }
        if start <= end {
            parts.push(&body[start..end]);
        }
    }
    parts
}

fn parse_header_params(raw: &str) -> (String, Vec<(String, String)>) {
    let mut parts = raw.split(';');
    let main = parts.next().unwrap_or("").trim().to_string();
    let mut params = Vec::new();
    for p in parts {
        if let Some(eq) = p.find('=') {
            let k = p[..eq].trim().to_string();
            let v = p[eq + 1..].trim().trim_matches('"').to_string();
            params.push((k, v));
        }
    }
    (main, params)
}

fn parse_address_list(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    // Split on commas outside quotes
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in raw.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            ',' if !in_quotes => {
                if let Some(pair) = parse_single_address(&current) {
                    out.push(pair);
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if let Some(pair) = parse_single_address(&current) {
        out.push(pair);
    }
    out
}

fn parse_single_address(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let (Some(lt), Some(gt)) = (s.find('<'), s.rfind('>'))
        && lt < gt
    {
        let name = decode_rfc2047(s[..lt].trim().trim_matches('"'));
        let email = s[lt + 1..gt].trim().to_string();
        return Some((name, email));
    }
    Some((String::new(), s.to_string()))
}

/// Decodes RFC 2047 encoded-words (`=?charset?B|Q?text?=`).
pub fn decode_rfc2047(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("=?") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(q1) = after_start.find('?') else {
            out.push_str("=?");
            rest = after_start;
            continue;
        };
        let charset = &after_start[..q1];
        let after_cs = &after_start[q1 + 1..];
        let Some(q2) = after_cs.find('?') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let encoding = &after_cs[..q2];
        let after_enc = &after_cs[q2 + 1..];
        let Some(end) = after_enc.find("?=") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let payload = &after_enc[..end];
        let bytes = if encoding.eq_ignore_ascii_case("B") {
            decode_base64(payload.as_bytes())
        } else if encoding.eq_ignore_ascii_case("Q") {
            let replaced = payload.replace('_', " ");
            decode_quoted_printable(replaced.as_bytes())
        } else {
            payload.as_bytes().to_vec()
        };
        out.push_str(&decode_charset(&bytes, &charset.to_ascii_lowercase()));
        rest = &after_enc[end + 2..];
        // Collapse whitespace between adjacent encoded-words per RFC 2047 §6.2
        if rest.trim_start().starts_with("=?") {
            rest = rest.trim_start();
        }
    }
    out.push_str(rest);
    out
}

/// Decodes RFC 2231 extended parameter value (`charset'lang'percent-encoded`).
pub fn decode_rfc2231(input: &str) -> String {
    let mut parts = input.splitn(3, '\'');
    let charset = parts.next().unwrap_or("utf-8").to_ascii_lowercase();
    let _lang = parts.next();
    let Some(encoded) = parts.next() else {
        return decode_rfc2047(input);
    };
    let mut bytes = Vec::with_capacity(encoded.len());
    let raw = encoded.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let (Some(h), Some(l)) = (hex_val(raw[i + 1]), hex_val(raw[i + 2]))
        {
            bytes.push((h << 4) | l);
            i += 3;
            continue;
        }
        bytes.push(raw[i]);
        i += 1;
    }
    decode_charset(&bytes, &charset)
}

/// Windows-1252 `0x80..=0x9F` codepoint mapping.
const WIN1252_HIGH: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
];

fn decode_charset(bytes: &[u8], charset: &str) -> String {
    if charset.contains("utf-8") || charset.contains("utf8") || charset.contains("ascii") {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        // Windows-1252 / ISO-8859-1 superset
        bytes
            .iter()
            .map(|&b| {
                if (0x80..=0x9F).contains(&b) {
                    WIN1252_HIGH[(b - 0x80) as usize]
                } else {
                    b as char
                }
            })
            .collect()
    }
}

/// Decodes standard Base64 (ignoring whitespace).
pub fn decode_base64(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;

    for &b in input {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue, // skip CR, LF, spaces
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    out
}

/// Decodes MIME Quoted-Printable.
pub fn decode_quoted_printable(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'=' {
            if i + 2 < input.len() && input[i + 1] == b'\r' && input[i + 2] == b'\n' {
                i += 3; // soft line break
                continue;
            }
            if i + 1 < input.len() && input[i + 1] == b'\n' {
                i += 2; // soft line break
                continue;
            }
            if i + 2 < input.len()
                && let (Some(h), Some(l)) = (hex_val(input[i + 1]), hex_val(input[i + 2]))
            {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses an RFC 2822 / RFC 5322 `Date` header into a UTC Unix timestamp (seconds).
pub fn parse_rfc2822_date(s: &str) -> Option<i64> {
    // Strip optional weekday "Mon, "
    let s = match s.find(',') {
        Some(pos) => s[pos + 1..].trim(),
        None => s.trim(),
    };
    let tokens: Vec<&str> = s.split_whitespace().collect();
    if tokens.len() < 4 {
        return None;
    }
    let day: u8 = tokens[0].parse().ok()?;
    let month: u8 = match tokens[1].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let mut year: i32 = tokens[2].parse().ok()?;
    if year < 100 {
        year += if year >= 70 { 1900 } else { 2000 };
    }
    let time_parts: Vec<&str> = tokens[3].split(':').collect();
    if time_parts.len() < 2 {
        return None;
    }
    let hour: u8 = time_parts[0].parse().ok()?;
    let minute: u8 = time_parts[1].parse().ok()?;
    let second: u8 = time_parts.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);

    let tz_offset_secs: i64 = tokens.get(4).map(|tz| parse_tz_offset(tz)).unwrap_or(0);

    let month_enum = time::Month::try_from(month).ok()?;
    let date = time::Date::from_calendar_date(year, month_enum, day).ok()?;
    let t = time::Time::from_hms(hour, minute, second).ok()?;
    let dt = date.with_time(t).assume_utc();
    Some(dt.unix_timestamp() - tz_offset_secs)
}

fn parse_tz_offset(tz: &str) -> i64 {
    let tz = tz.trim_matches(|c| c == '(' || c == ')');
    if tz.len() == 5 && (tz.starts_with('+') || tz.starts_with('-')) {
        let sign = if tz.starts_with('-') { -1i64 } else { 1i64 };
        let hh: i64 = tz[1..3].parse().unwrap_or(0);
        let mm: i64 = tz[3..5].parse().unwrap_or(0);
        return sign * (hh * 3600 + mm * 60);
    }
    match tz.to_ascii_uppercase().as_str() {
        "UTC" | "GMT" | "UT" | "Z" => 0,
        "CET" => 3600,
        "CEST" => 7200,
        "EST" => -5 * 3600,
        "EDT" => -4 * 3600,
        "CST" => -6 * 3600,
        "CDT" => -5 * 3600,
        "MST" => -7 * 3600,
        "MDT" => -6 * 3600,
        "PST" => -8 * 3600,
        "PDT" => -7 * 3600,
        _ => 0,
    }
}
