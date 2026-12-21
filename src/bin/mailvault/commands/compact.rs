// SPDX-License-Identifier: MIT

//! `mailvault compact`: compact (and optionally deduplicate) a PST/OST into a fresh PST.

use std::path::Path;
use std::time::Instant;

use colored::Colorize;
use mailvault::prelude::*;

use crate::args::FilterArgs;
use crate::ui::format::{pretty_bytes, print_banner};
use crate::ui::progress::create_folder_progress;
use crate::ui::table::print_archive_summary;

pub fn run(
    src: &Path,
    output: &Path,
    overwrite: bool,
    dry_run: bool,
    filter: &FilterArgs,
    quiet: bool,
) -> MailResult<bool> {
    if !dry_run {
        fs_io::ensure_safe_output(&[src], output, overwrite)?;
    }
    let t0 = Instant::now();
    print_banner(quiet);
    let in_size = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
    if !quiet {
        println!(
            "Compacting {} ({}) → {}",
            src.display().to_string().cyan(),
            pretty_bytes(in_size).dimmed(),
            output.display().to_string().cyan()
        );
    }

    let mut src_io = fs_io::open_readonly(src)?;
    let pb = create_folder_progress("Compacting", quiet);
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
        CompactJob::new(&mut src_io, &mut mem)
            .filter(filter.to_filter())
            .run_with_progress(on_prog)?
    } else {
        let (staged, mut dst_io) = fs_io::StagedFile::create(output, overwrite)?;
        let stats = CompactJob::new(&mut src_io, &mut dst_io)
            .filter(filter.to_filter())
            .run_with_progress(on_prog)?;
        drop(dst_io);
        staged.commit()?;
        stats
    };
    pb.finish_and_clear();

    if !quiet {
        print_archive_summary("Compacted", &stats, t0.elapsed(), dry_run);
        if !dry_run && let Ok(meta) = std::fs::metadata(output) {
            let out_size = meta.len();
            if in_size > 0 {
                let pct = 100.0 * (1.0 - (out_size as f64 / in_size as f64));
                println!(
                    "  Size              : {} → {} ({:+.1}%)",
                    pretty_bytes(in_size).dimmed(),
                    pretty_bytes(out_size).cyan().bold(),
                    -pct
                );
            }
        }
    }
    Ok(true)
}
