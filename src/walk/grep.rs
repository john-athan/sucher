//! `content:`, the first line of a file that holds a literal.
//!
//! Smart case: without an uppercase letter the literal matches under Unicode
//! simple case folding, so `k` finds the Kelvin sign and `s` the long s.
//!
//! Reading follows ripgrep's line searcher where the difference would show: a
//! UTF-16 file with a byte order mark is decoded, and the read that brings the
//! first NUL ends the search, so lines read before it still count.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

/// Open a regular file, following symlinks. Opened without blocking and then
/// asked what it is: a FIFO or device would block or never end.
fn open_regular(path: &Path) -> Option<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        // `O_NONBLOCK`: Linux has its own value, the BSDs share one.
        const NONBLOCK: i32 = if cfg!(any(target_os = "linux", target_os = "android")) {
            0o4000
        } else {
            0x4
        };
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, NONBLOCK);
    }
    let file = options.open(path).ok()?;
    file.metadata().is_ok_and(|md| md.is_file()).then_some(file)
}

/// Read buffer. Its size decides which lines of a binary file are still seen.
const BUFFER: usize = 64 * 1024;
/// A longer line is searched in pieces, so memory stays bounded.
const MAX_LINE: usize = 8 << 20;
/// What is kept of such a line for the result row.
const HEAD: usize = 64 * 1024;

/// One byte at a fixed offset of every match, and what it can be.
#[derive(Clone, Copy)]
struct Probe {
    offset: usize,
    bytes: [u8; 4],
}

impl Probe {
    fn is(self, x: u8) -> bool {
        let [a, b, c, d] = self.bytes;
        (x == a) | (x == b) | (x == c) | (x == d)
    }
}

/// A compiled `content:` term. Build it once per search.
pub struct Needle {
    /// For each character of the term, the UTF-8 spellings it matches.
    chars: Vec<Vec<Vec<u8>>>,
    /// Set when every spelling is one byte: the two choices at each offset.
    flat: Option<Vec<[u8; 2]>>,
    /// The two rarest looking bytes, tested together to find candidates.
    probes: [Probe; 2],
    /// The shortest and the longest a match can be, in bytes.
    min_len: usize,
    max_len: usize,
}

impl Needle {
    pub fn new(term: &str) -> Needle {
        let fold_case = !term.chars().any(char::is_uppercase);
        let wanted: Vec<char> = term.chars().collect();
        let classes = match fold_case {
            true => case_classes(&wanted),
            false => wanted.iter().map(|&c| vec![c]).collect(),
        };
        let chars: Vec<Vec<Vec<u8>>> = classes
            .iter()
            .map(|class| class.iter().map(|c| c.to_string().into_bytes()).collect())
            .collect();
        let width = |spellings: &[Vec<u8>], pick: fn(usize, usize) -> usize| {
            spellings.iter().map(Vec::len).reduce(pick).unwrap_or(0)
        };
        let min_len = chars.iter().map(|c| width(c, usize::min)).sum();
        let max_len = chars.iter().map(|c| width(c, usize::max)).sum();
        let flat = chars
            .iter()
            .map(|c| {
                let single = c.len() <= 2 && c.iter().all(|s| s.len() == 1);
                single.then(|| [c[0][0], c[c.len() - 1][0]])
            })
            .collect();
        Needle {
            probes: probes(&chars),
            chars,
            flat,
            min_len,
            max_len,
        }
    }

    fn matches_at(&self, hay: &[u8]) -> bool {
        if let Some(flat) = &self.flat {
            return hay.len() >= flat.len()
                && hay
                    .iter()
                    .zip(flat)
                    .all(|(&x, &[a, b])| (x == a) | (x == b));
        }
        let mut rest = hay;
        self.chars.iter().all(|spellings| {
            let Some(s) = spellings.iter().find(|s| rest.starts_with(s)) else {
                return false;
            };
            rest = &rest[s.len()..];
            true
        })
    }

    /// Offset of the first match.
    fn find(&self, hay: &[u8]) -> Option<usize> {
        let [p, q] = self.probes;
        // One past the last offset a match can start at.
        let starts = (hay.len() + 1).saturating_sub(self.min_len.max(1));
        let far = p.offset.max(q.offset);
        let mut at = 0;
        // Blocks without a candidate are skipped by a loop the compiler
        // vectorizes.
        while at + 32 <= starts && at + far + 32 <= hay.len() {
            let a = &hay[at + p.offset..][..32];
            let b = &hay[at + q.offset..][..32];
            let any = a
                .iter()
                .zip(b)
                .fold(0, |found, (&x, &y)| found | u8::from(p.is(x) & q.is(y)));
            if any != 0 {
                for i in 0..32 {
                    if p.is(a[i]) && q.is(b[i]) && self.matches_at(&hay[at + i..]) {
                        return Some(at + i);
                    }
                }
            }
            at += 32;
        }
        (at..starts).find(|&i| self.matches_at(&hay[i..]))
    }
}

/// Pick the probes among the bytes whose offset in a match is certain: those of
/// the leading characters that have one width, and the first byte after them.
fn probes(chars: &[Vec<Vec<u8>>]) -> [Probe; 2] {
    let mut certain: Vec<Probe> = Vec::new();
    let mut offset = 0;
    for spellings in chars {
        let width = spellings[0].len();
        let fixed = spellings.iter().all(|s| s.len() == width);
        for i in 0..if fixed { width } else { 1 } {
            if spellings.len() <= 4 {
                let bytes = std::array::from_fn(|n| spellings[n.min(spellings.len() - 1)][i]);
                certain.push(Probe { offset, bytes });
            }
            offset += 1;
        }
        if !fixed {
            break;
        }
    }
    // Every byte passes: only reachable through an empty term.
    let none = Probe {
        offset: 0,
        bytes: [0; 4],
    };
    let rank = |p: &Probe| p.bytes.iter().map(|&b| commonness(b)).max();
    let Some(&first) = certain.iter().min_by_key(|p| rank(p)) else {
        return [none; 2];
    };
    // The second one should tell something new: another byte, far away.
    let second = certain
        .iter()
        .filter(|p| p.offset != first.offset)
        .min_by_key(|p| {
            let same = p.bytes == first.bytes;
            (same, rank(p), usize::MAX - p.offset.abs_diff(first.offset))
        });
    [first, *second.unwrap_or(&first)]
}

/// A rough frequency rank of a byte in text and source code; lower is rarer.
fn commonness(b: u8) -> u8 {
    const COMMON: &[u8] = b"zqxjkvbywgpfmucdlhrsnioate ";
    match b {
        // UTF-8 lead bytes repeat all over a text in their script.
        0xc0.. => 20,
        0x80.. => 8,
        _ => COMMON
            .iter()
            .position(|&c| c == b.to_ascii_lowercase())
            .map_or(4, |p| p as u8 + 1),
    }
}

/// The index of the first byte equal to `wanted`.
fn find_byte(hay: &[u8], wanted: u8) -> Option<usize> {
    let mut skipped = 0;
    for block in hay.as_chunks::<32>().0 {
        if block.iter().fold(0, |f, &x| f | u8::from(x == wanted)) != 0 {
            break;
        }
        skipped += 32;
    }
    let rest = &hay[skipped..];
    rest.iter().position(|&x| x == wanted).map(|i| skipped + i)
}

/// The index of the last byte equal to `wanted`.
fn rfind_byte(hay: &[u8], wanted: u8) -> Option<usize> {
    let mut end = hay.len();
    for block in hay.rchunks_exact(32) {
        if block.iter().fold(0, |f, &x| f | u8::from(x == wanted)) != 0 {
            break;
        }
        end -= 32;
    }
    hay[..end].iter().rposition(|&x| x == wanted)
}

/// Unicode's simple case folding of one character, derived from std's case
/// mappings. `tests/oracle.rs` compares every code point with `regex-syntax`.
fn fold(c: char) -> char {
    fn single(mut it: impl Iterator<Item = char>) -> Option<char> {
        let first = it.next()?;
        it.next().is_none().then_some(first)
    }
    match c {
        // Turkic dotted and dotless i fold only in that locale.
        '\u{130}' | '\u{131}' => c,
        // Capital sharp s: std maps the small one up to "SS".
        '\u{1e9e}' => '\u{df}',
        // Pairs that are equivalent only through their decompositions.
        '\u{1fd3}' => '\u{390}',
        '\u{1fe3}' => '\u{3b0}',
        '\u{fb05}' => '\u{fb06}',
        _ => {
            let upper = single(c.to_uppercase()).unwrap_or(c);
            single(upper.to_lowercase()).unwrap_or(c)
        }
    }
}

/// For each wanted character, every character that folds like it. One pass over
/// all of Unicode, once per search.
fn case_classes(wanted: &[char]) -> Vec<Vec<char>> {
    let folded: Vec<char> = wanted.iter().map(|&c| fold(c)).collect();
    let mut distinct = folded.clone();
    distinct.sort_unstable();
    distinct.dedup();
    let mut members: Vec<Vec<char>> = vec![Vec::new(); distinct.len()];
    // No case pairs live above the SMP.
    for c in (0..0x20000).filter_map(char::from_u32) {
        if let Ok(i) = distinct.binary_search(&fold(c)) {
            members[i].push(c);
        }
    }
    wanted
        .iter()
        .zip(&folded)
        .map(|(&c, f)| match distinct.binary_search(f) {
            Ok(i) if members[i].contains(&c) => members[i].clone(),
            _ => vec![c],
        })
        .collect()
}

/// The reusable buffers of one worker.
#[derive(Default)]
pub struct Searcher {
    buf: Vec<u8>,
}

impl Searcher {
    /// The 1-based number and the text (terminator included) of the first line of
    /// `path` holding the needle. `None` also for unreadable and binary files.
    pub fn first_match(&mut self, needle: &Needle, path: &Path) -> Option<(u64, String)> {
        let file = open_regular(path)?;
        self.search(needle, file).ok().flatten()
    }

    fn search(
        &mut self,
        needle: &Needle,
        mut file: impl Read,
    ) -> io::Result<Option<(u64, String)>> {
        let mut bom = [0; 3];
        let n = read_full(&mut file, &mut bom)?;
        let head = &bom[..n];
        let little = head.starts_with(&[0xff, 0xfe]);
        if n == 3 && (little || head.starts_with(&[0xfe, 0xff])) {
            let rest = io::Cursor::new([bom[2]]).chain(file);
            return self.lines(needle, Utf16::new(rest, little));
        }
        // ripgrep hands these three bytes over as a read of their own.
        let head = if head == b"\xef\xbb\xbf" { &[] } else { head };
        self.lines(needle, Peeked { head, rest: file })
    }

    fn lines(&mut self, needle: &Needle, mut src: impl Read) -> io::Result<Option<(u64, String)>> {
        let buf = &mut self.buf;
        // A long line in an earlier file must not change this one's reads.
        buf.truncate(BUFFER);
        buf.resize(BUFFER, 0);
        let mut end = 0;
        let mut number = 1;
        // State of a line longer than MAX_LINE, whose start is already gone.
        let mut head: Option<Vec<u8>> = None;
        let mut hit_in_head = false;
        loop {
            if end == buf.len() {
                if end < MAX_LINE {
                    buf.resize(end * 2, 0);
                } else {
                    hit_in_head |= needle.find(&buf[..end]).is_some();
                    head.get_or_insert_with(|| buf[..HEAD].to_vec());
                    // Keep enough to find a match across the cut.
                    let keep = needle.max_len.min(end / 2);
                    buf.copy_within(end - keep..end, 0);
                    end = keep;
                }
            }
            let n = match src.read(&mut buf[end..]) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            let new = &buf[end..end + n];
            if find_byte(new, 0).is_some() {
                return Ok(None);
            }
            let newline = rfind_byte(new, b'\n');
            let old = end;
            end += n;
            let complete = match newline {
                Some(i) => old + i + 1,
                None if n == 0 => end,
                None => continue,
            };
            let mut from = 0;
            if let Some(line) = head.take() {
                // The rest of the long line comes first.
                let stop = line_end(&buf[..complete], 0);
                if hit_in_head || needle.find(&buf[..stop]).is_some() {
                    return Ok(Some(found(number, &line)));
                }
                number += 1;
                from = stop;
            }
            let block = &buf[from..complete];
            if let Some(at) = needle.find(block) {
                let start = rfind_byte(&block[..at], b'\n').map_or(0, |i| i + 1);
                number += count_lines(&block[..start]);
                return Ok(Some(found(number, &block[start..line_end(block, at)])));
            }
            if n == 0 {
                return Ok(None);
            }
            number += count_lines(block);
            buf.copy_within(complete..end, 0);
            end -= complete;
        }
    }
}

fn found(number: u64, line: &[u8]) -> (u64, String) {
    (number, String::from_utf8_lossy(line).into_owned())
}

fn line_end(block: &[u8], at: usize) -> usize {
    find_byte(&block[at..], b'\n').map_or(block.len(), |i| at + i + 1)
}

fn count_lines(block: &[u8]) -> u64 {
    block.iter().filter(|&&b| b == b'\n').count() as u64
}

fn read_full(src: &mut impl Read, mut buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while !buf.is_empty() {
        match src.read(buf) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                buf = &mut buf[n..];
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

/// The bytes already taken for BOM sniffing, then the file.
struct Peeked<'a, R> {
    head: &'a [u8],
    rest: R,
}

impl<R: Read> Read for Peeked<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.head.is_empty() {
            return self.rest.read(out);
        }
        let n = self.head.len().min(out.len());
        out[..n].copy_from_slice(&self.head[..n]);
        self.head = &self.head[n..];
        Ok(n)
    }
}

/// UTF-16 to UTF-8, broken units becoming U+FFFD.
struct Utf16<R> {
    src: R,
    little: bool,
    raw: Vec<u8>,
    out: Vec<u8>,
    taken: usize,
    /// A high surrogate waiting for its other half.
    high: Option<u16>,
    start: bool,
    done: bool,
}

impl<R: Read> Utf16<R> {
    fn new(src: R, little: bool) -> Self {
        Utf16 {
            src,
            little,
            raw: Vec::new(),
            out: Vec::new(),
            taken: 0,
            high: None,
            start: true,
            done: false,
        }
    }

    fn push(&mut self, c: char) {
        self.out
            .extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    }

    fn unit(&mut self, unit: u16) {
        // A second byte order mark is dropped as well.
        if std::mem::take(&mut self.start) && unit == 0xfeff {
            return;
        }
        if let Some(high) = self.high.take() {
            if (0xdc00..0xe000).contains(&unit) {
                let c = 0x10000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(unit) - 0xdc00);
                self.push(char::from_u32(c).unwrap_or('\u{fffd}'));
                return;
            }
            self.push('\u{fffd}');
        }
        if (0xd800..0xdc00).contains(&unit) {
            self.high = Some(unit);
        } else {
            self.push(char::from_u32(u32::from(unit)).unwrap_or('\u{fffd}'));
        }
    }

    fn refill(&mut self) -> io::Result<()> {
        self.out.clear();
        self.taken = 0;
        let mut chunk = [0; 8192];
        let n = self.src.read(&mut chunk)?;
        self.raw.extend_from_slice(&chunk[..n]);
        let raw = std::mem::take(&mut self.raw);
        let (pairs, rest) = raw.as_chunks::<2>();
        self.raw = rest.to_vec();
        for &p in pairs {
            self.unit(match self.little {
                true => u16::from_le_bytes(p),
                false => u16::from_be_bytes(p),
            });
        }
        if n == 0 {
            self.done = true;
            if self.high.take().is_some() || !self.raw.is_empty() {
                self.push('\u{fffd}');
            }
        }
        Ok(())
    }
}

impl<R: Read> Read for Utf16<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.taken == self.out.len() && !self.done {
            self.refill()?;
        }
        let n = (self.out.len() - self.taken).min(out.len());
        out[..n].copy_from_slice(&self.out[self.taken..self.taken + n]);
        self.taken += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grep(term: &str, data: &[u8]) -> Option<(u64, String)> {
        Searcher::default()
            .search(&Needle::new(term), data)
            .unwrap()
    }

    fn line(term: &str, data: &str) -> Option<u64> {
        grep(term, data.as_bytes()).map(|h| h.0)
    }

    #[test]
    fn smart_case_folds_like_unicode() {
        assert_eq!(line("needle", "x\nNeEdLe\n"), Some(2));
        assert_eq!(line("Needle", "needle\n"), None);
        assert_eq!(line("kelvin", "\u{212a}ELVIN"), Some(1));
        assert_eq!(line("stra\u{df}e", "STRA\u{1e9e}E"), Some(1));
        assert_eq!(line("\u{3c3}\u{3c3}", "\u{3a3}\u{3c2}"), Some(1));
        assert_eq!(line("i", "\u{130}\u{131}"), None);
        assert_eq!(line("a.*", "abc\na.*"), Some(2));
    }

    #[test]
    fn find_agrees_with_a_plain_scan() {
        let terms = [
            "a",
            "ab",
            "abab",
            "aaaaaaaab",
            "\u{f6}f",
            "k\u{f6}",
            "sss",
            "Ab",
        ];
        let pieces = [
            "a", "b", "A", "f", "k", "s", "\u{f6}", "\u{d6}", "\u{212a}", "\u{17f}", "\n",
        ];
        let needles = terms.map(Needle::new);
        let mut n = 7usize;
        for round in 0..3000 {
            let mut hay = Vec::new();
            for _ in 0..round % 90 {
                n = n.wrapping_mul(1_103_515_245).wrapping_add(12345);
                hay.extend_from_slice(pieces[(n >> 16) % pieces.len()].as_bytes());
            }
            for (term, needle) in terms.iter().zip(&needles) {
                let slow = (0..hay.len()).find(|&i| needle.matches_at(&hay[i..]));
                assert_eq!(needle.find(&hay), slow, "{term} {hay:?}");
            }
        }
    }

    #[test]
    fn lines_bom_and_utf16() {
        assert_eq!(grep("b", b"a\r\nb\r\nc"), Some((2, "b\r\n".into())));
        assert_eq!(grep("a", b"\xef\xbb\xbfa"), Some((1, "a".into())));
        assert_eq!(grep("hi", b"\xff\xfe\n\0h\0i\0"), Some((2, "hi".into())));
        assert_eq!(
            grep("hi", b"\xfe\xff\0h\0i\xd8"),
            Some((1, "hi\u{fffd}".into()))
        );
        assert_eq!(grep("x", b"a\xffx\n"), Some((1, "a\u{fffd}x\n".into())));
    }

    #[test]
    fn a_nul_ends_the_search_at_the_read_that_brings_it() {
        assert_eq!(grep("hit", b"hit\n\0"), None);
        // The three sniffed bytes are a read of their own.
        assert_eq!(grep("a", b"a\n\n\0"), Some((1, "a\n".into())));
        let mut data = b"hit\n".to_vec();
        data.resize(BUFFER * 2, b'\n');
        data.push(0);
        assert_eq!(grep("hit", &data).map(|h| h.0), Some(1));
    }

    #[test]
    fn a_line_longer_than_the_limit_is_still_searched() {
        for at in [5, MAX_LINE - 3, MAX_LINE + 100, 3 * MAX_LINE] {
            let mut data = b"first\n".to_vec();
            data.resize(data.len() + at, b'.');
            data.extend_from_slice(b"needle");
            data.resize(data.len() + MAX_LINE, b'.');
            data.extend_from_slice(b"\nneedle 2\n");
            let (number, text) = grep("needle", &data).unwrap();
            assert_eq!(number, 2, "{at}");
            assert!(text.starts_with("...") && text.len() <= MAX_LINE * 2);
            assert_eq!(grep("2", &data).map(|h| h.0), Some(3));
        }
    }

    #[test]
    fn mangled_input_never_panics() {
        let seed = "\u{feff}alpha beta\n\u{212a}elvin \u{df}\r\ngamma\n".repeat(20);
        let utf16: Vec<u8> = seed.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let needle = Needle::new("kelvin");
        let mut searcher = Searcher::default();
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        for i in 0..4000 {
            let mut data = if i % 2 == 0 {
                seed.clone().into_bytes()
            } else {
                utf16.clone()
            };
            for _ in 0..=next(8) {
                let at = next(data.len());
                data[at] ^= 1 << next(8);
            }
            data.truncate(next(data.len()) + 1);
            let _ = searcher.search(&needle, data.as_slice()).unwrap();
        }
    }
}
