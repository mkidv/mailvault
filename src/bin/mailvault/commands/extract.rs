// SPDX-License-Identifier: MIT

//! `mailvault extract`: extract matching attachments from a PST/OST into a directory.

use std::path::Path;
use std::time::Instant;

use colored::Colorize;
use mailvault::prelude::*;

use crate::args::FilterArgs;
use crate::ui::format::{format_duration, pretty_bytes, print_banner, sep_u64};
use crate::ui::progress::create_spinner;

pub fn run(src: &Path, out_dir: &Path, filter: &FilterArgs, quiet: bool) -> MailResult<bool> {
    let t0 = Instant::now();
    print_banner(quiet);
    if !quiet {
        println!(
            "Extracting attachments {} → {}",
            src.display().to_string().cyan(),
            out_dir.display().to_string().cyan()
        );
    }

    let spinner = create_spinner("Extracting attachments...", quiet);
    let mut src_io = fs_io::open_readonly(src)?;
    let stats = extract_attachments(&mut src_io, out_dir, &filter.to_filter())?;
    spinner.finish_and_clear();

    if !quiet {
        println!(
            "✨ Extracted {} attachments ({}) from {} messages in {}",
            sep_u64(stats.attachments_extracted as u64).green().bold(),
            pretty_bytes(stats.bytes_written).cyan(),
            sep_u64(stats.messages_scanned as u64),
            format_duration(t0.elapsed()).dimmed()
        );
    }
    Ok(true)
}
