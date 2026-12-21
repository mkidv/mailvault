// SPDX-License-Identifier: MIT

//! `mailvault archive`: stream messages from a PST/OST into a Unicode v23 PST.

use std::path::Path;
use std::time::Instant;

use colored::Colorize;
use mailvault::prelude::*;

use crate::args::FilterArgs;
use crate::ui::format::print_banner;
use crate::ui::progress::create_folder_progress;
use crate::ui::table::print_archive_summary;

#[allow(clippy::too_many_arguments)]
pub fn run(
    src: &Path,
    dst: &Path,
    append: bool,
    overwrite: bool,
    dry_run: bool,
    name: String,
    filter: &FilterArgs,
    quiet: bool,
) -> MailResult<bool> {
    if !dry_run {
        if fs_io::is_same_file(src, dst) {
            return Err(MailError::InvalidOperation(
                "destination path cannot be the same file as source",
            ));
        }
        if !append {
            fs_io::ensure_safe_output(&[src], dst, overwrite)?;
        }
    }
    let t0 = Instant::now();
    print_banner(quiet);
    if !quiet {
        println!(
            "Archiving {} → {}",
            src.display().to_string().cyan(),
            dst.display().to_string().cyan()
        );
    }

    let mut src_io = fs_io::open_readonly(src)?;
    let pb = create_folder_progress("Archiving", quiet);
    let on_prog = |p: &ArchiveProgress<'_>| {
        pb.set_length(p.total_folders as u64);
        pb.set_position(p.folders_done as u64);
        pb.set_message(format!(
            "{} ({} copied)",
            p.current_folder, p.messages_copied
        ));
    };

    let stats = if dry_run {
        if append && dst.exists() {
            let mut base = fs_io::open_readonly(dst)?;
            let sz = base.total_size()?;
            let mut ov = OverlayRimIO::new(&mut base, sz.max(64 * 1024 * 1024));
            ArchiveJob::new(&mut src_io, &mut ov)
                .filter(filter.to_filter())
                .append(true)
                .display_name(name)
                .run_with_progress(on_prog)?
        } else {
            let mut mem = SparseRimIO::new(512 * 1024 * 1024);
            ArchiveJob::new(&mut src_io, &mut mem)
                .filter(filter.to_filter())
                .append(false)
                .display_name(name)
                .run_with_progress(on_prog)?
        }
    } else if append && dst.exists() {
        let mut dst_io = fs_io::open_rw(dst)?;
        ArchiveJob::new(&mut src_io, &mut dst_io)
            .filter(filter.to_filter())
            .append(true)
            .display_name(name)
            .run_with_progress(on_prog)?
    } else {
        let (staged, mut dst_io) = fs_io::StagedFile::create(dst, overwrite)?;
        let stats = ArchiveJob::new(&mut src_io, &mut dst_io)
            .filter(filter.to_filter())
            .append(false)
            .display_name(name)
            .run_with_progress(on_prog)?;
        drop(dst_io);
        staged.commit()?;
        stats
    };
    pb.finish_and_clear();

    if !quiet {
        print_archive_summary("Archived", &stats, t0.elapsed(), dry_run);
    }
    Ok(true)
}
