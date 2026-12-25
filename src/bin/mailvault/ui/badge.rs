// SPDX-License-Identifier: MIT

//! Terminal badges for mail archive formats, encryption, and check severities.

use colored::{ColoredString, Colorize};
use mailvault::ndb::PstFormat;
use mailvault::prelude::{CheckSeverity, CryptMethod};

/// Styled badge for a PST/OST binary format.
pub fn pst_format_badge(fmt: PstFormat) -> ColoredString {
    match fmt {
        PstFormat::Ansi14 => "PST ANSI".yellow().bold(),
        PstFormat::Unicode23 => "PST v23".green().bold(),
        PstFormat::Ost2013 => "OST v36".cyan().bold(),
    }
}

/// Styled badge for a detected mail container format name.
pub fn format_name_badge(name: &str) -> ColoredString {
    match name.to_ascii_uppercase().as_str() {
        "PST" | "PST V23" => "PST v23".green().bold(),
        "OST" | "OST V36" => "OST v36".cyan().bold(),
        "MBOX" => "MBOX".magenta().bold(),
        "MAILDIR" => "Maildir".yellow().bold(),
        "EML" => "EML".blue().bold(),
        _ => name.cyan(),
    }
}

/// Styled badge for PST block encoding method.
pub fn crypt_badge(crypt: CryptMethod) -> ColoredString {
    match crypt {
        CryptMethod::None => "None".dimmed(),
        CryptMethod::Permute => "Permute".blue().bold(),
        CryptMethod::Cyclic => "Cyclic".yellow().bold(),
    }
}

/// Styled badge for a [`CheckSeverity`].
pub fn severity_badge(sev: CheckSeverity) -> ColoredString {
    match sev {
        CheckSeverity::Error => "ERR ".red().bold(),
        CheckSeverity::Warning => "WARN".yellow().bold(),
        CheckSeverity::Info => "INFO".cyan(),
    }
}
