//! Tar members one after the other: ustar, GNU long names, PAX `path` and `size`.

use std::borrow::Cow;
use std::cell::RefCell;
use std::io::{self, Read};
use std::path::Path;

use super::{invalid, truncated};

const BLOCK: u64 = 512;
/// A long name or PAX record set larger than this is not a real archive, and it
/// is held in memory.
const MAX_EXTENSION: u64 = 1024 * 1024;

struct Source<R> {
    src: R,
    pos: u64,
}

impl<R: Read> Source<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.src.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    /// Fill `block`; false if the input ends exactly before it.
    fn block(&mut self, block: &mut [u8; 512]) -> io::Result<bool> {
        let mut got = 0;
        while got < block.len() {
            match self.read(&mut block[got..]) {
                Ok(0) if got == 0 => return Ok(false),
                Ok(0) => return Err(truncated("failed to read entire block")),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    fn skip_to(&mut self, target: u64) -> io::Result<()> {
        let mut buf = [0; 8 * 1024];
        while self.pos < target {
            let want = (target - self.pos).min(buf.len() as u64) as usize;
            match self.read(&mut buf[..want]) {
                Ok(0) => return Err(truncated("unexpected EOF during skip")),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Text up to the first NUL.
fn until_nul(field: &[u8]) -> &[u8] {
    field.split(|&b| b == 0).next().unwrap_or_default()
}

/// An octal header field, or GNU's binary form for numbers that do not fit.
fn number(field: &[u8]) -> io::Result<u64> {
    if field[0] & 0x80 != 0 {
        let skip = field.len().saturating_sub(8);
        let first = if skip == 0 {
            field[0] & 0x7f
        } else {
            field[skip]
        };
        return Ok(field[skip + 1..]
            .iter()
            .fold(u64::from(first), |n, &b| n << 8 | u64::from(b)));
    }
    std::str::from_utf8(until_nul(field))
        .ok()
        .and_then(|s| u64::from_str_radix(s.trim(), 8).ok())
        .ok_or_else(|| invalid("tar numeric field was not a number"))
}

#[derive(Clone, Copy)]
pub struct EntryType(u8);

impl EntryType {
    pub fn is_dir(self) -> bool {
        self.0 == b'5'
    }
}

pub struct Header([u8; 512]);

impl Header {
    pub fn entry_type(&self) -> EntryType {
        EntryType(self.0[156])
    }

    /// The member's size as the header states it (the full size of a sparse file).
    pub fn size(&self) -> io::Result<u64> {
        if self.0[156] != b'S' {
            return number(&self.0[124..136]);
        }
        if !self.is_gnu() {
            return Err(invalid("sparse header was not a gnu header"));
        }
        number(&self.0[483..495])
    }

    fn is_ustar(&self) -> bool {
        &self.0[257..265] == b"ustar\x0000"
    }

    fn is_gnu(&self) -> bool {
        &self.0[257..265] == b"ustar  \0"
    }

    fn checksum_ok(&self) -> io::Result<bool> {
        let want = number(&self.0[148..156])? as u32;
        let counted = || self.0[..148].iter().chain(&self.0[156..]);
        let unsigned: u32 = counted().map(|&b| u32::from(b)).sum::<u32>() + 8 * 32;
        // Some historic tars summed signed chars.
        let signed: i64 = counted().map(|&b| i64::from(b as i8)).sum::<i64>() + 8 * 32;
        Ok(unsigned == want || signed == i64::from(want))
    }
}

/// `"<len> <key>=<value>\n"` records; `None` marks a malformed one.
fn pax_records(data: &[u8]) -> impl Iterator<Item = Option<(&[u8], &[u8])>> {
    data.split(|&b| b == b'\n')
        .take_while(|line| !line.is_empty())
        .map(|line| {
            let space = line.iter().position(|&b| b == b' ')?;
            let len: usize = std::str::from_utf8(&line[..space]).ok()?.parse().ok()?;
            let record = &line[space + 1..];
            let eq = record.iter().position(|&b| b == b'=')?;
            (len == line.len() + 1).then(|| (&record[..eq], &record[eq + 1..]))
        })
}

fn pax_size(data: &[u8]) -> Option<u64> {
    for record in pax_records(data) {
        let (key, value) = record?;
        if key == b"size" {
            return std::str::from_utf8(value).ok()?.parse().ok();
        }
    }
    None
}

pub struct Archive<R> {
    source: RefCell<Source<R>>,
}

impl<R: Read> Archive<R> {
    pub fn new(src: R) -> Self {
        Archive {
            source: RefCell::new(Source { src, pos: 0 }),
        }
    }

    pub fn into_inner(self) -> R {
        self.source.into_inner().src
    }

    /// The members in order. An entry's data is readable until the next one is
    /// taken. The first error ends the iteration.
    pub fn entries(&mut self) -> io::Result<Entries<'_, R>> {
        Ok(Entries {
            source: &self.source,
            next: 0,
            done: false,
        })
    }
}

pub struct Entries<'a, R> {
    source: &'a RefCell<Source<R>>,
    /// Where the next header starts.
    next: u64,
    done: bool,
}

pub struct Entry<'a, R> {
    source: &'a RefCell<Source<R>>,
    header: Header,
    /// Where the next unread byte of this member sits, and how many are left.
    at: u64,
    left: u64,
    long_name: Option<Vec<u8>>,
    pax: Option<Vec<u8>>,
}

impl<'a, R: Read> Entries<'a, R> {
    /// One header block and the extent of its data, extensions not yet applied.
    fn raw(&mut self, pax: Option<&[u8]>) -> io::Result<Option<Entry<'a, R>>> {
        let mut source = self.source.borrow_mut();
        source.skip_to(self.next)?;
        let mut header = Header([0; 512]);
        // A zero block ends the archive.
        if !source.block(&mut header.0)? || header.0 == [0; 512] {
            return Ok(None);
        }
        if !header.checksum_ok()? {
            return Err(invalid("archive header checksum mismatch"));
        }
        let mut size = number(&header.0[124..136])?;
        if !matches!(header.0[156], b'L' | b'K' | b'x' | b'g') {
            size = pax.and_then(pax_size).unwrap_or(size);
        }
        let at = source.pos;
        self.next = size
            .checked_next_multiple_of(BLOCK)
            .and_then(|padded| at.checked_add(padded))
            .ok_or_else(|| invalid("tar size overflow"))?;
        Ok(Some(Entry {
            source: self.source,
            header,
            at,
            left: size,
            long_name: None,
            pax: None,
        }))
    }

    /// The next member, with the long-name and PAX blocks before it folded in.
    fn member(&mut self) -> io::Result<Option<Entry<'a, R>>> {
        let mut long_name = None;
        let mut long_link = false;
        let mut pax: Option<Vec<u8>> = None;
        let mut extended = false;
        loop {
            let Some(mut entry) = self.raw(pax.as_deref())? else {
                if extended {
                    return Err(invalid("tar extension without the member it describes"));
                }
                return Ok(None);
            };
            let kind = entry.header.0[156];
            let recognised = entry.header.is_ustar() || entry.header.is_gnu();
            if kind == b'g' && extended {
                return Err(invalid("pax global header between extension and member"));
            }
            if recognised && matches!(kind, b'L' | b'K' | b'x') {
                let twice = match kind {
                    b'L' => long_name.is_some(),
                    b'K' => long_link,
                    _ => pax.is_some(),
                };
                if twice {
                    return Err(invalid("two tar extensions for the same member"));
                }
                if entry.left > MAX_EXTENSION {
                    return Err(invalid("tar extension too large"));
                }
                let mut data = Vec::new();
                entry.read_to_end(&mut data)?;
                match kind {
                    b'L' => long_name = Some(data),
                    b'K' => long_link = true,
                    _ => pax = Some(data),
                }
                extended = true;
                continue;
            }
            if kind == b'S' {
                self.skip_sparse_map(&mut entry)?;
            }
            entry.long_name = long_name;
            entry.pax = pax;
            return Ok(Some(entry));
        }
    }

    /// A GNU sparse member may continue its block map in extra blocks before the data.
    fn skip_sparse_map(&mut self, entry: &mut Entry<'a, R>) -> io::Result<()> {
        if !entry.header.is_gnu() {
            return Err(invalid("sparse entry type listed but not GNU header"));
        }
        let mut more = entry.header.0[482] == 1;
        let mut block = [0; 512];
        while more {
            if !self.source.borrow_mut().block(&mut block)? {
                return Err(truncated("failed to read sparse extension"));
            }
            self.next = self.next.saturating_add(BLOCK);
            entry.at += BLOCK;
            more = block[504] == 1;
        }
        Ok(())
    }
}

impl<'a, R: Read> Iterator for Entries<'a, R> {
    type Item = io::Result<Entry<'a, R>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let item = self.member().transpose();
        self.done = !matches!(item, Some(Ok(_)));
        item
    }
}

impl<R: Read> Entry<'_, R> {
    pub fn header(&self) -> &Header {
        &self.header
    }

    fn path_bytes(&self) -> Cow<'_, [u8]> {
        if let Some(name) = &self.long_name {
            return name.strip_suffix(&[0]).unwrap_or(name).into();
        }
        let pax = self
            .pax
            .as_deref()
            .and_then(|data| pax_records(data).flatten().find(|(key, _)| *key == b"path"));
        if let Some((_, path)) = pax {
            return path.into();
        }
        let name = until_nul(&self.header.0[..100]);
        let prefix = until_nul(&self.header.0[345..500]);
        if !self.header.is_ustar() || prefix.is_empty() {
            return name.into();
        }
        [prefix, b"/", name].concat().into()
    }

    #[cfg(unix)]
    pub fn path(&self) -> io::Result<Cow<'_, Path>> {
        use std::ffi::OsStr;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        Ok(match self.path_bytes() {
            Cow::Borrowed(b) => Cow::Borrowed(Path::new(OsStr::from_bytes(b))),
            Cow::Owned(b) => Cow::Owned(std::ffi::OsString::from_vec(b).into()),
        })
    }

    #[cfg(not(unix))]
    pub fn path(&self) -> io::Result<Cow<'_, Path>> {
        let text = String::from_utf8(self.path_bytes().into_owned())
            .map_err(|_| invalid("only Unicode paths are supported"))?;
        Ok(Cow::Owned(text.into()))
    }
}

impl<R: Read> Read for Entry<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let want = self.left.min(buf.len() as u64) as usize;
        if want == 0 {
            return Ok(0);
        }
        let mut source = self.source.borrow_mut();
        if source.pos != self.at {
            return Err(invalid("tar member read after moving on"));
        }
        let n = source.read(&mut buf[..want])?;
        if n == 0 {
            return Err(truncated("tar member cut off"));
        }
        self.at += n as u64;
        self.left -= n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::Archive;
    use std::io::Read;

    fn block(name: &[u8], kind: u8, data: &[u8]) -> Vec<u8> {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name);
        h[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        h[156] = kind;
        h[257..265].copy_from_slice(b"ustar\x0000");
        h[148..156].fill(b' ');
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut out = h.to_vec();
        out.extend(data);
        out.resize(out.len().next_multiple_of(512), 0);
        out
    }

    fn list(data: &[u8]) -> Vec<(String, u64, bool, Vec<u8>)> {
        let mut ar = Archive::new(data);
        let mut out = Vec::new();
        for entry in ar.entries().unwrap() {
            let Ok(mut e) = entry else { break };
            let mut body = Vec::new();
            let _ = e.read_to_end(&mut body);
            let name = e.path().unwrap().to_string_lossy().into_owned();
            let h = e.header();
            out.push((name, h.size().unwrap_or(0), h.entry_type().is_dir(), body));
        }
        out
    }

    #[test]
    fn plain_long_and_pax_members() {
        let long = "x".repeat(200);
        let mut tar = block(b"dir/", b'5', b"");
        tar.extend(block(b"a", b'0', b"hello"));
        tar.extend(block(
            b"././@LongLink",
            b'L',
            format!("{long}\0").as_bytes(),
        ));
        tar.extend(block(b"short", b'0', b"1"));
        let rec = b"12 path=p/q\n";
        tar.extend(block(b"PaxHeader", b'x', rec));
        tar.extend(block(b"other", b'0', b"22"));
        tar.extend([0; 1024]);
        assert_eq!(
            list(&tar),
            [
                ("dir/".into(), 0, true, vec![]),
                ("a".into(), 5, false, b"hello".to_vec()),
                (long, 1, false, b"1".to_vec()),
                ("p/q".into(), 2, false, b"22".to_vec()),
            ]
        );
    }

    #[test]
    fn damage_ends_the_listing() {
        let mut tar = block(b"a", b'0', &[7; 600]);
        tar.extend(block(b"b", b'0', b"x"));
        for n in 0..tar.len() {
            assert!(list(&tar[..n]).len() <= 2);
        }
        for at in 0..512 {
            let mut bad = tar.clone();
            bad[at] ^= 0x55;
            list(&bad);
        }
        // A size near u64::MAX must not wrap around into a loop.
        let mut huge = block(b"h", b'0', b"");
        huge[124..136].copy_from_slice(&[0xff; 12]);
        huge[148..156].fill(b' ');
        let sum: u32 = huge.iter().map(|&b| u32::from(b)).sum();
        huge[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        assert!(list(&huge).is_empty());
    }
}
