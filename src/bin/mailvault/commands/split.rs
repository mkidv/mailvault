// SPDX-License-Identifier: MIT

//! `mailvault split`: partition a PST/OST into multiple PST parts.

use std::path::Path;
use std::time::Instant;

use colored::Colorize;
use mailvault::prelude::*;

use crate::args::{FilterArgs, parse_human_size};
use crate::ui::format::print_banner;
use crate::ui::progress::create_spinner;
use crate::ui::table::print_split_table;

#[allow(clippy::too_many_arguments)]
pub fn run(
    src: &Path,
    out_dir: &Path,
    prefix: Option<&str>,
    overwrite: bool,
    by_size: Option<String>,
    by_year: bool,
    by_folder: bool,
    by_count: Option<usize>,
    filter: &FilterArgs,
    quiet: bool,
) -> MailResult<bool> {
    let t0 = Instant::now();
    print_banner(quiet);

    let effective_prefix = match prefix {
        Some(p) => p.to_string(),
        None => src
            .file_stem()
            .and_then(|s| s.to_str())
            .map(fs_io::sanitize_path_segment)
            .unwrap_or_else(|| String::from("archive")),
    };

    let strategy = if let Some(sz_str) = by_size {
        let bytes = parse_human_size(&sz_str)
            .map_err(|_| MailError::InvalidOperation("invalid --by-size value"))?;
        SplitStrategy::by_size(bytes)
    } else if by_year {
        SplitStrategy::by_year()
    } else if by_folder {
        SplitStrategy::by_folder()
    } else if let Some(c) = by_count {
        SplitStrategy::by_message_count(c)
    } else {
        SplitStrategy::by_year()
    };

    if !quiet {
        println!(
            "Splitting {} → {} ({:?})",
            src.display().to_string().cyan(),
            out_dir.display().to_string().cyan(),
            strategy
        );
    }

    let spinner = create_spinner("Splitting archive...", quiet);
    let mut src_io = fs_io::open_readonly(src)?;
    let stats = SplitJob::new(&mut src_io, strategy)
        .filter(filter.to_filter())
        .overwrite(overwrite)
        .run_to_dir(out_dir, &effective_prefix)?;
    spinner.finish_and_clear();

    if !quiet {
        println!();
        print_split_table(&effective_prefix, &stats, t0.elapsed());
    }
    Ok(true)
}
