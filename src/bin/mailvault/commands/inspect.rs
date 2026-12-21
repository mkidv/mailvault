// SPDX-License-Identifier: MIT

//! `mailvault inspect`: display archive format, encryption, index stats, and folder table.

use std::path::Path;
use std::time::Instant;

use colored::Colorize;
use mailvault::prelude::*;

use crate::ui::badge::{crypt_badge, pst_format_badge};
use crate::ui::format::{format_duration, pretty_bytes, sep_u64};
use crate::ui::table::print_folder_table;

pub fn run(file: &Path, quiet: bool) -> MailResult<bool> {
    let t0 = Instant::now();
    let file_size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    let mut io = fs_io::open_readonly(file)?;
    let mut store = MapiStore::open(&mut io)?;
    let pwd = store.has_password().unwrap_or(false);

    println!(
        "{}",
        format!("🔍 Mail Archive Inspection: {}", file.display()).bold()
    );
    println!(
        "  File Size        : {} ({} bytes)",
        pretty_bytes(file_size).cyan(),
        sep_u64(file_size)
    );
    println!(
        "  Archive Format   : {} (wVer={})",
        pst_format_badge(store.ndb.format),
        store.ndb.header.w_ver
    );
    println!("  Store Name       : {}", store.display_name.bold());
    println!(
        "  Encoding         : {}  |  Password: {}",
        crypt_badge(store.ndb.header.b_crypt_method),
        if pwd {
            "locked".yellow().bold()
        } else {
            "none".green()
        }
    );
    println!(
        "  NDB Index        : {} BBT blocks, {} NBT nodes",
        sep_u64(store.ndb.bbt.len() as u64),
        sep_u64(store.ndb.nbt.len() as u64)
    );
    println!();

    let folders = store.walk_folders()?;
    let mut rows = Vec::new();
    let mut total_msgs = 0usize;
    for (path, info) in &folders {
        let count = store
            .list_message_nids(info.nid)
            .map(|v| v.len())
            .unwrap_or(0);
        total_msgs += count;
        if count > 0 {
            rows.push((path.clone(), count, info.unread_count));
        }
    }

    if !quiet {
        print_folder_table(&rows);
    }

    println!(
        "✅ {} folders ({} non-empty), {} messages ({})",
        sep_u64(folders.len() as u64).bold(),
        rows.len(),
        sep_u64(total_msgs as u64).green().bold(),
        format_duration(t0.elapsed()).dimmed()
    );
    Ok(true)
}
