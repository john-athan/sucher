//! The first member of a gzip stream (RFC 1952). Anything after it is left
//! alone, which is what listing a `.gz` has always done.

use std::io::{self, Read};

use super::crc::Crc32;
use super::inflate::Inflate;
use super::{invalid, truncated};

/// Longest file name or comment accepted in a header.
const MAX_FIELD: usize = 65535;

#[derive(Clone, Copy)]
enum State {
    Header,
    Body,
    Done,
}

pub struct GzDecoder<R> {
    inner: Inflate<R>,
    state: State,
    crc: Crc32,
    size: u32,
}

impl<R: Read> GzDecoder<R> {
    pub fn new(src: R) -> Self {
        GzDecoder {
            inner: Inflate::new(src),
            state: State::Header,
            crc: Crc32::default(),
            size: 0,
        }
    }

    fn bytes<const N: usize>(&mut self, crc: &mut Crc32) -> io::Result<[u8; N]> {
        let mut out = [0; N];
        for b in &mut out {
            *b = self.inner.byte()?;
        }
        crc.update(&out);
        Ok(out)
    }

    fn header(&mut self) -> io::Result<()> {
        const HEADER_CRC: u8 = 2;
        const EXTRA: u8 = 4;
        const NAME: u8 = 8;
        const COMMENT: u8 = 16;
        let mut crc = Crc32::default();
        let [a, b, method, flags, ..] = self.bytes::<10>(&mut crc)?;
        if [a, b] != [0x1f, 0x8b] || method != 8 || flags & 0xe0 != 0 {
            return Err(invalid("invalid gzip header"));
        }
        if flags & EXTRA != 0 {
            let len = u16::from_le_bytes(self.bytes(&mut crc)?);
            for _ in 0..len {
                self.bytes::<1>(&mut crc)?;
            }
        }
        for field in [NAME, COMMENT] {
            if flags & field == 0 {
                continue;
            }
            let mut len = 0;
            while self.bytes::<1>(&mut crc)? != [0] {
                len += 1;
                if len > MAX_FIELD {
                    return Err(invalid("gzip header field too long"));
                }
            }
        }
        if flags & HEADER_CRC != 0 {
            let want = crc.sum() as u16;
            if u16::from_le_bytes(self.bytes(&mut crc)?) != want {
                return Err(invalid("corrupt gzip header"));
            }
        }
        Ok(())
    }

    fn trailer(&mut self) -> io::Result<()> {
        let mut unused = Crc32::default();
        let crc = u32::from_le_bytes(self.bytes(&mut unused)?);
        let size = u32::from_le_bytes(self.bytes(&mut unused)?);
        if crc != self.crc.sum() || size != self.size {
            return Err(invalid(
                "corrupt gzip stream does not have a matching checksum",
            ));
        }
        Ok(())
    }
}

impl<R: Read> Read for GzDecoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if let State::Header = self.state {
            self.header().map_err(|e| {
                if e.kind() == io::ErrorKind::UnexpectedEof {
                    truncated("incomplete gzip header")
                } else {
                    e
                }
            })?;
            self.state = State::Body;
        }
        if let State::Done = self.state {
            return Ok(0);
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.crc.update(&buf[..n]);
            self.size = self.size.wrapping_add(n as u32);
            return Ok(n);
        }
        self.state = State::Done;
        self.trailer()?;
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::GzDecoder;
    use std::io::{self, Read};

    // "abcabcabcabc": header without a name, fixed block, CRC, length.
    const SMALL: [u8; 25] = [
        0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 0x4b, 0x4c, 0x4a, 0x4e, 0x84, 0x21, 0x00, 0x34, 0x2a,
        0x6e, 0x5a, 12, 0, 0, 0,
    ];

    fn read(data: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        GzDecoder::new(data).read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn first_member_only() {
        let mut two = SMALL.to_vec();
        two.extend(SMALL);
        assert_eq!(read(&two).unwrap(), b"abcabcabcabc");
        two.truncate(SMALL.len() + 3);
        assert_eq!(read(&two).unwrap(), b"abcabcabcabc");
    }

    #[test]
    fn optional_header_fields() {
        let mut data = vec![0x1f, 0x8b, 8, 4 | 8 | 16, 0, 0, 0, 0, 0, 3];
        data.extend([2, 0, 9, 9]);
        data.extend(b"name\0comment\0");
        data.extend(&SMALL[10..]);
        assert_eq!(read(&data).unwrap(), b"abcabcabcabc");
    }

    #[test]
    fn damage_is_reported() {
        for n in 0..SMALL.len() {
            assert!(read(&SMALL[..n]).is_err(), "{n}");
        }
        for at in [0, 1, 2, 17, 21] {
            let mut bad = SMALL;
            bad[at] ^= 0x40;
            assert!(read(&bad).is_err(), "{at}");
        }
    }
}
