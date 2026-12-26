//! BIFF12 ([MS-XLSB]): a zip whose parts are streams of records, each a type
//! and a length in 7-bit groups. The parts are read as they inflate.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Take};
use std::path::Path;

use super::value::{CellErrorType, CellFormat, Data};
use super::{Budget, Error, MAX_CELLS, Range, err};
use crate::arc::ZipArchive;
use crate::xml::{Event, Reader};

const ROW: u16 = 0x0000;
const BOOL_ERR_FIRST: u16 = 0x000C;
const SHORT_LAST: u16 = 0x0012;
const SST_ITEM: u16 = 0x0013;
const FMT: u16 = 0x002C;
const XF: u16 = 0x002F;
const END_BUNDLE_SHEETS: u16 = 0x0090;
const BEGIN_SHEET_DATA: u16 = 0x0091;
const END_SHEET_DATA: u16 = 0x0092;
const DIMENSION: u16 = 0x0094;
const WORKBOOK_PROPS: u16 = 0x0099;
const BUNDLE_SHEET: u16 = 0x009C;
const BEGIN_SST: u16 = 0x009F;
const BEGIN_FMTS: u16 = 0x0267;
const BEGIN_CELL_XFS: u16 = 0x0269;

/// Longest record; cells and strings stay far below.
const MAX_RECORD: usize = 16 * 1024 * 1024;
/// Most that all parts together may inflate to, sheets that share one included.
const MAX_INFLATE: u64 = 512 * 1024 * 1024;

type Zip = ZipArchive<BufReader<File>>;

/// Blocks a search for one record steps over whole.
type Skip = [(u16, u16)];

pub(super) struct Xlsb {
    zip: Zip,
    /// Part names, lower case with forward slashes, as they are matched.
    parts: HashMap<String, usize>,
    /// Name and part of each sheet.
    sheets: Vec<(String, String)>,
    strings: Vec<String>,
    /// By the style index a cell names.
    formats: Vec<CellFormat>,
    is_1904: bool,
    budget: Budget,
    /// Bytes that may still be inflated.
    inflate: u64,
}

struct Records<R> {
    src: R,
    data: Vec<u8>,
}

impl<R: BufRead> Records<R> {
    fn byte(&mut self) -> Result<u8, Error> {
        let mut b = [0];
        self.src.read_exact(&mut b)?;
        Ok(b[0])
    }

    /// The next record's type; its bytes are in `self.data`.
    fn next(&mut self) -> Result<u16, Error> {
        let first = self.byte()?;
        let mut typ = u16::from(first & 0x7F);
        if first & 0x80 != 0 {
            typ += u16::from(self.byte()? & 0x7F) << 7;
        }
        let mut len = 0;
        for i in 0..4 {
            let b = self.byte()?;
            len += usize::from(b & 0x7F) << (7 * i);
            if b & 0x80 == 0 {
                break;
            }
        }
        if len > MAX_RECORD {
            return err("record too long");
        }
        self.data.resize(len, 0);
        self.src.read_exact(&mut self.data)?;
        Ok(typ)
    }

    /// Reads on to the next record of `typ`.
    fn find(&mut self, typ: u16, skip: &Skip) -> Result<(), Error> {
        loop {
            let found = self.next()?;
            if found == typ {
                return Ok(());
            }
            if let Some(&(_, end)) = skip.iter().find(|s| s.0 == found) {
                while self.next()? != end {}
            }
        }
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn need(data: &[u8], len: usize, what: &str) -> Result<(), Error> {
    if data.len() < len {
        return err(format!("{what} record too short"));
    }
    Ok(())
}

/// `XLWideString` at `at`: a 32-bit count of UTF-16 units, then the units.
/// Also returns where it ends.
fn wide_string(data: &[u8], at: usize) -> Result<(String, usize), Error> {
    let body = data.get(at..).and_then(|d| d.split_first_chunk::<4>());
    let Some((len, units)) = body else {
        return err("string cut short");
    };
    let bytes = (u32::from_le_bytes(*len) as usize).saturating_mul(2);
    let Some(units) = units.get(..bytes) else {
        return err("string longer than its record");
    };
    Ok((utf16(units), at + 4 + bytes))
}

fn utf16(bytes: &[u8]) -> String {
    let (units, odd) = bytes.as_chunks::<2>();
    let units = units.iter().map(|&u| u16::from_le_bytes(u));
    let mut out: String = char::decode_utf16(units)
        .map(|c| c.unwrap_or('\u{FFFD}'))
        .collect();
    if !odd.is_empty() {
        out.push('\u{FFFD}');
    }
    out
}

fn lookup(name: &str) -> String {
    name.replace('\\', "/").to_ascii_lowercase()
}

impl Xlsb {
    pub(super) fn open(path: &Path) -> Result<Xlsb, Error> {
        // An encrypted package is a compound file around the zip.
        if crate::cfb::open(path).is_ok_and(|f| f.entry("EncryptedPackage").is_ok()) {
            return err("Workbook is password protected");
        }
        let mut zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
        let mut parts = HashMap::new();
        for i in 0..zip.len() {
            // A member whose local header is broken fails when it is opened.
            if let Ok(file) = zip.by_index_raw(i) {
                parts.insert(lookup(&file.name()), i);
            }
        }
        let mut book = Xlsb {
            zip,
            parts,
            sheets: Vec::new(),
            strings: Vec::new(),
            formats: Vec::new(),
            is_1904: false,
            budget: Budget::FULL,
            inflate: MAX_INFLATE,
        };
        book.read_strings()?;
        book.read_styles()?;
        let relations = book.read_relations()?;
        book.read_workbook(&relations)?;
        Ok(book)
    }

    #[cfg(test)]
    pub(super) fn spend_inflate_for_test(&mut self) {
        self.inflate = 16;
    }

    pub(super) fn sheet_names(&self) -> Vec<String> {
        self.sheets.iter().map(|s| s.0.clone()).collect()
    }

    fn part(&mut self, name: &str) -> Result<BufReader<Take<impl Read + '_>>, Error> {
        let Some(&i) = self.parts.get(&lookup(name)) else {
            return err(format!("File not found: '{name}'"));
        };
        Ok(BufReader::new(self.zip.by_index(i)?.take(self.inflate)))
    }

    fn read_strings(&mut self) -> Result<(), Error> {
        let mut strings = Vec::new();
        let mut text = self.budget;
        // A workbook without text has no such part.
        let Ok(src) = self.part("xl/sharedStrings.bin") else {
            return Ok(());
        };
        let mut r = Records {
            src,
            data: Vec::new(),
        };
        r.find(BEGIN_SST, &[])?;
        need(&r.data, 8, "BrtBeginSst")?;
        for _ in 0..u32_at(&r.data, 4) {
            // Future-record blocks may sit between the items.
            r.find(SST_ITEM, &[(0x0023, 0x0024)])?;
            let value = Data::String(wide_string(&r.data, 1)?.0);
            // The table is held once, the cells are counted when they copy it.
            text.text(&value, 1)?;
            if let Data::String(s) = value {
                strings.push(s);
            }
            if strings.len() > MAX_CELLS / 4 {
                return err("too many shared strings");
            }
        }
        drop(r);
        self.strings = strings;
        Ok(())
    }

    fn read_styles(&mut self) -> Result<(), Error> {
        let mut formats = Vec::new();
        let Ok(src) = self.part("xl/styles.bin") else {
            return Ok(());
        };
        let mut r = Records {
            src,
            data: Vec::new(),
        };
        let mut custom = HashMap::new();
        loop {
            match r.next()? {
                BEGIN_FMTS => {
                    need(&r.data, 4, "BrtBeginFmts")?;
                    for _ in 0..u32_at(&r.data, 0) {
                        r.find(FMT, &[])?;
                        need(&r.data, 2, "BrtFmt")?;
                        let id = u16_at(&r.data, 0);
                        custom.insert(id, CellFormat::custom(&wide_string(&r.data, 2)?.0));
                    }
                }
                BEGIN_CELL_XFS => {
                    need(&r.data, 4, "BrtBeginCellXFs")?;
                    for _ in 0..u32_at(&r.data, 0) {
                        r.find(XF, &[])?;
                        need(&r.data, 4, "BrtXF")?;
                        let id = u16_at(&r.data, 2);
                        // Built-in ids cannot be redefined here.
                        formats.push(match CellFormat::builtin(id) {
                            CellFormat::Other => {
                                custom.get(&id).copied().unwrap_or(CellFormat::Other)
                            }
                            builtin => builtin,
                        });
                        // A style index has 24 bits, real files a few thousand.
                        if formats.len() > 1 << 20 {
                            return err("too many cell styles");
                        }
                    }
                    break;
                }
                _ => {}
            }
        }
        drop(r);
        self.formats = formats;
        Ok(())
    }

    /// Relationship id to target.
    fn read_relations(&mut self) -> Result<HashMap<String, String>, Error> {
        let mut relations = HashMap::new();
        if !self.parts.contains_key("xl/_rels/workbook.bin.rels") {
            return Ok(relations);
        }
        let mut xml = Reader::from_reader(self.part("xl/_rels/workbook.bin.rels")?);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match xml.read_event_into(&mut buf)? {
                Event::Start(e) | Event::Empty(e) if e.name().as_ref() == "Relationship" => {
                    let (mut id, mut target) = (None, None);
                    for a in e.attributes() {
                        let Ok(a) = a else {
                            return err("malformed XML attribute");
                        };
                        match a.key.as_ref() {
                            "Id" => id = Some(a.value.into_owned()),
                            "Target" => target = Some(crate::xml::unescape(&a.value)?.into_owned()),
                            _ => {}
                        }
                    }
                    if let (Some(id), Some(target)) = (id, target) {
                        relations.insert(id, target);
                    }
                    if relations.len() > 1 << 16 {
                        return err("too many relationships");
                    }
                }
                Event::Eof => return Ok(relations),
                _ => {}
            }
        }
    }

    fn read_workbook(&mut self, relations: &HashMap<String, String>) -> Result<(), Error> {
        let mut sheets = Vec::new();
        let mut is_1904 = false;
        let mut r = Records {
            src: self.part("xl/workbook.bin")?,
            data: Vec::new(),
        };
        loop {
            match r.next()? {
                WORKBOOK_PROPS => {
                    need(&r.data, 1, "BrtWbProp")?;
                    is_1904 = r.data[0] & 1 != 0;
                }
                BUNDLE_SHEET => {
                    need(&r.data, 12, "BrtBundleSh")?;
                    // No relationship id, no sheet part.
                    let units = u32_at(&r.data, 8);
                    if units == u32::MAX {
                        continue;
                    }
                    let (id, end) = wide_string(&r.data, 8)?;
                    let Some(target) = relations.get(&id) else {
                        return err("unknown sheet relationship id");
                    };
                    let part = format!("xl/{target}");
                    let kind = part.split('/').nth(1);
                    if u32_at(&r.data, 0) > 2
                        || !matches!(
                            kind,
                            Some("worksheets" | "chartsheets" | "dialogsheets" | "macrosheets")
                        )
                    {
                        return err("unrecognized BrtBundleSh");
                    }
                    sheets.push((wide_string(&r.data, end)?.0, part));
                    if sheets.len() > 1 << 16 {
                        return err("too many sheets");
                    }
                }
                END_BUNDLE_SHEETS => break,
                _ => {}
            }
        }
        drop(r);
        self.sheets = sheets;
        self.is_1904 = is_1904;
        Ok(())
    }

    pub(super) fn worksheet_range(&mut self, name: &str) -> Result<Range, Error> {
        let Some((_, part)) = self.sheets.iter().find(|s| s.0 == name) else {
            return err(format!("Worksheet '{name}' not found"));
        };
        let part = part.clone();
        let mut budget = self.budget;
        // Borrowed apart from the zip, which the part keeps busy.
        let strings = std::mem::take(&mut self.strings);
        let formats = std::mem::take(&mut self.formats);
        let is_1904 = self.is_1904;
        // Stays as it was when the part cannot even be opened.
        let mut left = self.inflate;
        let cells = self.part(&part).and_then(|src| {
            let mut r = Records {
                src,
                data: Vec::new(),
            };
            let cells = cells(&mut r, &strings, &formats, is_1904, &mut budget);
            left = r.src.get_ref().limit();
            cells
        });
        self.inflate = left;
        self.strings = strings;
        self.formats = formats;
        let range = Range::from_sparse(cells?, &mut budget)?;
        self.budget = budget;
        Ok(range)
    }
}

fn cells<R: BufRead>(
    r: &mut Records<R>,
    strings: &[String],
    formats: &[CellFormat],
    is_1904: bool,
    budget: &mut Budget,
) -> Result<Vec<(u32, u32, Data)>, Error> {
    // BrtBeginSheet and BrtWsProp come first.
    r.find(DIMENSION, &[])?;
    need(&r.data, 16, "BrtWsDim")?;
    // Views, AC blocks and column infos.
    r.find(
        BEGIN_SHEET_DATA,
        &[(0x0085, 0x0086), (0x0025, 0x0026), (0x0186, 0x0187)],
    )?;
    let mut cells = Vec::new();
    let mut row = 0;
    // Column of the last cell in this row, for the records that leave it out.
    let mut last_col: Option<u32> = None;
    loop {
        let mut typ = r.next()?;
        if (BOOL_ERR_FIRST..=SHORT_LAST).contains(&typ) {
            // A short record is its long form without the column.
            let col = last_col.map_or(0, |c| c.saturating_add(1));
            r.data.splice(0..0, col.to_le_bytes());
            typ -= 0x000B;
        }
        let data = &r.data[..];
        if (0x0001..=0x000B).contains(&typ) && data.len() >= 4 {
            last_col = Some(u32_at(data, 0));
        }
        let min = match typ {
            ROW => 4,
            0x0002 | 0x0007 => 12,
            0x0003 | 0x0004 | 0x000A | 0x000B => 9,
            0x0005 | 0x0009 => 16,
            0x0006 | 0x0008 => 8,
            END_SHEET_DATA => break,
            // Blank cells and everything that is not a cell.
            _ => continue,
        };
        need(data, min, "cell")?;
        let format = || {
            let style = u32::from_le_bytes([data[4], data[5], data[6], 0]);
            formats
                .get(style as usize)
                .copied()
                .unwrap_or(CellFormat::Other)
        };
        let value = match typ {
            ROW => {
                row = u32_at(data, 0);
                last_col = None;
                if row > 0x0010_0000 {
                    break;
                }
                continue;
            }
            // BrtCellRk.
            0x0002 => {
                let raw = u32_at(data, 8);
                let hundredth = raw & 1 != 0;
                if raw & 2 != 0 {
                    let v = i64::from(raw as i32 >> 2);
                    if hundredth {
                        format().float(v as f64 / 100.0, is_1904)
                    } else {
                        format().int(v, is_1904)
                    }
                } else {
                    let v = f64::from_bits(u64::from(raw & !3) << 32);
                    format().float(if hundredth { v / 100.0 } else { v }, is_1904)
                }
            }
            // An error, typed or computed; so for the pairs below.
            0x0003 | 0x000B => match CellErrorType::from_code(data[8]) {
                Some(e) => Data::Error(e),
                None => return err("unsupported cell error code"),
            },
            0x0004 | 0x000A => Data::Bool(data[8] != 0),
            0x0005 | 0x0009 => {
                let mut raw = [0; 8];
                raw.copy_from_slice(&data[8..16]);
                format().float(f64::from_le_bytes(raw), is_1904)
            }
            0x0006 | 0x0008 => Data::String(wide_string(data, 8)?.0),
            // BrtCellIsst.
            _ => match strings.get(u32_at(data, 8) as usize) {
                Some(s) => Data::String(s.clone()),
                None => return err("unknown shared string index"),
            },
        };
        budget.text(&value, 1)?;
        cells.push((row, u32_at(data, 0), value));
        if cells.len() > MAX_CELLS {
            return err("too many cells");
        }
    }
    Ok(cells)
}
