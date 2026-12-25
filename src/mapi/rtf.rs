// SPDX-License-Identifier: MIT

//! `[MS-OXRTFCP]` LZFu Compressed RTF decompressor and encapsulated HTML extractor.

use alloc::string::String;
use alloc::vec::Vec;

use crate::error::{PstError, PstResult};

const MAGIC_UNCOMPRESSED: u32 = 0x414C_454D; // "MELA"
const MAGIC_COMPRESSED: u32 = 0x7546_5A4C; // "LZFu"

/// `[MS-OXRTFCP] §2.1.3.1.1` 207-byte pre-populated LZFu dictionary.
const INIT_DICT: &[u8; 207] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

/// Maximum decompressed RTF size allowed from a single `PR_RTF_COMPRESSED` payload (64 MiB).
const MAX_RTF_DECOMPRESSED: usize = 64 * 1024 * 1024;

/// Decompresses a `[MS-OXRTFCP]` `PR_RTF_COMPRESSED` payload into raw RTF bytes.
pub fn decompress_rtf(input: &[u8]) -> PstResult<Vec<u8>> {
    if input.len() < 16 {
        return Err(PstError::Corrupted("PR_RTF_COMPRESSED header too short"));
    }
    let comp_size = u32::from_le_bytes(input[0..4].try_into().unwrap()) as usize;
    let raw_size = u32::from_le_bytes(input[4..8].try_into().unwrap()) as usize;
    let comp_type = u32::from_le_bytes(input[8..12].try_into().unwrap());
    // bytes 12..16 = CRC

    let payload_end = comp_size.saturating_add(4).min(input.len());
    if payload_end < 16 {
        return Err(PstError::Corrupted("PR_RTF_COMPRESSED compSize < 12"));
    }
    let payload = &input[16..payload_end];

    match comp_type {
        MAGIC_UNCOMPRESSED => {
            let take = raw_size.min(payload.len()).min(MAX_RTF_DECOMPRESSED);
            Ok(payload[..take].to_vec())
        }
        MAGIC_COMPRESSED => {
            let mut dict = [0u8; 4096];
            dict[..INIT_DICT.len()].copy_from_slice(INIT_DICT);
            let mut write_pos = INIT_DICT.len();
            let mut out = Vec::with_capacity(raw_size.min(1024 * 1024));
            let mut pos = 0usize;

            while pos < payload.len() {
                let flags = payload[pos];
                pos += 1;
                for bit in 0..8 {
                    if pos >= payload.len() {
                        break;
                    }
                    if (flags & (1 << bit)) == 0 {
                        // Literal byte
                        let b = payload[pos];
                        pos += 1;
                        if out.len() >= MAX_RTF_DECOMPRESSED {
                            return Err(PstError::Corrupted(
                                "PR_RTF_COMPRESSED exceeds maximum decompressed size",
                            ));
                        }
                        out.push(b);
                        dict[write_pos] = b;
                        write_pos = (write_pos + 1) & 0x0FFF;
                    } else {
                        // 2-byte dictionary reference
                        if pos + 1 >= payload.len() {
                            break;
                        }
                        let b0 = payload[pos] as usize;
                        let b1 = payload[pos + 1] as usize;
                        pos += 2;
                        let offset = (b0 << 4) | (b1 >> 4);
                        let length = (b1 & 0x0F) + 2;
                        if offset == write_pos {
                            // End-of-stream marker
                            return Ok(out);
                        }
                        if out.len().saturating_add(length) > MAX_RTF_DECOMPRESSED {
                            return Err(PstError::Corrupted(
                                "PR_RTF_COMPRESSED exceeds maximum decompressed size",
                            ));
                        }
                        for i in 0..length {
                            let b = dict[(offset + i) & 0x0FFF];
                            out.push(b);
                            dict[write_pos] = b;
                            write_pos = (write_pos + 1) & 0x0FFF;
                        }
                    }
                }
            }
            Ok(out)
        }
        _ => Err(PstError::Corrupted("unknown PR_RTF_COMPRESSED magic")),
    }
}

/// Extracts encapsulated HTML from a `\fromhtml1` RTF stream (common in Exchange/Outlook).
pub fn extract_html_from_rtf(rtf: &[u8]) -> Option<String> {
    let text = core::str::from_utf8(rtf).ok()?;
    if !text.contains("\\fromhtml") {
        return None;
    }

    let bytes = rtf;
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0usize;
    let mut in_htmltag = false;
    let mut in_htmlrtf = false;
    let mut brace_depth = 0usize;
    let mut htmltag_depth = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                brace_depth += 1;
                if bytes[i..].starts_with(b"{\\*\\htmltag") {
                    in_htmltag = true;
                    htmltag_depth = brace_depth;
                    i += 11;
                    // Skip numeric tag parameter and optional single space
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i < bytes.len() && bytes[i] == b' ' {
                        i += 1;
                    }
                    continue;
                }
                i += 1;
            }
            b'}' => {
                if in_htmltag && brace_depth == htmltag_depth {
                    in_htmltag = false;
                }
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            b'\\' => {
                if i + 1 >= bytes.len() {
                    break;
                }
                let next = bytes[i + 1];
                if next == b'\''
                    && i + 3 < bytes.len()
                    && let (Some(h), Some(l)) = (hex_nibble(bytes[i + 2]), hex_nibble(bytes[i + 3]))
                {
                    if !in_htmlrtf || in_htmltag {
                        out.push((h << 4) | l);
                    }
                    i += 4;
                    continue;
                }
                if next == b'{' || next == b'}' || next == b'\\' {
                    if !in_htmlrtf || in_htmltag {
                        out.push(next);
                    }
                    i += 2;
                    continue;
                }
                // Parse control word
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
                    end += 1;
                }
                let word = &bytes[start..end];
                // Optional signed numeric parameter
                let param_start = end;
                if end < bytes.len() && (bytes[end] == b'-' || bytes[end].is_ascii_digit()) {
                    end += 1;
                    while end < bytes.len() && bytes[end].is_ascii_digit() {
                        end += 1;
                    }
                }
                let param = &bytes[param_start..end];
                if end < bytes.len() && bytes[end] == b' ' {
                    end += 1;
                }

                if word == b"htmlrtf" {
                    in_htmlrtf = param != b"0";
                } else if !in_htmlrtf || in_htmltag {
                    if word == b"par" || word == b"line" {
                        out.extend_from_slice(b"\r\n");
                    } else if word == b"tab" {
                        out.push(b'\t');
                    }
                }
                i = end;
            }
            b'\r' | b'\n' => {
                i += 1;
            }
            b => {
                if (!in_htmlrtf && brace_depth <= 1) || in_htmltag {
                    out.push(b);
                }
                i += 1;
            }
        }
    }

    if out.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&out).into_owned())
    }
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_uncompressed_mela_rtf_and_html_extract() {
        let rtf = br"{\rtf1\ansi\fromhtml1 {\*\htmltag19 <p>}Hello{\*\htmltag27 </p>}}";
        let mut buf = Vec::new();
        buf.extend_from_slice(&((rtf.len() + 12) as u32).to_le_bytes());
        buf.extend_from_slice(&(rtf.len() as u32).to_le_bytes());
        buf.extend_from_slice(&MAGIC_UNCOMPRESSED.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(rtf);

        let decompressed = decompress_rtf(&buf).unwrap();
        assert_eq!(decompressed, rtf);
        let html = extract_html_from_rtf(&decompressed).unwrap();
        assert!(html.contains("<p>Hello</p>"), "extracted html: {html}");
    }
}
