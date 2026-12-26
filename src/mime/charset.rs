//! MIME charset labels and their decoders, matching what browsers (and so the
//! senders) mean by each label. Single-byte charsets, UTF-7 and UTF-16 are done
//! here; the CJK ones split the bytes into characters here and ask the platform's
//! iconv only for the mapping, so error handling does not depend on the libc.

use super::tables::{BIG5_OVERRIDES, GB18030_OVERRIDES, LABELS};

const BAD: char = '\u{FFFD}';

#[derive(Clone, Copy, Default)]
pub(crate) enum Charset {
    /// Also for a missing or unknown label.
    #[default]
    Utf8,
    Utf7,
    /// Byte order from the mark, little-endian without one.
    Utf16,
    Utf16Le,
    Utf16Be,
    Table(&'static [u16; 128]),
    /// A table charset that still lets a byte order mark win.
    Dos(&'static [u16; 128]),
    XUserDefined,
    Replacement,
    ShiftJis,
    Big5,
    EucJp,
    EucKr,
    Gb18030,
    Iso2022Jp,
}

impl Charset {
    pub(crate) fn from_label(label: &str) -> Charset {
        let label = label.as_bytes();
        LABELS
            .iter()
            .find(|(_, names)| {
                names
                    .split(' ')
                    .any(|name| name.as_bytes().eq_ignore_ascii_case(label))
            })
            .map_or(Charset::Utf8, |(charset, _)| *charset)
    }

    /// Appends the text; whatever is not valid in the charset becomes U+FFFD.
    pub(crate) fn decode_into(self, bytes: &[u8], out: &mut String) {
        match self {
            Charset::Utf8 => out.push_str(&String::from_utf8_lossy(bytes)),
            Charset::Utf7 => utf7(bytes, out),
            Charset::Utf16 => match bytes {
                [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes, out),
                [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes, out),
                _ => utf16(bytes, u16::from_le_bytes, out),
            },
            Charset::Utf16Le => utf16(bytes, u16::from_le_bytes, out),
            Charset::Utf16Be => utf16(bytes, u16::from_be_bytes, out),
            Charset::Table(upper) => table(upper, bytes, out),
            // Every other charset sniffs a byte order mark first.
            _ => match bytes {
                [0xEF, 0xBB, 0xBF, rest @ ..] => out.push_str(&String::from_utf8_lossy(rest)),
                [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes, out),
                [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes, out),
                _ => self.decode_sniffed(bytes, out),
            },
        }
    }

    fn decode_sniffed(self, bytes: &[u8], out: &mut String) {
        match self {
            Charset::Dos(upper) => table(upper, bytes, out),
            Charset::XUserDefined => out.extend(bytes.iter().map(|&b| match b {
                0..0x80 => char::from(b),
                _ => char::from_u32(0xF700 + u32::from(b)).unwrap_or(BAD),
            })),
            Charset::Replacement => {
                if !bytes.is_empty() {
                    out.push(BAD);
                }
            }
            Charset::Iso2022Jp => iso_2022_jp(bytes, out),
            _ if bytes.is_ascii() => out.push_str(&String::from_utf8_lossy(bytes)),
            Charset::ShiftJis => shift_jis(bytes, out),
            Charset::EucJp => euc_jp(bytes, out),
            Charset::EucKr => double_byte(bytes, out, EUC_KR),
            Charset::Big5 => double_byte(bytes, out, BIG5),
            Charset::Gb18030 => gb18030(bytes, out),
            _ => {}
        }
    }
}

fn table(upper: &[u16; 128], bytes: &[u8], out: &mut String) {
    out.extend(bytes.iter().map(|&b| match b.checked_sub(0x80) {
        None => char::from(b),
        Some(i) => char::from_u32(u32::from(upper[usize::from(i)])).unwrap_or(BAD),
    }));
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16, out: &mut String) {
    let (pairs, odd) = bytes.as_chunks::<2>();
    out.extend(char::decode_utf16(pairs.iter().map(|&p| unit(p))).map(|c| c.unwrap_or(BAD)));
    // A lone high surrogate before the odd byte already gave its U+FFFD.
    if !odd.is_empty()
        && !pairs
            .last()
            .is_some_and(|&p| (0xD800..=0xDBFF).contains(&unit(p)))
    {
        out.push(BAD);
    }
}

/// RFC 2152, lenient: 8-bit bytes read as Latin-1, an unterminated shift at
/// the end is dropped.
fn utf7(bytes: &[u8], out: &mut String) {
    struct Run {
        start: usize,
        bits: u32,
        count: u8,
        high: Option<u8>,
        lead: Option<u16>,
        has_units: bool,
    }
    impl Run {
        fn byte(&mut self, byte: u8, out: &mut String) {
            let Some(high) = self.high.take() else {
                self.high = Some(byte);
                return;
            };
            let unit = u16::from_be_bytes([high, byte]);
            self.has_units = true;
            if let Some(lead) = self.lead.take() {
                if (0xDC00..=0xDFFF).contains(&unit) {
                    out.extend(char::decode_utf16([lead, unit]).map(|c| c.unwrap_or(BAD)));
                    return;
                }
                out.push(BAD);
            }
            if (0xD800..=0xDBFF).contains(&unit) {
                self.lead = Some(unit);
            } else {
                out.push(char::from_u32(u32::from(unit)).unwrap_or(BAD));
            }
        }
    }
    let mut run: Option<Run> = None;
    for &byte in bytes {
        let Some(state) = run.as_mut() else {
            if byte == b'+' {
                run = Some(Run {
                    start: out.len(),
                    bits: 0,
                    count: 0,
                    high: None,
                    lead: None,
                    has_units: false,
                });
            } else {
                out.push(char::from(byte));
            }
            continue;
        };
        if let Some(value) = sextet(byte) {
            state.bits = (state.bits << 6) | u32::from(value);
            state.count += 1;
            if state.count == 4 {
                let [_, a, b, c] = state.bits.to_be_bytes();
                for x in [a, b, c] {
                    state.byte(x, out);
                }
                state.bits = 0;
                state.count = 0;
            }
            continue;
        }
        let bits = state.bits;
        match state.count {
            1 => state.byte((bits << 2) as u8, out),
            2 => state.byte((bits >> 4) as u8, out),
            3 => {
                state.byte((bits >> 10) as u8, out);
                state.byte((bits >> 2) as u8, out);
            }
            _ => {}
        }
        if state.has_units {
            if state.lead.is_some() {
                out.push(BAD);
            }
        } else if state.count > 0 || state.high.is_some() {
            out.push(BAD);
        } else {
            out.push('+');
        }
        if byte != b'-' {
            out.push(char::from(byte));
        }
        run = None;
    }
    if let Some(state) = run {
        out.truncate(state.start);
    }
}

/// The value of a base64 character. A table, because bodies are large.
pub(super) fn sextet(byte: u8) -> Option<u8> {
    const VALUES: [u8; 256] = {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut table = [0xFF; 256];
        let mut i = 0;
        while i < alphabet.len() {
            table[alphabet[i] as usize] = i as u8;
            i += 1;
        }
        table
    };
    let value = VALUES[usize::from(byte)];
    (value != 0xFF).then_some(value)
}

// ----------------------------------------------------------------- CJK

#[cfg(unix)]
mod sys {
    use std::ffi::{CStr, c_char, c_int, c_void};

    // glibc carries iconv itself, macOS and the BSDs ship it as libiconv.
    #[cfg_attr(target_vendor = "apple", link(name = "iconv"))]
    unsafe extern "C" {
        fn iconv_open(to: *const c_char, from: *const c_char) -> *mut c_void;
        fn iconv(
            cd: *mut c_void,
            inbuf: *mut *mut c_char,
            inleft: *mut usize,
            outbuf: *mut *mut c_char,
            outleft: *mut usize,
        ) -> usize;
        fn iconv_close(cd: *mut c_void) -> c_int;
    }

    /// One open conversion to UTF-8; closed on drop.
    pub(super) struct Iconv(*mut c_void);

    impl Iconv {
        pub(super) fn open(from: &CStr) -> Option<Iconv> {
            // SAFETY: both names are NUL-terminated and outlive the call.
            let cd = unsafe { iconv_open(c"UTF-8".as_ptr(), from.as_ptr()) };
            (cd as isize != -1).then_some(Iconv(cd))
        }

        /// The single character `bytes` (at most 4) stand for. None when they
        /// are invalid, or iconv could only approximate them.
        pub(super) fn char(&self, bytes: &[u8]) -> Option<char> {
            let mut input = [0u8; 4];
            input.get_mut(..bytes.len())?.copy_from_slice(bytes);
            let mut output = [0u8; 16];
            let mut in_ptr = input.as_mut_ptr().cast::<c_char>();
            let mut in_left = bytes.len();
            let mut out_ptr = output.as_mut_ptr().cast::<c_char>();
            let mut out_left = output.len();
            // SAFETY: the pointers and lengths describe the two local buffers,
            // iconv stays within them; the null call only resets the state.
            let result = unsafe {
                let null = std::ptr::null_mut();
                iconv(self.0, null, null.cast(), null, null.cast());
                iconv(
                    self.0,
                    &mut in_ptr,
                    &mut in_left,
                    &mut out_ptr,
                    &mut out_left,
                )
            };
            if result != 0 || in_left != 0 {
                return None;
            }
            let written = output.get(..output.len().checked_sub(out_left)?)?;
            std::str::from_utf8(written).ok()?.chars().next()
        }
    }

    impl Drop for Iconv {
        fn drop(&mut self) {
            // SAFETY: the handle came from iconv_open and is closed once.
            unsafe { iconv_close(self.0) };
        }
    }
}

/// Without iconv (Windows) the CJK charsets keep their ASCII and show U+FFFD
/// for everything else.
#[cfg(not(unix))]
mod sys {
    pub(super) struct Iconv;

    impl Iconv {
        pub(super) fn open(_from: &std::ffi::CStr) -> Option<Iconv> {
            None
        }

        pub(super) fn char(&self, _bytes: &[u8]) -> Option<char> {
            None
        }
    }
}

/// An iconv mapping that remembers its answers once a text is long enough to
/// repeat itself: asking costs far more than looking up.
struct Map {
    cd: Option<sys::Iconv>,
    asked: usize,
    /// By byte pair: 0 not asked yet, 1 unmapped, else the character + 2.
    known: Vec<u32>,
}

impl Map {
    fn open(from: &std::ffi::CStr) -> Map {
        Map {
            cd: sys::Iconv::open(from),
            asked: 0,
            known: Vec::new(),
        }
    }

    fn char(&mut self, bytes: &[u8]) -> Option<char> {
        let &[a, b] = bytes else {
            return self.cd.as_ref()?.char(bytes);
        };
        let key = usize::from(u16::from_be_bytes([a, b]));
        match self.known.get(key) {
            Some(1) => return None,
            Some(&c) if c > 1 => return char::from_u32(c - 2),
            _ => {}
        }
        let found = self.cd.as_ref()?.char(bytes);
        self.asked += 1;
        if self.asked == 256 {
            self.known = vec![0; 1 << 16];
        }
        if let Some(slot) = self.known.get_mut(key) {
            *slot = found.map_or(1, |c| u32::from(c) + 2);
        }
        found
    }
}

fn private_use(c: char) -> bool {
    ('\u{E000}'..='\u{F8FF}').contains(&c)
}

fn looked_up(overrides: &'static [(u16, &str)], key: u16) -> Option<&'static str> {
    overrides
        .binary_search_by_key(&key, |&(k, _)| k)
        .ok()
        .map(|i| overrides[i].1)
}

/// What differs between the lead/trail double-byte charsets.
#[derive(Clone, Copy)]
struct Double {
    iconv: &'static std::ffi::CStr,
    trail: fn(u8) -> bool,
    overrides: &'static [(u16, &'static str)],
}

const EUC_KR: Double = Double {
    iconv: c"CP949",
    trail: |b| (0x41..=0xFE).contains(&b),
    overrides: &[],
};

const BIG5: Double = Double {
    iconv: c"BIG5-HKSCS",
    trail: |b| matches!(b, 0x40..=0x7E | 0xA1..=0xFE),
    overrides: BIG5_OVERRIDES,
};

/// A lead byte 81..FE followed by a trail byte, everything else ASCII. An
/// invalid pair costs one U+FFFD and gives an ASCII trail byte back.
fn double_byte(bytes: &[u8], out: &mut String, set: Double) {
    let mut map = Map::open(set.iconv);
    let mut rest = bytes;
    while let Some((&lead, tail)) = rest.split_first() {
        rest = tail;
        if lead.is_ascii() {
            out.push(char::from(lead));
            continue;
        }
        if !(0x81..=0xFE).contains(&lead) {
            out.push(BAD);
            continue;
        }
        let Some((&trail, after)) = tail.split_first() else {
            out.push(BAD);
            break;
        };
        if (set.trail)(trail) {
            let key = u16::from_be_bytes([lead, trail]);
            if let Some(text) = looked_up(set.overrides, key) {
                out.push_str(text);
                rest = after;
                continue;
            }
            // Private use is iconv's filler for unassigned cells, and CP949
            // alone knows a2e8.
            let found = map
                .char(&[lead, trail])
                .filter(|&c| !private_use(c) && c != '\u{327E}');
            if let Some(c) = found {
                out.push(c);
                rest = after;
                continue;
            }
        }
        out.push(BAD);
        if !trail.is_ascii() {
            rest = after;
        }
    }
}

fn shift_jis(bytes: &[u8], out: &mut String) {
    let mut map = Map::open(c"CP932");
    let mut rest = bytes;
    while let Some((&lead, tail)) = rest.split_first() {
        rest = tail;
        match lead {
            0..=0x80 => out.push(char::from(lead)),
            0xA1..=0xDF => out.push(half_kana(lead)),
            0x81..=0x9F | 0xE0..=0xFC => {
                let Some((&trail, after)) = tail.split_first() else {
                    out.push(BAD);
                    break;
                };
                let found = matches!(trail, 0x40..=0x7E | 0x80..=0xFC)
                    .then(|| map.char(&[lead, trail]))
                    .flatten();
                out.push(found.unwrap_or(BAD));
                if found.is_some() || !trail.is_ascii() {
                    rest = after;
                }
            }
            _ => out.push(BAD),
        }
    }
}

/// Halfwidth katakana, byte A1..DF.
fn half_kana(byte: u8) -> char {
    char::from_u32(0xFF61 + u32::from(byte.saturating_sub(0xA1))).unwrap_or(BAD)
}

/// JIS X 0208 at (lead, trail), both A1..FE. Asked through CP932, which has
/// the same table as browsers (NEC row 13 included) where EUC-JP does not.
fn jis0208(map: &mut Map, lead: u8, trail: u8) -> Option<char> {
    let (row, cell) = (lead.checked_sub(0xA1)?, trail.checked_sub(0xA1)?);
    let first = row / 2 + if row < 62 { 0x81 } else { 0xC1 };
    let second = match row % 2 {
        0 => cell + if cell < 63 { 0x40 } else { 0x41 },
        _ => cell + 0x9F,
    };
    map.char(&[first, second]).filter(|&c| !private_use(c))
}

fn euc_jp(bytes: &[u8], out: &mut String) {
    let mut sjis = Map::open(c"CP932");
    let mut euc = Map::open(c"EUC-JP");
    let high = 0xA1..=0xFE;
    let mut rest = bytes;
    while let Some((&lead, tail)) = rest.split_first() {
        rest = tail;
        if lead.is_ascii() {
            out.push(char::from(lead));
            continue;
        }
        if !(matches!(lead, 0x8E | 0x8F) || high.contains(&lead)) {
            out.push(BAD);
            continue;
        }
        let Some((&second, mut after)) = tail.split_first() else {
            out.push(BAD);
            break;
        };
        let mut last = second;
        let found = if lead == 0x8E && (0xA1..=0xDF).contains(&second) {
            Some(half_kana(second))
        } else if lead == 0x8F && high.contains(&second) {
            // JIS X 0212, three bytes.
            let Some((&third, more)) = after.split_first() else {
                out.push(BAD);
                break;
            };
            (last, after) = (third, more);
            match (second, third) {
                (0xA2, 0xB7) => Some('\u{FF5E}'),
                _ if high.contains(&third) => euc
                    .char(&[lead, second, third])
                    .filter(|&c| !private_use(c)),
                _ => None,
            }
        } else if high.contains(&lead) && high.contains(&second) {
            jis0208(&mut sjis, lead, second)
        } else {
            None
        };
        out.push(found.unwrap_or(BAD));
        // The ASCII byte that broke the sequence is read again.
        rest = if found.is_none() && last.is_ascii() {
            &bytes[bytes.len() - after.len() - 1..]
        } else {
            after
        };
    }
}

fn gb18030(bytes: &[u8], out: &mut String) {
    let mut map = Map::open(c"GB18030");
    let lead_range = 0x81..=0xFE;
    let mut rest = bytes;
    while let Some((&first, tail)) = rest.split_first() {
        rest = tail;
        if first.is_ascii() {
            out.push(char::from(first));
        } else if first == 0x80 {
            out.push('\u{20AC}');
        } else if first == 0xFF {
            out.push(BAD);
        } else {
            match *tail {
                [] => out.push(BAD),
                [second @ 0x30..=0x39, ref more @ ..] => match *more {
                    [] | [0x81..=0xFE] => {
                        out.push(BAD);
                        break;
                    }
                    [third, fourth @ 0x30..=0x39, ref after @ ..]
                        if lead_range.contains(&third) =>
                    {
                        let quad = [first, second, third, fourth];
                        out.push(four_byte(quad, &mut map).unwrap_or(BAD));
                        rest = after;
                    }
                    // Broken sequence: only the lead byte is consumed.
                    _ => out.push(BAD),
                },
                [second, ref after @ ..] => {
                    let found = matches!(second, 0x40..=0x7E | 0x80..=0xFE).then(|| {
                        let key = u16::from_be_bytes([first, second]);
                        looked_up(GB18030_OVERRIDES, key)
                            .and_then(|text| text.chars().next())
                            .or_else(|| map.char(&[first, second]))
                    });
                    let found = found.flatten();
                    out.push(found.unwrap_or(BAD));
                    if found.is_some() || !second.is_ascii() {
                        rest = after;
                    }
                }
            }
        }
    }
}

fn four_byte(quad: [u8; 4], map: &mut Map) -> Option<char> {
    let [a, b, c, d] = quad.map(u32::from);
    let pointer = ((a - 0x81) * 10 + (b - 0x30)) * 1260 + (c - 0x81) * 10 + (d - 0x30);
    match pointer {
        7457 => Some('\u{E7C7}'),
        39418 => Some('\u{FFFE}'),
        39419 => Some('\u{FFFF}'),
        0..39420 => map.char(&quad),
        189_000..1_237_576 => char::from_u32(0x10000 + pointer - 189_000),
        _ => None,
    }
}

/// RFC 1468 as WHATWG decodes it.
fn iso_2022_jp(bytes: &[u8], out: &mut String) {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Ascii,
        Roman,
        Katakana,
        Lead,
    }
    let designation = |b: &[u8]| match b {
        [0x1B, b'(', b'B', ..] => Some(State::Ascii),
        [0x1B, b'(', b'J', ..] => Some(State::Roman),
        [0x1B, b'(', b'I', ..] => Some(State::Katakana),
        [0x1B, b'$', b'@' | b'B', ..] => Some(State::Lead),
        _ => None,
    };
    // Encoders switch charsets twice in a row; only the last switch counts.
    // Browsers report that as an error, the reference parser does not.
    let superseded = |at: usize| {
        designation(&bytes[at..]).is_some() && bytes.get(at + 3..).and_then(designation).is_some()
    };
    let mut map = Map::open(c"CP932");
    let mut state = State::Ascii;
    let mut just_switched = false;
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == 0x1B {
            if superseded(at) {
                at += 3;
            } else if let Some(next) = designation(&bytes[at..]) {
                if just_switched {
                    out.push(BAD);
                }
                (state, just_switched) = (next, true);
                at += 3;
            } else {
                out.push(BAD);
                just_switched = false;
                at += 1;
            }
            continue;
        }
        at += 1;
        just_switched = false;
        match state {
            State::Ascii | State::Roman => out.push(match byte {
                0x5C if state == State::Roman => '\u{A5}',
                0x7E if state == State::Roman => '\u{203E}',
                0x0E | 0x0F | 0x80.. => BAD,
                _ => char::from(byte),
            }),
            State::Katakana => out.push(match byte {
                0x21..=0x5F => half_kana(byte + 0x80),
                _ => BAD,
            }),
            State::Lead => {
                if !(0x21..=0x7E).contains(&byte) {
                    out.push(BAD);
                    continue;
                }
                match bytes.get(at) {
                    // An escape cuts the pair; it is handled next round.
                    None | Some(0x1B) => out.push(BAD),
                    Some(&trail) => {
                        at += 1;
                        let found = (0x21..=0x7E)
                            .contains(&trail)
                            .then(|| jis0208(&mut map, byte + 0x80, trail + 0x80))
                            .flatten();
                        out.push(found.unwrap_or(BAD));
                    }
                }
            }
        }
    }
}
