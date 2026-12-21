// SPDX-License-Identifier: MIT

//! `MaildirChecker`: Maildir (`cur/`, `new/`, `tmp/`) structural and RFC 5322 integrity verifier.

use std::fs;
use std::path::{Path, PathBuf};

use super::{CheckFinding, CheckOptions, CheckReport, MailChecker};
use crate::eml::parse_eml;
use crate::error::MailResult;

/// Maildir directory tree integrity verifier (supports single Maildir and nested folder trees).
pub struct MaildirChecker {
    root: PathBuf,
}

impl MaildirChecker {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    fn check_dir(
        dir: &Path,
        opts: &CheckOptions,
        rep: &mut CheckReport,
        found_any: &mut bool,
    ) -> MailResult<()> {
        let has_maildir_sub = ["cur", "new", "tmp"]
            .iter()
            .any(|sub| dir.join(sub).is_dir());

        if has_maildir_sub {
            *found_any = true;
            for req in ["cur", "new", "tmp"] {
                if !dir.join(req).is_dir() {
                    rep.push(CheckFinding::warn(
                        "MAILDIR.SUBDIR",
                        "Missing standard Maildir subdirectory (cur/new/tmp)",
                    ));
                }
            }

            if opts.verify_messages || opts.verify_payloads {
                for sub in ["cur", "new"] {
                    let sub_dir = dir.join(sub);
                    if !sub_dir.is_dir() {
                        continue;
                    }
                    for entry in fs::read_dir(&sub_dir)?.flatten() {
                        let p = entry.path();
                        if p.is_file() {
                            match fs::read(&p) {
                                Ok(raw) => {
                                    if parse_eml(&raw).is_err() {
                                        rep.push(CheckFinding::err(
                                            "MAILDIR.EML",
                                            "Failed to parse RFC 5322 message file in Maildir",
                                        ));
                                    }
                                }
                                Err(_) => rep.push(CheckFinding::err(
                                    "MAILDIR.READ",
                                    "Failed to read message file in Maildir",
                                )),
                            }
                        }
                    }
                }
            }
        }

        // Recurse into nested Maildir folders (skipping cur/new/tmp themselves)
        for entry in fs::read_dir(dir)?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !matches!(name, "cur" | "new" | "tmp") {
                    Self::check_dir(&p, opts, rep, found_any)?;
                }
            }
        }

        Ok(())
    }
}

impl MailChecker for MaildirChecker {
    fn check(&mut self, opts: &CheckOptions) -> MailResult<CheckReport> {
        let mut rep = CheckReport::default();
        if !self.root.is_dir() {
            rep.push(CheckFinding::err(
                "MAILDIR.ROOT",
                "Maildir root path does not exist or is not a directory",
            ));
            return Ok(rep);
        }

        let mut found_any = false;
        Self::check_dir(&self.root, opts, &mut rep, &mut found_any)?;
        if !found_any {
            rep.push(CheckFinding::warn(
                "MAILDIR.SUBDIR",
                "No standard Maildir subdirectories (cur/new/tmp) found",
            ));
        }

        Ok(rep)
    }
}
