// SPDX-License-Identifier: MIT

//! `EmlChecker`: RFC 5322 / MIME integrity verifier (`no_std + alloc`).

use super::{CheckFinding, CheckOptions, CheckReport, MailChecker};
use crate::eml::parse_eml;
use crate::error::MailResult;

/// RFC 5322 / MIME `.eml` integrity verifier.
pub struct EmlChecker<'a> {
    raw: &'a [u8],
}

impl<'a> EmlChecker<'a> {
    pub fn new(raw: &'a [u8]) -> Self {
        Self { raw }
    }

    fn check_headers(&self, rep: &mut CheckReport) {
        if self.raw.is_empty() {
            rep.push(CheckFinding::err("EML.EMPTY", "EML payload is empty"));
            return;
        }

        let header_end = find_header_end(self.raw).unwrap_or(self.raw.len());
        let header_block = &self.raw[..header_end];

        let mut valid_headers = 0usize;
        for raw_line in header_block.split(|&b| b == b'\n') {
            let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            if line.is_empty() {
                break;
            }
            // Folded continuation line (starts with SP or HTAB)
            if matches!(line[0], b' ' | b'\t') {
                if valid_headers == 0 {
                    rep.push(CheckFinding::err(
                        "EML.HEADERS",
                        "Unexpected folded continuation before first RFC 5322 header",
                    ));
                    return;
                }
                continue;
            }
            match line.iter().position(|&b| b == b':') {
                Some(colon) if colon > 0 && is_valid_header_name(&line[..colon]) => {
                    valid_headers += 1;
                }
                _ => {
                    rep.push(CheckFinding::err(
                        "EML.HEADERS",
                        "Malformed RFC 5322 header line (expected 'Field-Name: value')",
                    ));
                    return;
                }
            }
        }

        if valid_headers == 0 {
            rep.push(CheckFinding::err(
                "EML.HEADERS",
                "No valid RFC 5322 headers found",
            ));
        }
    }
}

impl MailChecker for EmlChecker<'_> {
    fn check(&mut self, opts: &CheckOptions) -> MailResult<CheckReport> {
        let mut rep = CheckReport::default();
        self.check_headers(&mut rep);

        if !rep.has_errors()
            && (opts.verify_messages || opts.verify_payloads)
            && parse_eml(self.raw).is_err()
        {
            rep.push(CheckFinding::err(
                "EML.PARSE",
                "Failed to decode RFC 5322 / MIME message body or attachments",
            ));
        }

        Ok(rep)
    }
}

fn find_header_end(raw: &[u8]) -> Option<usize> {
    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some(pos);
    }
    raw.windows(2).position(|w| w == b"\n\n")
}

fn is_valid_header_name(name: &[u8]) -> bool {
    name.iter().all(|&b| (33..=126).contains(&b) && b != b':')
}
