// SPDX-License-Identifier: MIT

//! Unified integrity checkers for `.pst`, `.ost`, `.eml`, `.mbox`, and `Maildir`.

pub mod eml;
#[cfg(feature = "std")]
pub mod maildir;
#[cfg(feature = "std")]
pub mod mbox;
pub mod pst;

use alloc::vec::Vec;

use crate::error::MailResult;

pub use eml::EmlChecker;
#[cfg(feature = "std")]
pub use maildir::MaildirChecker;
#[cfg(feature = "std")]
pub use mbox::MboxChecker;
pub use pst::PstChecker;

/// Severity level of an integrity finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckSeverity {
    Info,
    Warning,
    Error,
}

/// Single diagnostic finding emitted by a [`MailChecker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckFinding {
    pub severity: CheckSeverity,
    pub code: &'static str,
    pub message: &'static str,
}

impl CheckFinding {
    pub const fn err(code: &'static str, message: &'static str) -> Self {
        Self {
            severity: CheckSeverity::Error,
            code,
            message,
        }
    }

    pub const fn warn(code: &'static str, message: &'static str) -> Self {
        Self {
            severity: CheckSeverity::Warning,
            code,
            message,
        }
    }

    pub const fn info(code: &'static str, message: &'static str) -> Self {
        Self {
            severity: CheckSeverity::Info,
            code,
            message,
        }
    }
}

/// Unified integrity verification report returned by every [`MailChecker`].
#[derive(Debug, Clone, Default)]
pub struct CheckReport {
    pub findings: Vec<CheckFinding>,
}

impl CheckReport {
    pub fn push(&mut self, finding: CheckFinding) {
        self.findings.push(finding);
    }

    pub fn has_errors(&self) -> bool {
        self.findings
            .iter()
            .any(|f| f.severity == CheckSeverity::Error)
    }

    pub fn error_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == CheckSeverity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == CheckSeverity::Warning)
            .count()
    }

    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }
}

/// Verification depth options shared by all [`MailChecker`] implementations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckOptions {
    /// Verify low-level block/payload checksums & structural invariants (e.g. PST BBT block CRCs & `XBLOCK` strides).
    pub verify_payloads: bool,
    /// Parse and validate every message, folder table, or MIME body inside the archive.
    pub verify_messages: bool,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self::full()
    }
}

impl CheckOptions {
    /// Full verification (structure, checksums/payloads, and full message parsing).
    pub const fn full() -> Self {
        Self {
            verify_payloads: true,
            verify_messages: true,
        }
    }

    /// Fast structural verification (headers, maps/indexes, framing, directory layout; skips deep payload & message scans).
    pub const fn fast() -> Self {
        Self {
            verify_payloads: false,
            verify_messages: false,
        }
    }
}

/// Unified integrity checker interface implemented by [`PstChecker`], [`EmlChecker`],
/// [`MboxChecker`], and [`MaildirChecker`].
pub trait MailChecker {
    /// Runs verification according to `opts` and returns a [`CheckReport`].
    fn check(&mut self, opts: &CheckOptions) -> MailResult<CheckReport>;

    /// Convenience helper running [`CheckOptions::fast`].
    fn fast_check(&mut self) -> MailResult<CheckReport> {
        self.check(&CheckOptions::fast())
    }

    /// Convenience helper running [`CheckOptions::full`].
    fn full_check(&mut self) -> MailResult<CheckReport> {
        self.check(&CheckOptions::full())
    }
}
