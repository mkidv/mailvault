// SPDX-License-Identifier: MIT

//! Error and Result types for `mailvault`.

use core::fmt;
use rimio::RimIOError;

/// Unified error type for `mailvault` (NDB, LTP, MAPI, EML, MBOX, Maildir, and I/O).
#[derive(Debug)]
pub enum MailError {
    /// Underlying `rimio` I/O error.
    Io(RimIOError),
    /// Invalid or unrecognized PST/OST header, magic, or sentinel.
    InvalidHeader(&'static str),
    /// Unsupported PST/OST format version (`wVer`).
    UnsupportedVersion(u16),
    /// Unsupported block encoding method (`bCryptMethod`).
    UnsupportedCryptMethod(u8),
    /// CRC-32 verification failure on header, page, or block.
    CrcMismatch {
        context: &'static str,
        expected: u32,
        actual: u32,
    },
    /// Block/page signature (`wSig`) verification failure.
    SigMismatch {
        context: &'static str,
        expected: u16,
        actual: u16,
    },
    /// Corrupted or structurally invalid archive data.
    Corrupted(&'static str),
    /// Requested entity (folder, message, node, block) was not found.
    NotFound(&'static str),
    /// Invalid or unsupported operation / argument.
    InvalidOperation(&'static str),
    /// Archive exceeded capacity or no free space left.
    OutOfSpace,
    /// Invalid EML / MIME / MBOX / Maildir syntax.
    InvalidFormat(&'static str),
    /// Operation was cancelled via a cooperative cancellation flag.
    Cancelled,
}

/// Alias for backwards ergonomics inside PST/OST modules.
pub type PstError = MailError;
/// Unified Result alias for `mailvault`.
pub type MailResult<T> = core::result::Result<T, MailError>;
/// Alias for PST/OST modules.
pub type PstResult<T> = MailResult<T>;

impl fmt::Display for MailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::InvalidHeader(msg) => write!(f, "invalid PST/OST header: {msg}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported PST/OST version wVer={v}"),
            Self::UnsupportedCryptMethod(c) => {
                write!(f, "unsupported PST/OST bCryptMethod=0x{c:02X}")
            }
            Self::CrcMismatch {
                context,
                expected,
                actual,
            } => write!(
                f,
                "CRC-32 mismatch in {context}: expected 0x{expected:08X}, got 0x{actual:08X}"
            ),
            Self::SigMismatch {
                context,
                expected,
                actual,
            } => write!(
                f,
                "signature mismatch in {context}: expected 0x{expected:04X}, got 0x{actual:04X}"
            ),
            Self::Corrupted(msg) => write!(f, "corrupted archive structure: {msg}"),
            Self::NotFound(what) => write!(f, "not found: {what}"),
            Self::InvalidOperation(msg) => write!(f, "invalid operation: {msg}"),
            Self::OutOfSpace => write!(f, "archive out of allocatable space"),
            Self::InvalidFormat(msg) => write!(f, "invalid mail format: {msg}"),
            Self::Cancelled => write!(f, "operation cancelled"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for MailError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<RimIOError> for MailError {
    #[inline]
    fn from(err: RimIOError) -> Self {
        Self::Io(err)
    }
}

#[cfg(feature = "std")]
impl From<std::io::Error> for MailError {
    #[inline]
    fn from(err: std::io::Error) -> Self {
        Self::Io(RimIOError::from(err))
    }
}
