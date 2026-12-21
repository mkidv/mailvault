// SPDX-License-Identifier: MIT

//! `MboxChecker`: RFC 4155 `.mbox` structural and RFC 5322 integrity verifier.

use alloc::vec::Vec;
use std::io::BufRead;

use super::{CheckFinding, CheckOptions, CheckReport, MailChecker};
use crate::eml::parse_eml;
use crate::error::MailResult;

/// RFC 4155 `.mbox` integrity verifier over any `BufRead` stream.
pub struct MboxChecker<'a, B: BufRead + ?Sized> {
    src: &'a mut B,
}

impl<'a, B: BufRead + ?Sized> MboxChecker<'a, B> {
    pub fn new(src: &'a mut B) -> Self {
        Self { src }
    }
}

impl<B: BufRead + ?Sized> MailChecker for MboxChecker<'_, B> {
    fn check(&mut self, opts: &CheckOptions) -> MailResult<CheckReport> {
        let mut rep = CheckReport::default();
        let mut current: Option<Vec<u8>> = None;
        let mut line_buf = Vec::new();
        let mut msg_count = 0usize;
        let mut saw_any_non_empty = false;
        let parse_messages = opts.verify_messages || opts.verify_payloads;

        loop {
            line_buf.clear();
            let n = self.src.read_until(b'\n', &mut line_buf)?;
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
                if parse_messages
                    && let Some(raw) = current.take()
                    && !raw.is_empty()
                    && parse_eml(&raw).is_err()
                {
                    rep.push(CheckFinding::err(
                        "MBOX.PARSE",
                        "Failed to parse RFC 5322 message inside MBOX",
                    ));
                }
                msg_count += 1;
                current = if parse_messages {
                    Some(Vec::new())
                } else {
                    None
                };
                continue;
            }
            if parse_messages {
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
            } else if msg_count == 0 && saw_any_non_empty {
                rep.push(CheckFinding::err(
                    "MBOX.PREAMBLE",
                    "Non-empty content before first 'From ' separator line",
                ));
                break;
            }
        }

        if parse_messages
            && let Some(raw) = current.take()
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
}

fn is_gt_from(line: &[u8]) -> bool {
    let stripped = line.iter().skip_while(|&&b| b == b'>');
    let rest: &[u8] = &line[line.len() - stripped.count()..];
    rest.len() < line.len() && rest.starts_with(b"From ")
}
