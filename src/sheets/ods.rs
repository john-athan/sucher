//! OpenDocument spreadsheets: a zip with all sheets in `content.xml`. Rows and
//! cells carry repeat counts, so they are kept as runs and only written out
//! once the used rectangle, and with it the size, is known.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use super::value::{CellErrorType, Data};
use super::{Budget, Error, Loaded, MAX_CELLS, Range, err};
use crate::arc::ZipArchive;
use crate::xml::{BytesStart, Event, Reader};

const MIMETYPE: &[u8] = b"application/vnd.oasis.opendocument.spreadsheet";
/// Most that `content.xml` may inflate to.
const MAX_CONTENT: u64 = 256 * 1024 * 1024;
/// The limits of the application that writes these files.
const MAX_ROWS: usize = 1_048_576;
const MAX_COLUMNS: usize = 16_384;
/// Most spaces that `text:s` can add to one cell, Excel's longest cell.
const MAX_CELL_SPACES: usize = 32_767;

pub(super) fn open(path: &Path) -> Result<Loaded, Error> {
    let mut zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
    let mut mime = [0; MIMETYPE.len()];
    zip.by_name("mimetype")?.read_exact(&mut mime)?;
    if mime != MIMETYPE {
        return err("Invalid MIME type");
    }
    check_password(zip.by_name("META-INF/manifest.xml")?.take(MAX_CONTENT))?;
    let content = zip.by_name("content.xml")?.take(MAX_CONTENT);
    Content {
        xml: Reader::from_reader(BufReader::new(content)),
        budget: Budget::FULL,
        cells: MAX_CELLS,
    }
    .sheets()
}

fn check_password(manifest: impl Read) -> Result<(), Error> {
    let mut xml = Reader::from_reader(BufReader::new(manifest));
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match xml.read_event_into(&mut buf)? {
            Event::Start(e) | Event::Empty(e)
                if e.name().as_ref() == "manifest:encryption-data" =>
            {
                return err("Workbook is password protected");
            }
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

/// The raw value of the first attribute called `name`.
fn attr<'a>(e: &BytesStart<'a>, name: &str) -> Result<Option<std::borrow::Cow<'a, str>>, Error> {
    for a in e.attributes() {
        let Ok(a) = a else {
            return err("malformed XML attribute");
        };
        if a.key.as_ref() == name {
            return Ok(Some(a.value));
        }
    }
    Ok(None)
}

fn decode(raw: &str) -> Result<String, Error> {
    Ok(crate::xml::unescape(raw)?.into_owned())
}

fn count(raw: &str) -> Result<usize, Error> {
    match raw.parse() {
        Ok(n) => Ok(n),
        Err(_) => err("invalid repeat count"),
    }
}

/// `value` in the columns `col..col + times`.
struct Run {
    col: usize,
    times: usize,
    value: Data,
}

struct Row {
    repeats: usize,
    runs: Vec<Run>,
}

/// What a cell element says about its value.
struct Cell {
    /// How many columns it stands for.
    times: usize,
    value: Data,
    /// The value is the text inside the element.
    from_text: bool,
    is_error: bool,
}

struct Content<R> {
    xml: Reader<R>,
    budget: Budget,
    /// Runs and rows that may still be kept while reading.
    cells: usize,
}

impl<R: BufRead> Content<R> {
    fn sheets(mut self) -> Result<Loaded, Error> {
        let mut names = Vec::new();
        let mut sheets = HashMap::new();
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let (e, open) = match self.xml.read_event_into(&mut buf)? {
                Event::Start(e) => (e, true),
                Event::Empty(e) => (e, false),
                Event::Eof => break,
                _ => continue,
            };
            if e.name().as_ref() != "table:table" {
                continue;
            }
            let Some(name) = attr(&e, "table:name")? else {
                continue;
            };
            let name = decode(&name)?;
            let rows = if open { self.table()? } else { Vec::new() };
            sheets.insert(name.clone(), self.range(rows)?);
            names.push(name);
        }
        Ok(Loaded {
            names,
            sheets,
            served: Budget::FULL,
        })
    }

    /// Counts one more thing held in memory.
    fn hold(&mut self) -> Result<(), Error> {
        match self.cells.checked_sub(1) {
            Some(left) => {
                self.cells = left;
                Ok(())
            }
            None => err("too many cells"),
        }
    }

    /// The rows up to the end of the table, wherever they are nested.
    fn table(&mut self) -> Result<Vec<Row>, Error> {
        let mut rows = Vec::new();
        let mut total = 0;
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let (e, open) = match self.xml.read_event_into(&mut buf)? {
                Event::Start(e) => (e, true),
                Event::Empty(e) => (e, false),
                Event::End(e) if e.name().as_ref() == "table:table" => return Ok(rows),
                Event::Eof => return err("Expecting 'table:table' node, found end of xml file"),
                _ => continue,
            };
            if e.name().as_ref() != "table:table-row" {
                continue;
            }
            let repeats = match attr(&e, "table:number-rows-repeated")? {
                Some(v) => count(&decode(&v)?)?,
                None => 1,
            };
            let repeats = repeats.min(MAX_ROWS - total);
            total += repeats;
            let runs = if open { self.row()? } else { Vec::new() };
            self.hold()?;
            rows.push(Row { repeats, runs });
        }
    }

    fn row(&mut self) -> Result<Vec<Run>, Error> {
        let mut runs: Vec<Run> = Vec::new();
        // Columns so far; empty cells only advance this.
        let mut width = 0;
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let (e, open) = match self.xml.read_event_into(&mut buf)? {
                Event::Start(e) => (e, true),
                Event::Empty(e) => (e, false),
                Event::End(e) if e.name().as_ref() == "table:table-row" => return Ok(runs),
                Event::Text(t) if t.as_ref().bytes().all(|b| b" \t\r\n".contains(&b)) => continue,
                _ => return err("Expecting 'table-cell'"),
            };
            let covered = match e.name().as_ref() {
                "table:table-cell" => false,
                "table:covered-table-cell" => true,
                _ => return err("Expecting 'table-cell'"),
            };
            let cell = cell(&e)?;
            let mut value = cell.value;
            let is_empty_string = matches!(&value, Data::String(s) if s.is_empty());
            // LibreOffice keeps an error's text inside, with an empty value.
            let mut unread = open;
            if cell.from_text || (cell.is_error && is_empty_string) {
                let text = if open { self.text()? } else { String::new() };
                unread = false;
                value = string_or_error(text, cell.is_error);
            } else if let Data::String(s) = value {
                value = string_or_error(s, cell.is_error);
            }
            let times = cell.times.min(MAX_COLUMNS - width);
            if value != Data::Empty {
                self.hold()?;
                runs.push(Run {
                    col: width,
                    times,
                    value,
                });
            }
            width += times;
            if unread {
                let name = if covered {
                    "table:covered-table-cell"
                } else {
                    "table:table-cell"
                };
                self.skip(name)?;
            }
        }
    }

    /// Reads to the end of the element `name` that was just opened.
    fn skip(&mut self, name: &str) -> Result<(), Error> {
        let mut depth = 0usize;
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match self.xml.read_event_into(&mut buf)? {
                Event::Start(e) if e.name().as_ref() == name => depth += 1,
                Event::End(e) if e.name().as_ref() == name => match depth.checked_sub(1) {
                    Some(d) => depth = d,
                    None => return Ok(()),
                },
                Event::Eof => return err("unexpected end of xml file"),
                _ => {}
            }
        }
    }

    /// The text of a cell: its paragraphs joined by newlines, comments left out.
    fn text(&mut self) -> Result<String, Error> {
        let mut s = String::new();
        let mut first = true;
        let mut spaces = 0;
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let (e, open) = match self.xml.read_event_into(&mut buf)? {
                Event::Start(e) => (e, true),
                Event::Empty(e) => (e, false),
                Event::Text(t) => {
                    push_lines(&mut s, t.as_ref());
                    continue;
                }
                Event::GeneralRef(r) => {
                    s.push_str(&crate::xml::unescape(&format!("&{};", r.as_ref()))?);
                    continue;
                }
                Event::End(e)
                    if matches!(
                        e.name().as_ref(),
                        "table:table-cell" | "table:covered-table-cell"
                    ) =>
                {
                    return Ok(s);
                }
                Event::Eof => return err("unexpected end of xml file"),
                _ => continue,
            };
            match e.name().as_ref() {
                "office:annotation" if open => self.annotation()?,
                "text:p" => {
                    if !std::mem::take(&mut first) {
                        s.push('\n');
                    }
                }
                "text:s" => {
                    let n = match attr(&e, "text:c")? {
                        Some(v) => match decode(&v)?.parse::<i32>() {
                            Ok(n) => usize::try_from(n).unwrap_or(0),
                            Err(_) => return err("invalid space count"),
                        },
                        None => 1,
                    };
                    let n = n.min(MAX_CELL_SPACES - spaces);
                    spaces += n;
                    s.extend(std::iter::repeat_n(' ', n));
                }
                "text:tab" => s.push('\t'),
                "text:line-break" => s.push('\n'),
                _ => {}
            }
        }
    }

    /// Past the end of a comment.
    fn annotation(&mut self) -> Result<(), Error> {
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match self.xml.read_event_into(&mut buf)? {
                Event::End(e) if e.name().as_ref() == "office:annotation" => return Ok(()),
                Event::Eof => return err("unexpected end of xml file"),
                _ => {}
            }
        }
    }

    /// Cuts the rows down to the smallest rectangle holding every value.
    fn range(&mut self, rows: Vec<Row>) -> Result<Range, Error> {
        let used = |r: &Row| r.runs.iter().any(|run| run.times > 0);
        let (Some(top), Some(bottom)) = (rows.iter().position(used), rows.iter().rposition(used))
        else {
            return Ok(Range::default());
        };
        let runs = || rows.iter().flat_map(|r| &r.runs).filter(|r| r.times > 0);
        let left = runs().map(|r| r.col).min().unwrap_or(0);
        let right = runs().map(|r| r.col + r.times).max().unwrap_or(0);
        let width = right - left;
        let rows = &rows[top..=bottom];
        let height = rows
            .iter()
            .map(|r| r.repeats)
            .fold(0, usize::saturating_add);
        self.budget.cells(height.saturating_mul(width))?;
        for row in rows {
            for run in &row.runs {
                self.budget
                    .text(&run.value, run.times.saturating_mul(row.repeats))?;
            }
        }
        let mut cells = Vec::with_capacity(height * width);
        for row in rows {
            if row.repeats == 0 {
                continue;
            }
            let start = cells.len();
            cells.resize(start + width, Data::Empty);
            for run in &row.runs {
                if run.times > 0 {
                    let at = start + run.col - left;
                    cells[at..at + run.times].fill(run.value.clone());
                }
            }
            for _ in 1..row.repeats {
                cells.extend_from_within(start..start + width);
            }
        }
        Ok(Range { width, cells })
    }
}

/// Text with XML's line ends made `\n`.
fn push_lines(out: &mut String, text: &str) {
    let mut parts = text.split('\r');
    out.push_str(parts.next().unwrap_or_default());
    for part in parts {
        out.push('\n');
        out.push_str(part.strip_prefix('\n').unwrap_or(part));
    }
}

fn string_or_error(s: String, is_error: bool) -> Data {
    if is_error {
        Data::Error(CellErrorType::from_text(s))
    } else {
        Data::String(s)
    }
}

/// The attributes of a cell element, in one pass as there are millions. The
/// first value attribute counts.
fn cell(e: &BytesStart<'_>) -> Result<Cell, Error> {
    let mut value = None;
    let mut cell = Cell {
        times: 1,
        value: Data::Empty,
        from_text: false,
        is_error: false,
    };
    let mut is_string = false;
    for a in e.attributes() {
        let Ok(a) = a else {
            return err("malformed XML attribute");
        };
        let raw = &*a.value;
        match a.key.as_ref() {
            "table:number-columns-repeated" => cell.times = count(raw)?,
            "office:value" if value.is_none() => match raw.parse() {
                Ok(f) => value = Some(Data::Float(f)),
                Err(_) => return err("invalid float literal"),
            },
            "office:string-value" if value.is_none() => value = Some(Data::String(decode(raw)?)),
            "office:date-value" if value.is_none() => {
                value = Some(Data::DateTimeIso(decode(raw)?));
            }
            "office:time-value" if value.is_none() => {
                value = Some(Data::DurationIso(decode(raw)?));
            }
            "office:boolean-value" if value.is_none() => {
                value = Some(Data::Bool(raw == "TRUE" || raw == "true"));
            }
            "office:value-type" => {
                if value.is_none() {
                    is_string = raw == "string";
                }
                // Excel's way to mark an error, and below LibreOffice's.
                cell.is_error |= raw == "error";
            }
            "calcext:value-type" => cell.is_error |= raw == "error",
            // Not shown, but a broken one spoils the file.
            "table:formula" => drop(decode(raw)?),
            _ => {}
        }
    }
    cell.from_text = value.is_none() && is_string;
    cell.value = value.unwrap_or_default();
    Ok(cell)
}
