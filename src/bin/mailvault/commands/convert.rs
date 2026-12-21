// SPDX-License-Identifier: MIT

//! `mailvault convert`: convert between PST/OST, MBOX, and Maildir.

use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::Path;
use std::time::Instant;

use colored::Colorize;
use mailvault::prelude::*;

use crate::args::FilterArgs;
use crate::ui::format::print_banner;
use crate::ui::progress::create_spinner;
use crate::ui::table::print_archive_summary;

pub fn run(
    src: &Path,
    output: &Path,
    overwrite: bool,
    target_folder: &str,
    filter: &FilterArgs,
    quiet: bool,
) -> MailResult<bool> {
    let t0 = Instant::now();
    print_banner(quiet);
    if !quiet {
        println!(
            "Converting {} → {}",
            src.display().to_string().cyan(),
            output.display().to_string().cyan()
        );
    }

    let src_ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let dst_ext = output
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let flt = filter.to_filter();

    let spinner = create_spinner("Converting messages...", quiet);
    let stats = if (src_ext == "pst" || src_ext == "ost") && dst_ext == "mbox" {
        fs_io::ensure_safe_output(&[src], output, overwrite)?;
        let mut src_io = fs_io::open_readonly(src)?;
        let (staged, _unused) = fs_io::StagedFile::create(output, overwrite)?;
        drop(_unused);
        let stats = {
            let mut w = BufWriter::new(File::create(staged.tmp_path())?);
            pst_to_mbox(&mut src_io, &mut w, &flt)?
        };
        staged.commit()?;
        stats
    } else if (src_ext == "pst" || src_ext == "ost") && dst_ext.is_empty() {
        let mut src_io = fs_io::open_readonly(src)?;
        pst_to_maildir(&mut src_io, output, &flt)?
    } else if src_ext == "mbox" && dst_ext == "pst" {
        fs_io::ensure_safe_output(&[src], output, overwrite)?;
        let mut r = BufReader::new(File::open(src)?);
        let (staged, mut dst_io) = fs_io::StagedFile::create(output, overwrite)?;
        let stats = mbox_to_pst(
            &mut r,
            &mut dst_io,
            target_folder,
            false,
            "Imported MBOX",
            CryptMethod::Permute,
        )?;
        drop(dst_io);
        staged.commit()?;
        stats
    } else if src.is_dir() && dst_ext == "pst" {
        fs_io::ensure_safe_output(&[src], output, overwrite)?;
        let (staged, mut dst_io) = fs_io::StagedFile::create(output, overwrite)?;
        let stats = maildir_to_pst(
            src,
            &mut dst_io,
            target_folder,
            false,
            "Imported Maildir",
            CryptMethod::Permute,
        )?;
        drop(dst_io);
        staged.commit()?;
        stats
    } else {
        spinner.finish_and_clear();
        return Err(MailError::InvalidOperation(
            "unsupported conversion pair (supported: pst/ost -> mbox|maildir, mbox|maildir -> pst)",
        ));
    };
    spinner.finish_and_clear();

    if !quiet {
        print_archive_summary("Converted", &stats, t0.elapsed(), false);
    }
    Ok(true)
}
