// SPDX-License-Identifier: MIT

//! `mailvault merge`: merge multiple PST/OST archives into one Unicode v23 PST.

use std::path::{Path, PathBuf};
use std::time::Instant;

use colored::Colorize;
use mailvault::prelude::*;

use crate::args::FilterArgs;
use crate::ui::format::print_banner;
use crate::ui::progress::create_folder_progress;
use crate::ui::table::print_archive_summary;

pub fn run(
    sources: &[PathBuf],
    output: &Path,
    append: bool,
    dry_run: bool,
    name: String,
    filter: &FilterArgs,
    quiet: bool,
) -> MailResult<bool> {
    let t0 = Instant::now();
    print_banner(quiet);
    if !quiet {
        println!(
            "Merging {} archives → {}",
            sources.len().to_string().bold(),
            output.display().to_string().cyan()
        );
    }

    let mut src_ios: Vec<ReadOnlyFileRimIO> = sources
        .iter()
        .map(fs_io::open_readonly)
        .collect::<MailResult<_>>()?;
    let pb = create_folder_progress("Merging", quiet);
    let on_prog = |p: &ArchiveProgress<'_>| {
        pb.set_length(p.total_folders as u64);
        pb.set_position(p.folders_done as u64);
        pb.set_message(format!(
            "{} ({} copied)",
            p.current_folder, p.messages_copied
        ));
    };

    let stats = if dry_run {
        let mut mem = SparseRimIO::new(1024 * 1024 * 1024);
        let mut job = MergeJob::new(&mut mem)
            .filter(filter.to_filter())
            .append(false)
            .display_name(name);
        for s in &mut src_ios {
            job = job.add_source(s);
        }
        job.run_with_progress(on_prog)?
    } else {
        let mut dst_io = if append && output.exists() {
            fs_io::open_rw(output)?
        } else {
            fs_io::create_rw(output)?
        };
        let mut job = MergeJob::new(&mut dst_io)
            .filter(filter.to_filter())
            .append(append)
            .display_name(name);
        for s in &mut src_ios {
            job = job.add_source(s);
        }
        job.run_with_progress(on_prog)?
    };
    pb.finish_and_clear();

    if !quiet {
        print_archive_summary("Merged", &stats, t0.elapsed(), dry_run);
    }
    Ok(true)
}
