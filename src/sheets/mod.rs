//! Legacy spreadsheets: .xls (BIFF5/8), .xlsb and .ods, values only, which is
//! all the grid shows. Names and shapes follow the `calamine` crate this
//! replaced, and so does the text of every cell. (.xlsx has its own streaming
//! reader in `crate::xlsx`.)
//!
//! Files come from strangers and all three formats can describe far more data
//! than they hold (a repeat count, one shared string used a million times, two
//! cells at opposite corners), so what is built is counted against [`Budget`].

mod ods;
mod value;
mod xls;
mod xlsb;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::Path;

// The two type names only sheet.rs's own tests use.
#[allow(unused_imports)]
pub use value::{CellErrorType, Data, ExcelDateTime, ExcelDateTimeType};

/// Cells of all sheets together, empty ones included. A full BIFF8 sheet
/// (65536 x 256) still fits.
const MAX_CELLS: usize = 20_000_000;
/// Bytes of cell text of all sheets together.
const MAX_TEXT: usize = 256 * 1024 * 1024;

#[derive(Debug)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error(e.to_string())
    }
}

impl From<crate::xml::Error> for Error {
    fn from(_: crate::xml::Error) -> Self {
        Error("malformed XML".into())
    }
}

fn err<T>(msg: impl Into<String>) -> Result<T, Error> {
    Err(Error(msg.into()))
}

/// What may still be built.
#[derive(Clone, Copy)]
struct Budget {
    cells: usize,
    text: usize,
}

impl Budget {
    const FULL: Budget = Budget {
        cells: MAX_CELLS,
        text: MAX_TEXT,
    };

    fn cells(&mut self, n: usize) -> Result<(), Error> {
        match self.cells.checked_sub(n) {
            Some(left) => {
                self.cells = left;
                Ok(())
            }
            None => err("too many cells"),
        }
    }

    /// `value`, `times` over.
    fn text(&mut self, value: &Data, times: usize) -> Result<(), Error> {
        let len = match value {
            Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => s.len(),
            Data::Error(CellErrorType::Other(s)) => s.len(),
            _ => 0,
        };
        match self.text.checked_sub(len.saturating_mul(times)) {
            Some(left) => {
                self.text = left;
                Ok(())
            }
            None => err("too much cell text"),
        }
    }
}

/// The smallest rectangle holding every cell of a sheet, row by row.
#[derive(Clone, Default)]
pub struct Range {
    width: usize,
    cells: Vec<Data>,
}

impl Range {
    pub fn rows(&self) -> std::slice::Chunks<'_, Data> {
        self.cells.chunks(self.width.max(1))
    }

    /// From cells in file order; a later one at the same place wins.
    fn from_sparse(cells: Vec<(u32, u32, Data)>, budget: &mut Budget) -> Result<Range, Error> {
        let Some(&(row, col, _)) = cells.first() else {
            return Ok(Range::default());
        };
        let (mut top, mut left, mut bottom, mut right) = (row, col, row, col);
        for &(r, c, _) in &cells {
            (top, bottom) = (top.min(r), bottom.max(r));
            (left, right) = (left.min(c), right.max(c));
        }
        let width = u64::from(right - left) + 1;
        let len = (u64::from(bottom - top) + 1).saturating_mul(width);
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        budget.cells(len)?;
        let width = width as usize;
        let mut out = vec![Data::Empty; len];
        for (r, c, value) in cells {
            out[(r - top) as usize * width + (c - left) as usize] = value;
        }
        Ok(Range { width, cells: out })
    }
}

/// A workbook read whole at open (.xls, .ods).
struct Loaded {
    names: Vec<String>,
    /// Of two sheets with one name the later one is shown for both.
    sheets: HashMap<String, Range>,
    /// Bounds the copies handed out, which repeated names would multiply.
    served: Budget,
}

impl Loaded {
    fn range(&mut self, name: &str) -> Result<Range, Error> {
        let Some(range) = self.sheets.get(name) else {
            return err(format!("Worksheet '{name}' not found"));
        };
        self.served.cells(range.cells.len())?;
        for value in &range.cells {
            self.served.text(value, 1)?;
        }
        Ok(range.clone())
    }
}

pub struct Sheets(Book);

enum Book {
    Loaded(Loaded),
    /// Sheets are read when asked for.
    Xlsb(Box<xlsb::Xlsb>),
}

impl Sheets {
    pub fn sheet_names(&self) -> Vec<String> {
        match &self.0 {
            Book::Loaded(b) => b.names.clone(),
            Book::Xlsb(b) => b.sheet_names(),
        }
    }

    pub fn worksheet_range(&mut self, name: &str) -> Result<Range, Error> {
        match &mut self.0 {
            Book::Loaded(b) => b.range(name),
            Book::Xlsb(b) => b.worksheet_range(name),
        }
    }
}

/// Picks the reader by extension, case included; any other spelling is tried
/// as each format in turn.
pub fn open_workbook_auto(path: impl AsRef<Path>) -> Result<Sheets, Error> {
    let path = path.as_ref();
    let xls = || xls::open(path).map(Book::Loaded);
    let xlsb = || xlsb::Xlsb::open(path).map(|b| Book::Xlsb(Box::new(b)));
    let ods = || ods::open(path).map(Book::Loaded);
    let book = match path.extension().and_then(|e| e.to_str()) {
        Some("xls" | "xla") => xls()?,
        Some("xlsb") => xlsb()?,
        Some("ods") => ods()?,
        _ => xls()
            .or_else(|_| xlsb())
            .or_else(|_| ods())
            .or_else(|_| err("Cannot detect file format"))?,
    };
    Ok(Sheets(book))
}
