// SPDX-License-Identifier: MIT

//! `mailvault` CLI entrypoint.

mod args;
mod commands;
mod ui;

use std::process::ExitCode;

use args::{Cli, Command};
use clap::Parser;
use colored::Colorize;
use mailvault::prelude::MailResult;

fn dispatch(cli: Cli) -> MailResult<bool> {
    let quiet = cli.quiet;
    match cli.command {
        Command::Inspect { file } => commands::inspect::run(&file, quiet),
        Command::Check { file, fast } => commands::check::run(&file, fast, quiet),
        Command::Archive {
            src,
            dst,
            append,
            overwrite,
            dry_run,
            name,
            filter,
        } => commands::archive::run(&src, &dst, append, overwrite, dry_run, name, &filter, quiet),
        Command::Merge {
            sources,
            output,
            append,
            overwrite,
            dry_run,
            name,
            filter,
        } => commands::merge::run(
            &sources, &output, append, overwrite, dry_run, name, &filter, quiet,
        ),
        Command::Split {
            src,
            out_dir,
            prefix,
            overwrite,
            by_size,
            by_year,
            by_folder,
            by_count,
            filter,
        } => commands::split::run(
            &src,
            &out_dir,
            prefix.as_deref(),
            overwrite,
            by_size,
            by_year,
            by_folder,
            by_count,
            &filter,
            quiet,
        ),
        Command::Compact {
            src,
            output,
            overwrite,
            dry_run,
            filter,
        } => commands::compact::run(&src, &output, overwrite, dry_run, &filter, quiet),
        Command::Convert {
            src,
            output,
            overwrite,
            target_folder,
            filter,
        } => commands::convert::run(&src, &output, overwrite, &target_folder, &filter, quiet),
        Command::Extract {
            src,
            out_dir,
            filter,
        } => commands::extract::run(&src, &out_dir, &filter, quiet),
        Command::Unlock { file, dry_run } => commands::unlock::run(&file, dry_run),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(e) => {
            eprintln!("{} {e}", "error:".red().bold());
            ExitCode::FAILURE
        }
    }
}
