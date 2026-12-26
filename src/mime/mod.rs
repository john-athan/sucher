//! Reading RFC 5322 / MIME mail: the header fields a reader shows, the body
//! and the attachments (ADR 0021). Which part is the body and what counts as
//! an attachment follows RFC 8621, with the same leniency towards broken
//! mail as `mail-parser`, which this replaces.
//!
//! Mail comes from strangers: nesting, part and header counts are capped and
//! nothing recurses.

pub(crate) mod charset;
mod date;
mod fields;
mod tables;
mod transfer;
mod tree;

pub use fields::Mailbox;
pub use tree::{Body, Message, parse};

#[cfg(test)]
mod tests;
