//! Workbooks built here byte by byte, then broken on purpose.

use super::{Book, Data, Error, Sheets, open_workbook_auto};
use crate::testtmp::TempDir;
use std::io::Write;

/// Opens `bytes` under `name` and renders every sheet, tab separated.
fn render(dir: &TempDir, name: &str, bytes: &[u8]) -> Result<Vec<(String, String)>, Error> {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    let mut book: Sheets = open_workbook_auto(&path)?;
    book.sheet_names()
        .into_iter()
        .map(|sheet| {
            let text = book
                .worksheet_range(&sheet)?
                .rows()
                .map(|row| row.iter().map(show).collect::<Vec<_>>().join("\t"))
                .collect::<Vec<_>>()
                .join("\n");
            Ok((sheet, text))
        })
        .collect()
}

fn show(d: &Data) -> String {
    match d {
        Data::Empty => String::new(),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Float(f) => f.to_string(),
        Data::Int(i) => i.to_string(),
        Data::Bool(b) => b.to_string(),
        Data::Error(e) => e.to_string(),
        Data::DateTime(t) => {
            let (y, m, d, h, min, s, _) = t.to_ymd_hms_milli();
            format!("{y}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
        }
    }
}

fn zip(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut z = crate::arc::ZipWriter::new(Vec::new());
    for (name, data) in parts {
        z.start_file(name);
        z.write_all(data).unwrap();
    }
    z.finish().unwrap()
}

// ---- .ods ----

const MIME: &[u8] = b"application/vnd.oasis.opendocument.spreadsheet";

fn ods(tables: &str) -> Vec<u8> {
    let content = format!(
        "<?xml version=\"1.0\"?><office:document-content><office:body><office:spreadsheet>\
         {tables}</office:spreadsheet></office:body></office:document-content>"
    );
    zip(&[
        ("mimetype", MIME),
        ("META-INF/manifest.xml", b"<manifest:manifest/>"),
        ("content.xml", content.as_bytes()),
    ])
}

const ODS_TABLE: &str = concat!(
    "<table:table table:name=\"A &amp; B\">",
    "<table:table-column/>",
    "<table:table-row table:number-rows-repeated=\"3\"><table:table-cell/></table:table-row>",
    "<table:table-row><table:table-cell/>",
    "<table:table-cell office:value-type=\"string\"><office:annotation><text:p>no</text:p>",
    "</office:annotation><text:p>one\r\nline<text:s text:c=\"2\"/>&lt;<text:span>x</text:span>",
    "</text:p><text:p>two</text:p></table:table-cell>",
    "<table:table-cell office:value-type=\"float\" office:value=\"1.5\"",
    " table:number-columns-repeated=\"2\"><text:p>1,50</text:p></table:table-cell>",
    "</table:table-row>",
    "<table:table-row/>",
    "<table:table-row><table:table-cell office:value-type=\"date\"",
    " office:date-value=\"2024-03-05\"/>",
    "<table:table-cell office:value-type=\"boolean\" office:boolean-value=\"true\"/>",
    "<table:covered-table-cell/>",
    "<table:table-cell table:formula=\"of:=1/0\" office:value-type=\"string\"",
    " office:string-value=\"\" calcext:value-type=\"error\"><text:p>#DIV/0!</text:p>",
    "</table:table-cell>",
    "<table:table-cell table:number-columns-repeated=\"16000\"/></table:table-row>",
    "<table:table-row table:number-rows-repeated=\"1000000\"><table:table-cell/>",
    "</table:table-row></table:table><table:table table:name=\"none\"/>",
);

#[test]
fn ods_values_and_repeats() {
    let dir = TempDir::new().unwrap();
    let got = render(&dir, "a.ods", &ods(ODS_TABLE)).unwrap();
    assert_eq!(got[0].0, "A & B");
    assert_eq!(
        got[0].1,
        "\tone\nline  <x\ntwo\t1.5\t1.5\n\t\t\t\n2024-03-05\ttrue\t\t#DIV/0!"
    );
    assert_eq!(got[1], ("none".into(), String::new()));
}

#[test]
fn ods_refusals() {
    let dir = TempDir::new().unwrap();
    let cell = "<table:table-cell office:value-type=\"string\"><text:p>abc</text:p>\
                </table:table-cell>";
    let table = |rows: &str| {
        ods(&format!(
            "<table:table table:name=\"t\">{rows}</table:table>"
        ))
    };
    let repeated = |rows: &str, cols: &str| {
        table(&format!(
            "<table:table-row table:number-rows-repeated=\"{rows}\">\
             <table:table-cell table:number-columns-repeated=\"{cols}\" office:value=\"1\"/>\
             </table:table-row>"
        ))
    };
    for bytes in [
        repeated("4000000000", "4000000000"),
        repeated("1048576", "20"),
        table("<table:table-row><bogus/></table:table-row>"),
        table(&format!(
            "<table:table-row>{}{cell}",
            "<text:span>".repeat(100_000)
        )),
        table("<table:table-row><table:table-cell office:value=\"x\"/></table:table-row>"),
        ods("<table:table table:name=\"open\">"),
        zip(&[("mimetype", b"application/epub+zip")]),
    ] {
        assert!(render(&dir, "a.ods", &bytes).is_err());
    }
    // A long string copied over and over runs into the text budget.
    let long = format!(
        "<table:table-row table:number-rows-repeated=\"1000\">\
         <table:table-cell table:number-columns-repeated=\"1000\" office:value-type=\"string\">\
         <text:p>{}</text:p></table:table-cell></table:table-row>",
        "x".repeat(1000)
    );
    let e = render(&dir, "a.ods", &table(&long)).unwrap_err();
    assert_eq!(e.to_string(), "too much cell text");
}

#[test]
fn encrypted_ods_is_refused() {
    let dir = TempDir::new().unwrap();
    let bytes = zip(&[
        ("mimetype", MIME),
        (
            "META-INF/manifest.xml",
            b"<manifest:file-entry><manifest:encryption-data/></manifest:file-entry>",
        ),
    ]);
    let e = render(&dir, "a.ods", &bytes).unwrap_err();
    assert_eq!(e.to_string(), "Workbook is password protected");
}

// ---- .xls ----

fn rec(typ: u16, data: &[u8]) -> Vec<u8> {
    let mut out = [typ.to_le_bytes(), (data.len() as u16).to_le_bytes()].concat();
    out.extend_from_slice(data);
    out
}

fn at(row: u16, col: u16, xf: u16) -> Vec<u8> {
    [row, col, xf]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect()
}

/// A BIFF8 workbook stream: `globals`, then the sheets, `copies` entries each.
fn biff(globals: &[u8], sheets: &[(&str, Vec<u8>)], copies: usize) -> Vec<u8> {
    let bof = rec(0x0809, &[0, 6, 5, 0]);
    let entry = |pos: usize, name: &str| {
        let mut d = (pos as u32).to_le_bytes().to_vec();
        d.extend([0, 0, name.len() as u8, 0]);
        d.extend(name.bytes());
        rec(0x0085, &d)
    };
    let mut pos = bof.len() + globals.len() + 4;
    pos += sheets
        .iter()
        .map(|s| copies * entry(0, s.0).len())
        .sum::<usize>();
    let mut head = [&bof[..], globals].concat();
    let mut bodies = Vec::new();
    for (name, body) in sheets {
        let sheet = [&bof[..], body, &rec(0x000A, &[])].concat();
        for _ in 0..copies {
            head.extend(entry(pos, name));
        }
        pos += sheet.len();
        bodies.extend(sheet);
    }
    head.extend(rec(0x000A, &[]));
    head.extend(bodies);
    head
}

fn xls(stream: &[u8]) -> Vec<u8> {
    crate::cfb::build(false, &[("Workbook", Some(stream))])
}

fn sample_xls() -> Vec<u8> {
    // XF 0 is general, XF 1 the built-in date.
    let mut globals = [rec(0x00E0, &[0, 0, 0, 0]), rec(0x00E0, &[0, 0, 14, 0])].concat();
    // Two shared strings, the second split across a CONTINUE that turns wide.
    let mut sst = vec![2, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, b'h', b'i'];
    sst.extend([4, 0, 0, b'a', b'b']);
    globals.extend(rec(0x00FC, &sst));
    globals.extend(rec(0x003C, &[1, 0xE9, 0, 0x22, 0x21]));
    let mut cells = Vec::new();
    for i in 0..2u32 {
        cells.extend(rec(
            0x00FD,
            &[at(0, i as u16, 0), i.to_le_bytes().to_vec()].concat(),
        ));
    }
    let number =
        |col, xf, v: f64| rec(0x0203, &[at(1, col, xf), v.to_le_bytes().to_vec()].concat());
    cells.extend(number(0, 0, 2.5));
    cells.extend(number(1, 1, 45356.5));
    // RK: the integer 1234 divided by 100.
    let rk = ((1234u32 << 2) | 3).to_le_bytes();
    cells.extend(rec(0x027E, &[at(1, 2, 0), rk.to_vec()].concat()));
    cells.extend(rec(0x0205, &[at(2, 0, 0), vec![0x07, 1]].concat()));
    let mut formula = at(2, 1, 0);
    formula.extend([0, 0, 0, 0, 0, 0, 0xFF, 0xFF]);
    formula.resize(22, 0);
    cells.extend(rec(0x0006, &formula));
    cells.extend(rec(0x0207, &[2, 0, 0, b'o', b'k']));
    xls(&biff(&globals, &[("S", cells)], 1))
}

#[test]
fn xls_values() {
    let dir = TempDir::new().unwrap();
    let got = render(&dir, "a.xls", &sample_xls()).unwrap();
    assert_eq!(
        got,
        [(
            "S".to_string(),
            "hi\tab\u{e9}\u{2122}\t\n2.5\t2024-03-05 12:00:00\t12.34\n#DIV/0!\tok\t".to_string()
        )]
    );
}

#[test]
fn xls_bounds() {
    let dir = TempDir::new().unwrap();
    let label = |row, col| rec(0x0204, &[at(row, col, 0), vec![1, 0, 0, b'x']].concat());
    let fail = |stream: Vec<u8>| {
        render(&dir, "a.xls", &xls(&stream))
            .unwrap_err()
            .to_string()
    };
    // Two cells at opposite corners of a sheet, twice over.
    let corners = [label(0, 0), label(u16::MAX, 255)].concat();
    let two = [("a", corners.clone()), ("b", corners)];
    assert_eq!(fail(biff(&[], &two, 1)), "too many cells");
    // Many sheets on one substream, and on one long run of CONTINUE records.
    let filler = rec(0x0201, &[0; 6]).repeat(20_000);
    assert_eq!(fail(biff(&[], &[("a", filler)], 500)), "sheets overlap");
    let chain = [rec(0x0201, &[0; 6]), rec(0x003C, &[]).repeat(30_000)].concat();
    assert_eq!(fail(biff(&[], &[("a", chain)], 500)), "sheets overlap");
}

// ---- .xlsb ----

fn rec12(typ: u16, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if typ < 128 {
        out.push(typ as u8);
    } else {
        out.extend([(typ & 0x7F) as u8 | 0x80, (typ >> 7) as u8]);
    }
    let mut len = data.len();
    loop {
        out.push((len & 0x7F) as u8 | if len > 0x7F { 0x80 } else { 0 });
        len >>= 7;
        if len == 0 {
            break;
        }
    }
    out.extend_from_slice(data);
    out
}

fn u32s(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn wide(text: &str) -> Vec<u8> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut out = u32s(&[units.len() as u32]);
    out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    out
}

/// The five parts of a workbook, for breaking one at a time.
fn xlsb_parts(cells: &[u8], sheets: usize) -> Vec<(&'static str, Vec<u8>)> {
    let strings = [
        rec12(0x009F, &u32s(&[1, 1])),
        rec12(0x0013, &[&[0], &wide("shared")[..]].concat()),
    ]
    .concat();
    let styles = [
        rec12(0x0267, &u32s(&[1])),
        rec12(0x002C, &[&[164, 0], &wide("yyyy-mm-dd")[..]].concat()),
        rec12(0x0269, &u32s(&[2])),
        rec12(0x002F, &[0, 0, 0, 0]),
        rec12(0x002F, &[0, 0, 164, 0]),
    ]
    .concat();
    let rels = b"<Relationships><Relationship Id=\"r1\" Target=\"worksheets/s.bin\"/>\
                 </Relationships>";
    let mut workbook = rec12(0x0099, &u32s(&[0]));
    for i in 0..sheets {
        let entry = [u32s(&[0, 1]), wide("r1"), wide(&format!("S{i}"))].concat();
        workbook.extend(rec12(0x009C, &entry));
    }
    workbook.extend(rec12(0x0090, &[]));
    let sheet = [
        rec12(0x0094, &u32s(&[0, 9, 0, 9])),
        rec12(0x0091, &[]),
        cells.to_vec(),
        rec12(0x0092, &[]),
    ]
    .concat();
    vec![
        ("xl/sharedStrings.bin", strings),
        ("xl/styles.bin", styles),
        ("xl/_rels/workbook.bin.rels", rels.to_vec()),
        ("xl/workbook.bin", workbook),
        ("XL\\Worksheets\\S.bin", sheet),
    ]
}

fn pack(parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let parts: Vec<(&str, &[u8])> = parts.iter().map(|(n, d)| (*n, &d[..])).collect();
    zip(&parts)
}

fn sample_cells() -> Vec<u8> {
    [
        rec12(0x0000, &u32s(&[0])),
        rec12(0x0007, &u32s(&[0, 0, 0])),
        rec12(
            0x0005,
            &[u32s(&[1, 1]), 45356f64.to_le_bytes().to_vec()].concat(),
        ),
        // RK integer 7, then short records: the next column and the one after.
        rec12(0x0002, &u32s(&[2, 0, (7 << 2) | 2])),
        rec12(0x000F, &[0, 0, 0, 0, 1]),
        rec12(0x0011, &[u32s(&[0]), wide("short")].concat()),
        rec12(0x0000, &u32s(&[2])),
        rec12(0x000B, &[u32s(&[1, 0]), vec![0x2A]].concat()),
    ]
    .concat()
}

#[test]
fn xlsb_values() {
    let dir = TempDir::new().unwrap();
    let got = render(&dir, "a.xlsb", &pack(&xlsb_parts(&sample_cells(), 1))).unwrap();
    assert_eq!(
        got,
        [(
            "S0".to_string(),
            "shared\t2024-03-05 00:00:00\t7\ttrue\tshort\n\t\t\t\t\n\t#N/A\t\t\t".to_string()
        )]
    );
}

#[test]
fn xlsb_bounds() {
    let dir = TempDir::new().unwrap();
    let fail = |parts: Vec<(&str, Vec<u8>)>| {
        render(&dir, "a.xlsb", &pack(&parts))
            .unwrap_err()
            .to_string()
    };
    let far = [
        rec12(0x0006, &[u32s(&[0, 0]), wide("a")].concat()),
        rec12(0x0000, &u32s(&[0x0010_0000])),
        rec12(0x0006, &[u32s(&[u32::MAX, 0]), wide("b")].concat()),
    ]
    .concat();
    assert_eq!(fail(xlsb_parts(&far, 1)), "too many cells");
    // A record claiming 256 MiB.
    let huge = [0x05, 0xFF, 0xFF, 0xFF, 0x7F];
    assert_eq!(fail(xlsb_parts(&huge, 1)), "record too long");
    let mut many = xlsb_parts(&[], 1);
    many[0].1 = rec12(0x009F, &u32s(&[u32::MAX, u32::MAX]));
    assert!(render(&dir, "a.xlsb", &pack(&many)).is_err());
    let path = dir.path().join("a.xlsb");
    std::fs::write(&path, pack(&xlsb_parts(&sample_cells(), 3))).unwrap();
    let mut book = open_workbook_auto(&path).unwrap();
    // What all sheets may inflate is shared between them.
    let Book::Xlsb(inner) = &mut book.0 else {
        panic!("not xlsb");
    };
    inner.spend_inflate_for_test();
    assert!(book.worksheet_range("S0").is_err());
}

#[test]
fn a_missing_part_does_not_spoil_the_next_sheet() {
    let dir = TempDir::new().unwrap();
    let mut parts = xlsb_parts(&sample_cells(), 1);
    parts[2].1 = b"<Relationships><Relationship Id=\"r1\" Target=\"worksheets/s.bin\"/>\
                   <Relationship Id=\"r2\" Target=\"worksheets/gone.bin\"/></Relationships>"
        .to_vec();
    let entry = [u32s(&[0, 2]), wide("r2"), wide("Gone")].concat();
    let end = parts[3].1.len() - rec12(0x0090, &[]).len();
    parts[3].1.splice(end..end, rec12(0x009C, &entry));
    let path = dir.path().join("a.xlsb");
    std::fs::write(&path, pack(&parts)).unwrap();
    let mut book = open_workbook_auto(&path).unwrap();
    assert!(book.worksheet_range("Gone").is_err());
    assert!(book.worksheet_range("S0").is_ok());
}

// ---- mutations ----

/// xorshift64*, so failures repeat.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
    }

    /// A few flipped bits, odd bytes, a cut or a repeated slice.
    fn damage(&mut self, data: &mut Vec<u8>) {
        for _ in 0..1 + self.below(6) {
            if data.is_empty() {
                return;
            }
            let at = self.below(data.len());
            match self.below(6) {
                0 => data[at] ^= 1 << self.below(8),
                1 => data[at] = [0, 1, 0x7F, 0x80, 0xFF, b'<', b'"'][self.below(7)],
                2 => data.truncate(at),
                3 => {
                    let end = (at + 1 + self.below(32)).min(data.len());
                    let slice = data[at..end].to_vec();
                    data.splice(at..at, slice);
                }
                4 => {
                    let end = (at + 4).min(data.len());
                    data[at..end].fill(0xFF);
                }
                _ => {
                    data.remove(at);
                }
            }
        }
    }
}

#[test]
fn damaged_workbooks_do_not_panic() {
    let dir = TempDir::new().unwrap();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let biff = sample_xls();
    let xlsb = xlsb_parts(&sample_cells(), 2);
    for round in 0..1500 {
        // The whole compound file, header and tables included.
        let mut bytes = biff.clone();
        rng.damage(&mut bytes);
        let _ = render(&dir, "a.xls", &bytes);
        // One part before it is zipped, so the checksum holds.
        let mut parts = xlsb.clone();
        let i = round % parts.len();
        rng.damage(&mut parts[i].1);
        let _ = render(&dir, "a.xlsb", &pack(&parts));
        let mut content = ODS_TABLE.as_bytes().to_vec();
        rng.damage(&mut content);
        let _ = render(&dir, "a.ods", &ods(&String::from_utf8_lossy(&content)));
        // And the zip around them.
        let mut bytes = if round % 2 == 0 {
            pack(&xlsb)
        } else {
            ods(ODS_TABLE)
        };
        rng.damage(&mut bytes);
        let _ = render(&dir, "a.bin", &bytes);
    }
}
