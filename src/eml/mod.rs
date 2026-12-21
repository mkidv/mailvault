// SPDX-License-Identifier: MIT

//! RFC 5322 / MIME `.eml` parser and serializer.

pub mod parser;
pub mod writer;

pub use parser::parse_eml;
pub use writer::write_eml;
