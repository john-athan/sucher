//! Reading the containers sucher meets: zip, gzip and tar (ADR 0009). Own code
//! instead of three crates, and only what the viewers ask for. Everything is a
//! stream, so a caller's `take` bounds what a bomb can inflate.
//!
//! Also compiled into `build.rs`, which is why paths here are relative.

mod crc;
mod gzip;
mod inflate;
mod tarfile;
mod zipfile;

pub use gzip::GzDecoder;
pub use tarfile::Archive;
pub use zipfile::ZipArchive;
#[cfg(test)]
pub use zipfile::ZipWriter;

use std::io;

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn truncated(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, msg)
}
