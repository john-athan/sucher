//! BIFF5 and BIFF8 ([MS-XLS]): a stream of records inside a compound file.
//! Globals come first (code page, formats, sheet list, shared strings), then
//! one substream per sheet. Formulas are not decoded, their cached results are
//! cells like any other.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use super::value::{CellErrorType, CellFormat, Data};
use super::{Budget, Error, Loaded, MAX_CELLS, Range, err};
use crate::mime::charset::Charset;

const FORMULA: u16 = 0x0006;
const EOF: u16 = 0x000A;
const DATE_MODE: u16 = 0x0022;
const FILE_PASS: u16 = 0x002F;
const CONTINUE: u16 = 0x003C;
const CODE_PAGE: u16 = 0x0042;
const BOUND_SHEET: u16 = 0x0085;
const MUL_RK: u16 = 0x00BD;
const RSTRING: u16 = 0x00D6;
const XF: u16 = 0x00E0;
const SST: u16 = 0x00FC;
const LABEL_SST: u16 = 0x00FD;
const DIMENSIONS: u16 = 0x0200;
const NUMBER: u16 = 0x0203;
const LABEL: u16 = 0x0204;
const BOOL_ERR: u16 = 0x0205;
const STRING: u16 = 0x0207;
const RK: u16 = 0x027E;
const FORMAT: u16 = 0x041E;
const BOF: u16 = 0x0809;

pub(super) fn open(path: &Path) -> Result<Loaded, Error> {
    let mut file = crate::cfb::open(path)?;
    let mut stream = Vec::new();
    let name = match file.entry("Workbook") {
        Ok(_) => "Workbook",
        Err(_) => "Book",
    };
    file.open_stream(name)?.read_to_end(&mut stream)?;
    workbook(&stream)
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn f64_at(b: &[u8]) -> f64 {
    let mut raw = [0; 8];
    raw.copy_from_slice(&b[..8]);
    f64::from_le_bytes(raw)
}

fn need(data: &[u8], len: usize, what: &str) -> Result<(), Error> {
    if data.len() < len {
        return err(format!("{what} record too short"));
    }
    Ok(())
}

/// One record, with the CONTINUE records that extend it.
struct Record<'a> {
    typ: u16,
    data: &'a [u8],
    more: std::vec::IntoIter<&'a [u8]>,
}

impl<'a> Record<'a> {
    fn continued(&mut self) -> bool {
        match self.more.next() {
            Some(data) => {
                self.data = data;
                true
            }
            None => false,
        }
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        match self.data.split_first_chunk::<N>() {
            Some((head, rest)) => {
                self.data = rest;
                Ok(*head)
            }
            None => err("shared string cut short"),
        }
    }

    fn skip(&mut self, mut len: usize) -> Result<(), Error> {
        while len > 0 {
            if self.data.is_empty() && !self.continued() {
                return err("CONTINUE record too short");
            }
            let n = len.min(self.data.len());
            self.data = &self.data[n..];
            len -= n;
        }
        Ok(())
    }
}

/// Takes the next record off the front of `stream`.
fn split<'a>(stream: &mut &'a [u8]) -> Result<(u16, &'a [u8]), Error> {
    let Some((head, rest)) = stream.split_first_chunk::<4>() else {
        return err("record header cut short");
    };
    let len = usize::from(u16_at(head, 2));
    let Some((data, rest)) = rest.split_at_checked(len) else {
        return err("record cut short");
    };
    *stream = rest;
    Ok((u16_at(head, 0), data))
}

fn next<'a>(stream: &mut &'a [u8]) -> Result<Option<Record<'a>>, Error> {
    if stream.is_empty() {
        return Ok(None);
    }
    let (typ, data) = split(stream)?;
    let mut more = Vec::new();
    while stream.len() > 4 && u16_at(stream, 0) == CONTINUE {
        more.push(split(stream)?.1);
    }
    Ok(Some(Record {
        typ,
        data,
        more: more.into_iter(),
    }))
}

/// How byte strings are read. BIFF8 strings say themselves whether they are
/// UTF-16 or its low bytes; only BIFF5 ones depend on the code page.
#[derive(Clone, Copy)]
enum Encoding {
    Utf16,
    Bytes(Charset),
}

impl Encoding {
    /// The code pages the `codepage` crate knows, as charset labels.
    fn from_codepage(page: u16) -> Result<Encoding, Error> {
        let label = match page {
            1200 | 1201 | 21010 => return Ok(Encoding::Utf16),
            65001 => "utf-8",
            874 => "windows-874",
            932 => "shift_jis",
            936 | 20936 | 51936 => "gbk",
            949 | 20949 | 51949 => "euc-kr",
            950 | 951 => "big5",
            1250..=1258 => return Ok(Self::label(&format!("windows-{page}"))),
            20932 => "euc-jp",
            54936 => "gb18030",
            50220..=50222 => "iso-2022-jp",
            50225 | 50227 | 52936 => "replacement",
            866 => "ibm866",
            20866 => "koi8-r",
            21866 => "koi8-u",
            10000 => "macintosh",
            10007 | 10017 => "x-mac-cyrillic",
            28591 => "windows-1252",
            28599 => "windows-1254",
            28601 => "windows-874",
            38598 => "iso-8859-8-i",
            28592..=28598 | 28600 | 28603..=28606 => {
                return Ok(Self::label(&format!("iso-8859-{}", page - 28590)));
            }
            _ => return err(format!("Codepage {page:X} not found")),
        };
        Ok(Self::label(label))
    }

    fn label(label: &str) -> Encoding {
        Encoding::Bytes(Charset::from_label(label))
    }

    /// Appends up to `len` characters from the front of `data`; `wide` is the
    /// string's own flag, where it has one. Returns characters and bytes used.
    fn decode(
        self,
        data: &[u8],
        len: usize,
        out: &mut String,
        wide: Option<bool>,
    ) -> (usize, usize) {
        match (wide, self) {
            (Some(true), _) => {
                let n = len.min(data.len() / 2);
                let (units, _) = data[..2 * n].as_chunks::<2>();
                let units = units.iter().map(|&u| u16::from_le_bytes(u));
                out.extend(char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')));
                (n, 2 * n)
            }
            (None, Encoding::Bytes(charset)) => {
                let n = len.min(data.len());
                decode_bytes(charset, &data[..n], out);
                (n, n)
            }
            // The low bytes of UTF-16, so each is its own code point.
            _ => {
                let n = len.min(data.len());
                out.extend(data[..n].iter().map(|&b| char::from(b)));
                (n, n)
            }
        }
    }
}

/// A BIFF5 string in its code page, as `encoding_rs` reads it. The mail
/// decoders differ from that in three places, mended here.
fn decode_bytes(charset: Charset, data: &[u8], out: &mut String) {
    match charset {
        // One replacement character for the whole string, whatever it holds.
        Charset::Replacement => {
            if !data.is_empty() {
                out.push('\u{FFFD}');
            }
        }
        // Single bytes: a hole among the C1 controls stays that control, and
        // KOI8-U has the Belarusian short u.
        Charset::Table(_) | Charset::Dos(_) => {
            // Some of these let a byte order mark win; a cell string does not.
            let charset = match charset {
                Charset::Dos(upper) => Charset::Table(upper),
                other => other,
            };
            let mut text = String::new();
            charset.decode_into(data, &mut text);
            let koi8u = matches!(charset, Charset::Table(upper) if upper[0x24] == 0x0454);
            out.extend(text.chars().zip(data).map(|(c, &b)| match (c, b) {
                ('\u{FFFD}', 0x80..0xA0) => char::from(b),
                (_, 0xAE) if koi8u => '\u{45E}',
                (_, 0xBE) if koi8u => '\u{40E}',
                _ => c,
            }));
        }
        // These decoders obey a byte order mark, a cell string does not:
        // something in front keeps one from being at the start.
        _ if matches!(data, [0xEF, 0xBB, ..] | [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..]) => {
            let mut text = String::new();
            charset.decode_into(&[b" ", data].concat(), &mut text);
            out.extend(text.chars().skip(1));
        }
        _ => charset.decode_into(data, out),
    }
}

/// `XLUnicodeString`: a 16-bit length, in BIFF8 a flag byte, the characters.
fn string(data: &[u8], encoding: Encoding, biff8: bool) -> Result<String, Error> {
    let start = if biff8 { 3 } else { 2 };
    if data.len() < start {
        if data == [0, 0] {
            return Ok(String::new());
        }
        return err("string cut short");
    }
    let wide = biff8.then(|| data[2] & 1 != 0);
    let mut out = String::new();
    encoding.decode(&data[start..], usize::from(u16_at(data, 0)), &mut out, wide);
    Ok(out)
}

/// The shared string table, whose strings may run on into CONTINUE records.
fn shared_strings(r: &mut Record<'_>, encoding: Encoding) -> Result<Vec<String>, Error> {
    need(r.data, 8, "SST")?;
    r.data = &r.data[8..];
    let mut strings = Vec::new();
    while !r.data.is_empty() || r.continued() {
        strings.push(rich_string(r, encoding)?);
    }
    Ok(strings)
}

fn rich_string(r: &mut Record<'_>, encoding: Encoding) -> Result<String, Error> {
    if r.data.is_empty() {
        return Ok(String::new());
    }
    let [a, b, flags] = r.take()?;
    let mut len = usize::from(u16::from_le_bytes([a, b]));
    let runs = match flags & 0x8 {
        0 => 0,
        _ => usize::from(u16::from_le_bytes(r.take()?)),
    };
    let extra = match flags & 0x4 {
        0 => 0,
        _ => i32::from_le_bytes(r.take()?) as usize,
    };
    let mut wide = flags & 1 != 0;
    let mut out = String::new();
    while len > 0 {
        let (chars, bytes) = encoding.decode(r.data, len, &mut out, Some(wide));
        r.data = &r.data[bytes..];
        len -= chars;
        if len > 0 {
            // Each continuation says anew how wide its characters are.
            if !r.continued() {
                return err("shared string cut short");
            }
            let [flag] = r.take()?;
            wide = flag & 1 != 0;
        }
    }
    r.skip(runs.saturating_mul(4))?;
    r.skip(extra)?;
    Ok(out)
}

fn workbook(stream: &[u8]) -> Result<Loaded, Error> {
    let mut biff8 = true;
    let mut encoding = Encoding::Utf16;
    let mut is_1904 = false;
    let mut formats = HashMap::new();
    let mut xfs = Vec::new();
    let mut sheets = Vec::new();
    let mut strings = Vec::new();

    let mut globals = stream;
    while let Some(mut r) = next(&mut globals)? {
        match r.typ {
            FILE_PASS => {
                need(r.data, 2, "FilePass")?;
                if u16_at(r.data, 0) != 0 {
                    return err("Workbook is password protected");
                }
            }
            CODE_PAGE => {
                need(r.data, 2, "CodePage")?;
                encoding = Encoding::from_codepage(u16_at(r.data, 0))?;
            }
            DATE_MODE => {
                need(r.data, 2, "DateMode")?;
                is_1904 |= u16_at(r.data, 0) == 1;
            }
            // A broken format leaves its id at the built-in meaning.
            FORMAT if r.data.len() >= 2 => {
                if let Ok(s) = string(&r.data[2..], encoding, biff8) {
                    formats.insert(u16_at(r.data, 0), CellFormat::custom(&s));
                }
            }
            XF => {
                need(r.data, 4, "XF")?;
                xfs.push(u16_at(r.data, 2));
            }
            BOUND_SHEET => sheets.push(bound_sheet(r.data, encoding, biff8)?),
            BOF => {
                need(r.data, 2, "BOF")?;
                biff8 = match u16_at(r.data, 0) {
                    0x0200 | 0x0002 | 0x0007 | 0x0300 | 0x0400 | 0x0500 => false,
                    0 => !(r.data.len() >= 4 && u16_at(r.data, 2) == 0x1000),
                    _ => true,
                };
            }
            SST => strings = shared_strings(&mut r, encoding)?,
            EOF => break,
            _ => {}
        }
    }

    let formats: Vec<CellFormat> = xfs
        .into_iter()
        .map(|id| formats.get(&id).copied().unwrap_or(CellFormat::builtin(id)))
        .collect();
    let book = Globals {
        encoding,
        biff8,
        is_1904,
        formats,
        strings,
    };

    let mut budget = Budget::FULL;
    // Sheets do not share bytes, but offsets are the file's claim: without a
    // limit many of them could point at one large substream.
    let mut work = stream.len().saturating_mul(4);
    let mut names = Vec::new();
    let mut ranges = HashMap::new();
    for (at, name) in sheets {
        let Some(substream) = stream.get(at..) else {
            return err("sheet offset past the end of the workbook");
        };
        let cells = book.sheet(substream, &mut work, &mut budget)?;
        ranges.insert(name.clone(), Range::from_sparse(cells, &mut budget)?);
        names.push(name);
    }
    Ok(Loaded {
        names,
        sheets: ranges,
        served: Budget::FULL,
    })
}

/// Where a sheet's substream starts, and its name.
fn bound_sheet(data: &[u8], encoding: Encoding, biff8: bool) -> Result<(usize, String), Error> {
    need(data, 6, "BoundSheet8")?;
    // Hidden sheets are shown too; other values are not a workbook.
    if data[4] & 0x3F > 2 || !matches!(data[5], 0 | 1 | 2 | 6) {
        return err("unrecognized BoundSheet8");
    }
    let (at, rest) = (u32_at(data, 0) as usize, &data[6..]);
    need(rest, if biff8 { 2 } else { 1 }, "sheet name")?;
    let start = if biff8 { 2 } else { 1 };
    let wide = biff8.then(|| rest[1] & 1 != 0);
    let mut name = String::new();
    encoding.decode(&rest[start..], usize::from(rest[0]), &mut name, wide);
    name.retain(|c| c != '\0');
    Ok((at, name))
}

struct Globals {
    encoding: Encoding,
    biff8: bool,
    is_1904: bool,
    /// By XF index, which is what a cell names.
    formats: Vec<CellFormat>,
    strings: Vec<String>,
}

impl Globals {
    fn format(&self, xf: u16) -> CellFormat {
        self.formats
            .get(usize::from(xf))
            .copied()
            .unwrap_or(CellFormat::Other)
    }

    fn sheet(
        &self,
        mut stream: &[u8],
        work: &mut usize,
        budget: &mut Budget,
    ) -> Result<Vec<(u32, u32, Data)>, Error> {
        let mut cells: Vec<(u32, u32, Data)> = Vec::new();
        // Where the text result of the last formula belongs.
        let mut formula_at = (0, 0);
        // Embedded charts are substreams with cell-like records of their own.
        let mut started = false;
        let mut depth = 0usize;
        while let Some(r) = next(&mut stream)? {
            let data = r.data;
            let continued = r.more.as_slice().iter().map(|d| 4 + d.len()).sum::<usize>();
            let Some(left) = work.checked_sub(4 + data.len() + continued) else {
                return err("sheets overlap");
            };
            *work = left;
            if depth > 0 {
                match r.typ {
                    BOF => depth += 1,
                    EOF => depth -= 1,
                    _ => {}
                }
                continue;
            }
            let at = |d: &[u8]| (u32::from(u16_at(d, 0)), u32::from(u16_at(d, 2)));
            match r.typ {
                BOF if started => depth = 1,
                BOF => started = true,
                EOF => break,
                DIMENSIONS if !matches!(data.len(), 10 | 14 | 16) => {
                    return err("Dimensions record of unknown size");
                }
                NUMBER => {
                    need(data, 14, "Number")?;
                    let value = self
                        .format(u16_at(data, 4))
                        .float(f64_at(&data[6..]), self.is_1904);
                    let (row, col) = at(data);
                    cells.push((row, col, value));
                }
                LABEL | RSTRING => {
                    need(data, 6, "Label")?;
                    let value = Data::String(string(&data[6..], self.encoding, self.biff8)?);
                    budget.text(&value, 1)?;
                    let (row, col) = at(data);
                    cells.push((row, col, value));
                }
                STRING => {
                    let value = Data::String(string(data, self.encoding, self.biff8)?);
                    budget.text(&value, 1)?;
                    cells.push((formula_at.0, formula_at.1, value));
                }
                BOOL_ERR => {
                    need(data, 8, "BoolErr")?;
                    let value = match data[7] {
                        0 => Data::Bool(data[6] != 0),
                        1 => error(data[6])?,
                        _ => return err("unrecognized BoolErr"),
                    };
                    let (row, col) = at(data);
                    cells.push((row, col, value));
                }
                RK => {
                    need(data, 10, "RK")?;
                    let (row, col) = at(data);
                    cells.push((row, col, self.rk(&data[4..10])));
                }
                MUL_RK => {
                    need(data, 6, "MulRk")?;
                    let (row, first) = at(data);
                    let last = u32::from(u16_at(data, data.len() - 2));
                    if last < first || data.len() != 6 + 6 * (last - first + 1) as usize {
                        return err("MulRk record of wrong size");
                    }
                    let (values, _) = data[4..data.len() - 2].as_chunks::<6>();
                    for (col, rk) in (first..).zip(values) {
                        cells.push((row, col, self.rk(rk)));
                    }
                }
                LABEL_SST => {
                    need(data, 10, "LabelSst")?;
                    if let Some(s) = self.strings.get(u32_at(data, 6) as usize) {
                        let value = Data::String(s.clone());
                        budget.text(&value, 1)?;
                        let (row, col) = at(data);
                        cells.push((row, col, value));
                    }
                }
                FORMULA => {
                    need(data, 20, "Formula")?;
                    formula_at = at(data);
                    if let Some(value) = self.cached(&data[6..14], u16_at(data, 4))? {
                        cells.push((formula_at.0, formula_at.1, value));
                    }
                }
                _ => {}
            }
            if cells.len() > MAX_CELLS {
                return err("too many cells");
            }
        }
        Ok(cells)
    }

    /// An XF index and an `RkNumber`: 30 bits of an integer or of a float,
    /// possibly times 100.
    fn rk(&self, data: &[u8]) -> Data {
        let format = self.format(u16_at(data, 0));
        let raw = u32_at(data, 2);
        let hundredth = raw & 1 != 0;
        if raw & 2 != 0 {
            let v = i64::from(raw as i32 >> 2);
            if hundredth && v % 100 != 0 {
                format.float(v as f64 / 100.0, self.is_1904)
            } else {
                format.int(if hundredth { v / 100 } else { v }, self.is_1904)
            }
        } else {
            let v = f64::from_bits(u64::from(raw & !3) << 32);
            format.float(if hundredth { v / 100.0 } else { v }, self.is_1904)
        }
    }

    /// A formula's stored result; none when a String record carries it.
    fn cached(&self, result: &[u8], xf: u16) -> Result<Option<Data>, Error> {
        if result[6..8] != [0xFF, 0xFF] {
            return Ok(Some(self.format(xf).float(f64_at(result), self.is_1904)));
        }
        Ok(match result[0] {
            0 => None,
            1 => Some(Data::Bool(result[2] != 0)),
            2 => Some(error(result[2])?),
            3 => Some(Data::String(String::new())),
            _ => return err("unrecognized formula result"),
        })
    }
}

fn error(code: u8) -> Result<Data, Error> {
    match CellErrorType::from_code(code) {
        Some(e) => Ok(Data::Error(e)),
        None => err("unrecognized error value"),
    }
}
