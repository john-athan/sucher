//! Zip through its central directory, zip64 included. Stored and deflate members
//! can be read; a member packed any other way, or encrypted, is still listed.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Take};
use std::path::PathBuf;

use super::crc::Crc32;
use super::inflate::Inflate;
use super::invalid;
#[cfg(test)]
use super::truncated;

/// How many end-of-directory candidates are tried. A real archive needs one; the
/// bound keeps a file full of fake ones from being parsed over and over.
const MAX_CANDIDATES: usize = 16;
const END: [u8; 4] = *b"PK\x05\x06";
const END64: [u8; 4] = *b"PK\x06\x06";
const LOCATOR64: [u8; 4] = *b"PK\x06\x07";
const CENTRAL: [u8; 4] = *b"PK\x01\x02";
const LOCAL: [u8; 4] = *b"PK\x03\x04";

/// The upper half of code page 437, what a name that is not UTF-8 is taken as.
const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn decode_name(raw: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(raw) {
        Ok(text) => text.into(),
        Err(_) => {
            let high: Vec<char> = CP437.chars().collect();
            raw.iter()
                .map(|&b| match b.checked_sub(0x80) {
                    Some(i) => high[i as usize],
                    None => b as char,
                })
                .collect::<String>()
                .into()
        }
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from(u32_at(b, at)) | u64::from(u32_at(b, at + 4)) << 32
}

fn read_array<const N: usize>(src: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    src.read_exact(&mut b)?;
    Ok(b)
}

fn array_at<const N: usize>(src: &mut (impl Read + Seek), at: u64) -> io::Result<[u8; N]> {
    src.seek(SeekFrom::Start(at))?;
    read_array(src)
}

fn read_vec(src: &mut impl Read, len: u16) -> io::Result<Vec<u8>> {
    let mut v = vec![0; len as usize];
    src.read_exact(&mut v)?;
    Ok(v)
}

/// First central directory signature that starts and ends within `from..to`.
fn find_central(src: &mut (impl Read + Seek), from: u64, to: u64) -> io::Result<Option<u64>> {
    let mut buf = vec![0; 64 * 1024];
    let mut at = from;
    while at.saturating_add(4) <= to {
        let n = (to - at).min(buf.len() as u64) as usize;
        src.seek(SeekFrom::Start(at))?;
        src.read_exact(&mut buf[..n])?;
        if let Some(i) = buf[..n].windows(4).position(|w| w == CENTRAL) {
            return Ok(Some(at + i as u64));
        }
        // Overlap, so a signature across the seam is seen.
        at += n as u64 - 3;
    }
    Ok(None)
}

struct Meta {
    name: Box<[u8]>,
    flags: u16,
    method: u16,
    crc: u32,
    packed: u64,
    size: u64,
    header: u64,
}

/// Where the central directory is, as one end record describes it.
struct Directory {
    start: u64,
    count: u64,
    /// Bytes in front of the archive proper (self-extractors and the like).
    shift: u64,
    /// The directory ends right where the record begins, so it is the real one.
    abuts: bool,
}

fn locate(src: &mut (impl Read + Seek), end: u64, len: u64) -> io::Result<Directory> {
    let record: [u8; 22] = array_at(src, end)?;
    let (disk, cd_disk) = (u16_at(&record, 4), u16_at(&record, 6));
    let (here, count) = (u16_at(&record, 8), u16_at(&record, 10));
    let size = u32_at(&record, 12);
    let offset = u32_at(&record, 16);
    if end + 22 + u64::from(u16_at(&record, 20)) > len {
        return Err(invalid("invalid zip comment length"));
    }
    if (count == u16::MAX || size == u32::MAX || offset == u32::MAX) && end >= 20 {
        let locator: [u8; 20] = array_at(src, end - 20)?;
        if locator[..4] == LOCATOR64 {
            return locate64(src, end - 20, &locator);
        }
    }
    if disk != 0 || cd_disk != 0 || here != count {
        return Err(invalid("multi-disk zip files are not supported"));
    }
    let offset = u64::from(offset);
    if count == 0 {
        if offset > end {
            return Err(invalid("invalid central directory offset"));
        }
        return Ok(Directory {
            start: end,
            count: 0,
            shift: end - offset,
            abuts: false,
        });
    }
    if offset >= end {
        return Err(invalid("invalid central directory offset"));
    }
    let mut start = None;
    if let Some(at) = end.checked_sub(u64::from(size)).filter(|&at| at >= offset)
        && at + 4 <= end
        && array_at::<4>(src, at)? == CENTRAL
    {
        start = Some(at);
    }
    let start = match start {
        Some(at) => at,
        None => find_central(src, offset, end)?.ok_or_else(|| invalid("no central directory"))?,
    };
    Ok(Directory {
        start,
        count: u64::from(count),
        shift: start - offset,
        abuts: start.checked_add(u64::from(size)) == Some(end),
    })
}

fn locate64(
    src: &mut (impl Read + Seek),
    locator_at: u64,
    locator: &[u8],
) -> io::Result<Directory> {
    let cd_disk = u32_at(locator, 4);
    let relative = u64_at(locator, 8);
    if relative >= locator_at || u32_at(locator, 16) > 1 {
        return Err(invalid("invalid zip64 locator"));
    }
    // The record must end at the locator. It sits where the locator says, or,
    // if something precedes the archive, right in front of the locator. Looking
    // only there keeps a file full of fake signatures from costing anything.
    let mut found = None;
    for at in [Some(relative), locator_at.checked_sub(56)]
        .into_iter()
        .flatten()
    {
        if at >= relative && at + 56 <= locator_at {
            let record: [u8; 56] = array_at(src, at)?;
            if record[..4] == END64 && u64_at(&record, 4).checked_add(12) == Some(locator_at - at) {
                found = Some((at, record));
                break;
            }
        }
    }
    let (at, record) = found.ok_or_else(|| invalid("no zip64 end record"))?;
    let (here, count) = (u64_at(&record, 24), u64_at(&record, 32));
    let (size, offset) = (u64_at(&record, 40), u64_at(&record, 48));
    if u32_at(&record, 16) != 0 || u32_at(&record, 20) != cd_disk || here != count {
        return Err(invalid("multi-disk zip files are not supported"));
    }
    if at < count.saturating_mul(46).saturating_add(offset) {
        return Err(invalid("invalid zip64 end record"));
    }
    let shift = at - relative;
    let start = offset
        .checked_add(shift)
        .ok_or_else(|| invalid("invalid central directory offset"))?;
    Ok(Directory {
        start,
        count,
        shift,
        abuts: start.checked_add(size) == Some(at),
    })
}

/// Apply the zip64 sizes and the UTF-8 name from an entry's extra fields.
fn apply_extra(meta: &mut Meta, mut extra: &[u8]) -> io::Result<()> {
    // Only these may not be cut short; anything else at the end is padding.
    const KNOWN: [u16; 8] = [1, 0x000a, 0x5455, 0x6375, 0x7075, 0xa11e, 0xd935, 0x9901];
    // Which values zip64 carries is decided by the sentinels in the record itself.
    let sentinel = |v: u64| v == u64::from(u32::MAX);
    let (size, packed, header) = (meta.size, meta.packed, meta.header);
    let name_crc = {
        let mut c = Crc32::default();
        c.update(&meta.name);
        c.sum()
    };
    while extra.len() >= 2 {
        let id = u16_at(extra, 0);
        let len = if extra.len() >= 4 {
            u16_at(extra, 2) as usize
        } else if KNOWN.contains(&id) {
            return Err(invalid("zip extra field header truncated"));
        } else {
            break;
        };
        let body = extra
            .get(4..4 + len)
            .ok_or_else(|| invalid("zip extra field truncated"))?;
        extra = &extra[4 + len..];
        match id {
            1 => {
                let mut values = body
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|&c| u64::from_le_bytes(c));
                let mut next = || {
                    values
                        .next()
                        .ok_or_else(|| invalid("zip64 extra field is too short"))
                };
                if sentinel(size) {
                    meta.size = next()?;
                }
                if sentinel(packed) {
                    meta.packed = next()?;
                }
                if sentinel(header) {
                    meta.header = next()?;
                }
            }
            0x6375 | 0x7075 => {
                if len < 5 {
                    return Err(invalid("zip Unicode extra field is too small"));
                }
                let text = &body[5..];
                if id == 0x7075 && u32_at(body, 1) == name_crc && std::str::from_utf8(text).is_ok()
                {
                    meta.name = text.into();
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn read_directory(src: &mut (impl Read + Seek), dir: &Directory) -> io::Result<Vec<Meta>> {
    src.seek(SeekFrom::Start(dir.start))?;
    let mut src = BufReader::new(src);
    let mut files: Vec<Meta> = Vec::new();
    let mut by_raw: HashMap<Box<[u8]>, usize> = HashMap::new();
    // Every record is at least 46 bytes, so a false count ends at the end of file.
    for _ in 0..dir.count {
        let r: [u8; 46] = read_array(&mut src)?;
        if r[..4] != CENTRAL {
            return Err(invalid("invalid central directory header"));
        }
        let name = read_vec(&mut src, u16_at(&r, 28))?;
        let extra = read_vec(&mut src, u16_at(&r, 30))?;
        read_vec(&mut src, u16_at(&r, 32))?;
        let mut meta = Meta {
            name: name.into(),
            flags: u16_at(&r, 8),
            method: u16_at(&r, 10),
            crc: u32_at(&r, 16),
            packed: u32_at(&r, 20).into(),
            size: u32_at(&r, 24).into(),
            header: u32_at(&r, 42).into(),
        };
        apply_extra(&mut meta, &extra)?;
        meta.header = meta
            .header
            .checked_add(dir.shift)
            .ok_or_else(|| invalid("zip header offset too large"))?;
        // A repeated name keeps its first place and takes the later record.
        match by_raw.get(&meta.name) {
            Some(&i) => files[i] = meta,
            None => {
                by_raw.insert(meta.name.clone(), files.len());
                files.push(meta);
            }
        }
    }
    Ok(files)
}

pub struct ZipArchive<R> {
    src: R,
    files: Vec<Meta>,
    by_name: HashMap<String, usize>,
}

impl<R: Read + Seek> ZipArchive<R> {
    pub fn new(mut src: R) -> io::Result<Self> {
        let files = Self::open(&mut src)
            .map_err(|e| io::Error::new(e.kind(), format!("invalid Zip archive: {e}")))?;
        let mut by_name = HashMap::with_capacity(files.len());
        // A name that really is UTF-8 wins over one that only decodes to it.
        for utf8 in [false, true] {
            for (i, f) in files.iter().enumerate() {
                if std::str::from_utf8(&f.name).is_ok() == utf8 {
                    by_name.insert(decode_name(&f.name).into_owned(), i);
                }
            }
        }
        Ok(ZipArchive {
            src,
            files,
            by_name,
        })
    }

    fn open(src: &mut R) -> io::Result<Vec<Meta>> {
        let len = src.seek(SeekFrom::End(0))?;
        // The record is 22 bytes and may be followed by a comment of up to 64 KiB.
        let from = len.saturating_sub(22 + 65536);
        let mut tail = vec![0; (len - from) as usize];
        src.seek(SeekFrom::Start(from))?;
        src.read_exact(&mut tail)?;
        let mut failure = None;
        let candidates = tail
            .windows(4)
            .enumerate()
            .rev()
            .filter(|(i, w)| *w == END && i + 22 <= tail.len())
            .take(MAX_CANDIDATES);
        for (i, _) in candidates {
            let found = locate(src, from + i as u64, len).map_err(|e| (e, false));
            let files = found.and_then(|dir| read_directory(src, &dir).map_err(|e| (e, dir.abuts)));
            match files {
                Ok(files) => return Ok(files),
                Err((e, true)) => return Err(e),
                Err((e, false)) => failure = Some(e),
            }
        }
        Err(failure.unwrap_or_else(|| invalid("could not find end of central directory")))
    }

    #[allow(clippy::len_without_is_empty)] // no caller asks
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// The entry's metadata and its stored bytes, not decompressed.
    pub fn by_index_raw(&mut self, index: usize) -> io::Result<ZipFile<'_, R>> {
        let meta = self.files.get(index).ok_or_else(not_found)?;
        let local: [u8; 30] = array_at(&mut self.src, meta.header)?;
        if local[..4] != LOCAL {
            return Err(invalid("invalid local file header"));
        }
        let data = meta
            .header
            .checked_add(30 + u64::from(u16_at(&local, 26)) + u64::from(u16_at(&local, 28)))
            .filter(|data| data.checked_add(meta.packed).is_some())
            .ok_or_else(|| invalid("zip data offset overflows"))?;
        self.src.seek(SeekFrom::Start(data))?;
        Ok(ZipFile {
            meta,
            body: Body::Stored((&mut self.src).take(meta.packed)),
            check: None,
        })
    }

    /// The entry, reading as its uncompressed bytes.
    pub fn by_index(&mut self, index: usize) -> io::Result<ZipFile<'_, R>> {
        let file = self.by_index_raw(index)?;
        if file.meta.flags & 1 != 0 {
            return Err(io::Error::other("Password required to decrypt file"));
        }
        let body = match (file.meta.method, file.body) {
            (0, stored) => stored,
            (8, Body::Stored(packed)) => Body::Deflate(Box::new(Inflate::new(packed))),
            _ => Body::Unsupported,
        };
        Ok(ZipFile {
            meta: file.meta,
            body,
            check: Some((Crc32::default(), 0)),
        })
    }

    pub fn by_name(&mut self, name: &str) -> io::Result<ZipFile<'_, R>> {
        let index = *self.by_name.get(name).ok_or_else(not_found)?;
        self.by_index(index)
    }
}

fn not_found() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "specified file not found in archive",
    )
}

enum Body<'a, R> {
    Stored(Take<&'a mut R>),
    Deflate(Box<Inflate<Take<&'a mut R>>>),
    Unsupported,
}

pub struct ZipFile<'a, R> {
    meta: &'a Meta,
    body: Body<'a, R>,
    /// Running CRC and length of what was read; none for raw access.
    check: Option<(Crc32, u64)>,
}

impl<R> ZipFile<'_, R> {
    pub fn name(&self) -> Cow<'_, str> {
        decode_name(&self.meta.name)
    }

    pub fn size(&self) -> u64 {
        self.meta.size
    }

    pub fn is_dir(&self) -> bool {
        matches!(self.meta.name.last(), Some(b'/' | b'\\'))
    }

    /// The name as a path that stays inside the directory it is joined to.
    /// Only `build.rs` writes members out.
    #[allow(dead_code)]
    pub fn enclosed_name(&self) -> Option<PathBuf> {
        let name = self.name();
        if name.contains('\0') {
            return None;
        }
        // A drive letter is dropped, like a leading slash.
        let rest = match name.as_bytes() {
            [drive, b':', ..] if drive.is_ascii_alphabetic() => &name[2..],
            _ => &name,
        };
        let mut out = PathBuf::new();
        let mut depth = 0usize;
        for part in rest.split(['/', '\\']) {
            match part {
                "" | "." => {}
                ".." => {
                    depth = depth.checked_sub(1)?;
                    out.pop();
                }
                _ => {
                    depth += 1;
                    out.push(part);
                }
            }
        }
        Some(out)
    }
}

impl<R: Read> Read for ZipFile<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = match &mut self.body {
            Body::Stored(r) => r.read(buf)?,
            Body::Deflate(r) => r.read(buf)?,
            Body::Unsupported => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "compression method not supported",
                ));
            }
        };
        if let Some((crc, seen)) = &mut self.check {
            *seen += n as u64;
            if *seen > self.meta.size {
                return Err(invalid(
                    "File is larger than its declared uncompressed size",
                ));
            }
            crc.update(&buf[..n]);
            if n == 0 && !buf.is_empty() && crc.sum() != self.meta.crc {
                return Err(invalid("Invalid checksum"));
            }
        }
        Ok(n)
    }
}

/// Writes stored zips, which is all the tests need.
#[cfg(test)]
pub struct ZipWriter<W> {
    out: W,
    /// Local offset, name and data of every member, written out on `finish`.
    files: Vec<(String, Vec<u8>)>,
}

#[cfg(test)]
impl<W: io::Write> ZipWriter<W> {
    pub fn new(out: W) -> Self {
        ZipWriter {
            out,
            files: Vec::new(),
        }
    }

    pub fn start_file(&mut self, name: &str) {
        self.files.push((name.to_string(), Vec::new()));
    }

    pub fn finish(mut self) -> io::Result<W> {
        let (mut body, mut directory) = (Vec::new(), Vec::new());
        for (name, data) in &self.files {
            let mut crc = Crc32::default();
            crc.update(data);
            // Version, flags (UTF-8 names), method, time and date, CRC, sizes, name length.
            let mut common = vec![20, 0, 0, 8, 0, 0, 0, 0, 0x21, 0];
            common.extend(crc.sum().to_le_bytes());
            common.extend((data.len() as u32).to_le_bytes());
            common.extend((data.len() as u32).to_le_bytes());
            common.extend((name.len() as u16).to_le_bytes());
            common.extend([0, 0]);
            directory.extend(CENTRAL);
            directory.extend([20, 0]);
            directory.extend(&common);
            directory.extend([0; 10]);
            directory.extend((body.len() as u32).to_le_bytes());
            directory.extend(name.as_bytes());
            body.extend(LOCAL);
            body.extend(&common);
            body.extend(name.as_bytes());
            body.extend(data);
        }
        let count = (self.files.len() as u16).to_le_bytes();
        self.out.write_all(&body)?;
        self.out.write_all(&directory)?;
        self.out.write_all(&END)?;
        self.out.write_all(&[0; 4])?;
        self.out.write_all(&count)?;
        self.out.write_all(&count)?;
        self.out
            .write_all(&(directory.len() as u32).to_le_bytes())?;
        self.out.write_all(&(body.len() as u32).to_le_bytes())?;
        self.out.write_all(&[0; 2])?;
        Ok(self.out)
    }
}

#[cfg(test)]
impl<W> io::Write for ZipWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (_, data) = self
            .files
            .last_mut()
            .ok_or_else(|| truncated("write before start_file"))?;
        data.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{ZipArchive, ZipWriter};
    use std::io::{Cursor, Read, Write};

    fn zip(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = ZipWriter::new(Vec::new());
        for (name, data) in parts {
            w.start_file(name);
            w.write_all(data).unwrap();
        }
        w.finish().unwrap()
    }

    fn read_all(data: Vec<u8>) -> std::io::Result<Vec<(String, u64, Vec<u8>)>> {
        let mut ar = ZipArchive::new(Cursor::new(data))?;
        (0..ar.len())
            .map(|i| {
                let mut f = ar.by_index(i)?;
                let mut body = Vec::new();
                (&mut f).take(1 << 20).read_to_end(&mut body)?;
                Ok((f.name().into_owned(), f.size(), body))
            })
            .collect()
    }

    #[test]
    fn written_is_read_back_also_behind_a_prefix() {
        let plain = zip(&[("a/b.txt", b"hello"), ("dir/", b"")]);
        let mut prefixed = b"#!/bin/sh\n".to_vec();
        prefixed.extend(&plain);
        for data in [plain, prefixed] {
            assert_eq!(
                read_all(data.clone()).unwrap(),
                [
                    ("a/b.txt".into(), 5, b"hello".to_vec()),
                    ("dir/".into(), 0, vec![])
                ]
            );
            let mut ar = ZipArchive::new(Cursor::new(data)).unwrap();
            assert!(ar.by_index_raw(1).unwrap().is_dir());
            assert!(ar.by_name("nope").is_err());
        }
    }

    #[test]
    fn cp437_names_and_wrong_checksum() {
        let mut data = zip(&[("x", b"hello")]);
        // Both copies of the name become the single byte 0x81.
        for at in (0..data.len())
            .filter(|&i| data[i] == b'x')
            .collect::<Vec<_>>()
        {
            data[at] = 0x81;
        }
        let mut ar = ZipArchive::new(Cursor::new(data.clone())).unwrap();
        assert_eq!(ar.by_name("ü").unwrap().name(), "ü");
        let at = data.windows(5).position(|w| w == b"hello").unwrap();
        data[at] = b'j';
        assert!(read_all(data).is_err());
    }

    #[test]
    fn cut_and_flipped_input_never_panics() {
        let data = zip(&[("a", b"hello"), ("b/c", &[3; 300])]);
        for n in 0..data.len() {
            assert!(read_all(data[..n].to_vec()).is_err(), "{n}");
        }
        for at in 0..data.len() {
            for bit in 0..8 {
                let mut bad = data.clone();
                bad[at] ^= 1 << bit;
                let _ = read_all(bad);
            }
        }
    }

    #[test]
    fn the_code_page_is_complete() {
        assert_eq!(super::CP437.chars().count(), 128);
    }

    #[test]
    fn many_fake_end_records_are_cheap() {
        let mut record = b"PK\x05\x06".to_vec();
        record.extend([0, 0, 0, 0, 0xfe, 0xff, 0xfe, 0xff]);
        record.extend([0; 10]);
        assert!(ZipArchive::new(Cursor::new(record.repeat(3000))).is_err());
    }
}
