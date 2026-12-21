// SPDX-License-Identifier: MIT

//! Human-readable byte size, integer, duration, and banner formatting.

use colored::Colorize;
use std::time::Duration;

/// Formats a byte count into a human-readable string (e.g. `512.00 MB`, `1.25 GB`).
pub fn pretty_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;

    if bytes >= TB {
        format!("{:.2} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// Formats an integer with space thousands separators (e.g. `12 450`).
pub fn sep_u64(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    let rem = s.len() % 3;
    let mut i = 0;
    if rem > 0 {
        out.push_str(&s[0..rem]);
        i = rem;
        if i < s.len() {
            out.push(' ');
        }
    }
    while i < s.len() {
        out.push_str(&s[i..i + 3]);
        i += 3;
        if i < s.len() {
            out.push(' ');
        }
    }
    out
}

/// Formats a duration concisely (e.g. `42 ms`, `1.45s`, `2m 10.3s`).
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 1.0 {
        format!("{:.0} ms", secs * 1000.0)
    } else if secs < 60.0 {
        format!("{secs:.2}s")
    } else {
        let mins = (secs / 60.0).floor() as u64;
        format!("{mins}m {:.1}s", secs - (mins as f64) * 60.0)
    }
}

/// Prints the standard MailVault banner when not in `--quiet` mode.
pub fn print_banner(quiet: bool) {
    if !quiet {
        println!(
            "{}",
            format!("🚀 MailVault — v{}", env!("CARGO_PKG_VERSION")).bold()
        );
    }
}
