// SPDX-License-Identifier: MIT

//! `mailvault unlock`: clear `PR_PST_PASSWORD` CRC lock on a Unicode v23 PST.

use std::path::Path;

use colored::Colorize;
use mailvault::prelude::*;

pub fn run(file: &Path, dry_run: bool) -> MailResult<bool> {
    if dry_run {
        let mut base = fs_io::open_readonly(file)?;
        let sz = base.total_size()?;
        let mut ov = OverlayRimIO::new(&mut base, sz);
        let mut store = MapiStoreMut::open_append(&mut ov)?;
        store.clear_password()?;
        store.flush()?;
        println!(
            "🧪 Simulated clearing PR_PST_PASSWORD on {} (dry-run)",
            file.display().to_string().yellow().bold()
        );
    } else {
        let mut io = fs_io::open_rw(file)?;
        let mut store = MapiStoreMut::open_append(&mut io)?;
        store.clear_password()?;
        store.flush()?;
        println!(
            "🔓 Cleared PR_PST_PASSWORD on {}",
            file.display().to_string().green().bold()
        );
    }
    Ok(true)
}
