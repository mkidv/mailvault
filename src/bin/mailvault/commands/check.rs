// SPDX-License-Identifier: MIT

//! `mailvault check`: verify structural & CRC-32 integrity of PST, OST, MBOX, or Maildir.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::time::Instant;

use colored::Colorize;
use mailvault::prelude::*;

use crate::ui::badge::{format_name_badge, severity_badge};
use crate::ui::format::format_duration;
use crate::ui::progress::create_spinner;

pub fn run(file: &Path, fast: bool, quiet: bool) -> MailResult<bool> {
    let t0 = Instant::now();
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let format_label = if file.is_dir() {
        "Maildir"
    } else if ext == "mbox" {
        "MBOX"
    } else if ext == "ost" {
        "OST"
    } else {
        "PST"
    };

    if !quiet {
        println!(
            "{} {} ({})",
            "🔍 Checking archive:".bold(),
            file.display().to_string().cyan(),
            format_name_badge(format_label)
        );
    }

    let spinner = create_spinner("Verifying structure & checksums...", quiet);
    let rep = if file.is_dir() {
        check_maildir(file)?
    } else if ext == "mbox" {
        let mut r = BufReader::new(File::open(file)?);
        check_mbox(&mut r)?
    } else {
        let mut io = fs_io::open_readonly(file)?;
        let mut checker = PstChecker::new(&mut io);
        let opts = if fast {
            PstCheckerOptions::fast()
        } else {
            PstCheckerOptions::full()
        };
        checker.check(&opts)?
    };
    spinner.finish_and_clear();

    for f in &rep.findings {
        println!(
            "  [{}] {} — {}",
            severity_badge(f.severity),
            f.code.bold(),
            f.message
        );
    }

    if rep.has_errors() {
        println!(
            "❌ Check failed: {} errors, {} warnings ({})",
            rep.error_count().to_string().red().bold(),
            rep.warning_count(),
            format_duration(t0.elapsed()).dimmed()
        );
    } else if rep.warning_count() > 0 {
        println!(
            "⚠️  Check passed with {} warnings ({})",
            rep.warning_count().to_string().yellow().bold(),
            format_duration(t0.elapsed()).dimmed()
        );
    } else {
        println!(
            "✅ Archive is clean (0 errors, 0 warnings in {})",
            format_duration(t0.elapsed()).cyan()
        );
    }

    Ok(!rep.has_errors())
}
