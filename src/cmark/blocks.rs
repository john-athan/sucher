//! The block pass: one line at a time against the stack of open containers,
//! building a tree that the inline pass then walks without recursion.

use super::inline::Inline;
use super::{Event, HeadingLevel, Options, Tag, TagEnd, scan};
use std::collections::HashMap;

/// Quotes and list items deeper than this are read as text. No real document
/// comes near, the renderer counts depth in a `u8`, and every line is matched
/// against every open container.
const MAX_DEPTH: usize = 100;

/// A table head may follow link definitions without a blank line. Looking for
/// that again on every line of a long paragraph would be quadratic.
const TABLE_LOOKBACK: usize = 8;

/// Cells a table may invent for short rows before it is cut off; without a
/// limit a wide header turns every two-byte row into thousands of cells.
const MAX_FILLED_CELLS: usize = 1 << 16;

enum Kind {
    Document,
    Quote,
    List {
        ordered: bool,
        marker: u8,
        loose: bool,
    },
    Item {
        width: usize,
    },
    Paragraph(String),
    Heading(HeadingLevel, String),
    Code(String),
    /// Each line with the columns of indentation that are not part of it.
    Html(Vec<(usize, String)>),
    /// Cells of all rows, `columns` to a row; the first row is the head.
    Table {
        columns: usize,
        cells: Vec<String>,
    },
    Rule,
    Nothing,
}

struct Node {
    kind: Kind,
    children: Vec<usize>,
}

#[derive(Clone, Copy)]
enum Leaf {
    None,
    Paragraph { lines: usize },
    Fence { mark: u8, len: usize, indent: usize },
    Indented { blank_from: usize },
    Html { end: HtmlEnd },
    Table { filled: usize },
}

#[derive(Clone, Copy)]
enum HtmlEnd {
    Text(&'static str),
    RawTag,
    Blank,
}

/// A position in one line. Tabs stop every four columns, and a container may
/// take only part of one; `pending` holds the columns left over.
#[derive(Clone, Copy)]
struct Line<'a> {
    s: &'a str,
    pos: usize,
    col: usize,
    pending: usize,
    /// Whether a line end followed; the last line of a file may have none.
    eol: bool,
}

impl<'a> Line<'a> {
    fn new(s: &'a str, eol: bool) -> Self {
        Line {
            eol,
            s,
            pos: 0,
            col: 0,
            pending: 0,
        }
    }

    /// The columns of white space ahead, counted no further than `max`.
    fn indent(&self, max: usize) -> usize {
        let mut n = self.pending;
        let mut col = self.col + self.pending;
        for c in self.s.bytes().skip(self.pos) {
            if n >= max {
                break;
            }
            let w = match c {
                b' ' => 1,
                b'\t' => 4 - col % 4,
                _ => break,
            };
            n += w;
            col += w;
        }
        n.min(max)
    }

    fn advance(&mut self, mut n: usize) {
        while n > 0 {
            if self.pending > 0 {
                let k = n.min(self.pending);
                self.pending -= k;
                self.col += k;
                n -= k;
                continue;
            }
            match self.s.as_bytes().get(self.pos) {
                Some(b' ') => self.pending = 1,
                Some(b'\t') => self.pending = 4 - self.col % 4,
                _ => break,
            }
            self.pos += 1;
        }
    }

    /// Steps over marker characters, which are never white space.
    fn bump(&mut self, n: usize) {
        self.pos += n;
        self.col += n;
    }

    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }

    /// The first thing after the white space.
    fn text(&self) -> &'a str {
        self.rest().trim_start_matches([' ', '\t'])
    }

    fn blank(&self) -> bool {
        self.text().is_empty()
    }

    /// The line as an HTML block keeps it.
    fn html(&self) -> (usize, String) {
        let mut s = self.rest().to_string();
        if self.eol {
            s.push('\n');
        }
        (self.pending, s)
    }

    /// The line as a code block keeps it.
    fn push_to(&self, out: &mut String) {
        out.extend(std::iter::repeat_n(' ', self.pending));
        out.push_str(self.rest());
        if self.eol {
            out.push('\n');
        }
    }
}

pub(super) struct Document {
    nodes: Vec<Node>,
    refs: HashMap<String, String>,
}

struct Blocks {
    doc: Document,
    options: Options,
    /// Open containers, the document first.
    open: Vec<usize>,
    leaf: Leaf,
    last_blank: bool,
}

pub(super) fn parse(src: &str, options: Options) -> Document {
    let mut b = Blocks {
        doc: Document {
            nodes: vec![Node {
                kind: Kind::Document,
                children: Vec::new(),
            }],
            refs: HashMap::new(),
        },
        options,
        open: vec![0],
        leaf: Leaf::None,
        last_blank: false,
    };
    let mut rest = src;
    let mut line = next_line(&mut rest);
    while let Some(current) = line {
        line = next_line(&mut rest);
        let eol = line.is_some() || src.ends_with(['\n', '\r']);
        b.line(Line::new(current, eol), line);
    }
    b.close_leaf();
    b.doc
}

fn next_line<'a>(rest: &mut &'a str) -> Option<&'a str> {
    if rest.is_empty() {
        return None;
    }
    let b = rest.as_bytes();
    let end = b.iter().position(|&c| c == b'\n' || c == b'\r');
    let end = end.unwrap_or(b.len());
    let line = &rest[..end];
    let eol = if b[end..].starts_with(b"\r\n") { 2 } else { 1 };
    *rest = &rest[(end + eol).min(rest.len())..];
    Some(line)
}

impl Blocks {
    /// How many of the open containers this line continues, the document
    /// included. A list counts only together with one of its items.
    fn match_containers(&self, line: &mut Line) -> usize {
        let mut matched = 1;
        for (i, &n) in self.open.iter().enumerate().skip(1) {
            match self.doc.nodes[n].kind {
                Kind::Quote => {
                    let indent = line.indent(4);
                    if indent > 3 || !line.text().starts_with('>') {
                        break;
                    }
                    quote_marker(line, indent);
                }
                Kind::Item { width } => {
                    // an item may begin with one blank line, not two
                    if line.blank() && self.doc.nodes[n].children.is_empty() {
                        break;
                    }
                    if line.indent(width) >= width {
                        line.advance(width);
                    } else if line.blank() {
                        line.advance(usize::MAX);
                    } else {
                        break;
                    }
                }
                _ => continue,
            }
            matched = i + 1;
        }
        matched
    }

    fn line(&mut self, mut line: Line, next: Option<&str>) {
        let matched = self.match_containers(&mut line);
        let all = matched == self.open.len();
        // a last line of nothing but space, with no line end, adds nothing
        if !line.eol && line.blank() && matches!(self.leaf, Leaf::Fence { .. } | Leaf::Html { .. })
        {
            return;
        }
        match self.leaf {
            Leaf::Fence { mark, len, indent } if all => {
                if line.indent(4) < 4 && closes_fence(line.text(), mark, len) {
                    self.leaf = Leaf::None;
                } else {
                    line.advance(line.indent(indent));
                    line.push_to(self.leaf_text());
                }
                return;
            }
            Leaf::Indented { .. } if all && (line.indent(4) >= 4 || line.blank()) => {
                line.advance(4);
                let blank = line.blank();
                let text = self.leaf_text();
                let before = text.len();
                line.push_to(text);
                if let Leaf::Indented { blank_from } = &mut self.leaf {
                    // trailing blank lines are cut off when the block closes
                    if !blank {
                        *blank_from =
                            before + line.pending + line.rest().len() + usize::from(line.eol);
                    }
                }
                self.last_blank = blank;
                return;
            }
            Leaf::Html { end } if all && !(matches!(end, HtmlEnd::Blank) && line.blank()) => {
                let n = self.current_leaf();
                if let Kind::Html(lines) = &mut self.doc.nodes[n].kind {
                    lines.push(line.html());
                }
                if html_ends(end, line.rest()) {
                    self.leaf = Leaf::None;
                }
                return;
            }
            Leaf::Table { filled } if all => {
                let row = line.text();
                if !self.interrupts(row, true, true) && self.table_row(row, filled) {
                    return;
                }
                self.close_leaf();
            }
            Leaf::Paragraph { lines } => {
                if self.continue_paragraph(&line, lines, all, next) {
                    return;
                }
                self.close_leaf();
            }
            _ => self.close_leaf(),
        }
        self.start(line, matched);
    }

    /// Takes the line into the open paragraph, if it belongs there.
    fn continue_paragraph(
        &mut self,
        line: &Line,
        lines: usize,
        all: bool,
        next: Option<&str>,
    ) -> bool {
        let text = line.text();
        if text.is_empty() {
            return false;
        }
        let indented = line.indent(4) >= 4;
        let tables = self.options.has(Options::ENABLE_TABLES);
        if tables && all && !indented && lines <= TABLE_LOOKBACK && self.table(text, lines) {
            return true;
        }
        if !indented {
            if all && let Some(level) = setext(text) {
                let n = self.current_leaf();
                let Kind::Paragraph(p) = &mut self.doc.nodes[n].kind else {
                    return false;
                };
                let mut body = std::mem::take(p);
                strip_definitions(&mut body, &mut self.doc.refs);
                if !body.is_empty() {
                    self.doc.nodes[n].kind = Kind::Heading(level, body);
                    self.leaf = Leaf::None;
                    return true;
                }
                // Only definitions so far: the line cannot underline them.
                if level == HeadingLevel::H2 && thematic_break(text) {
                    return false;
                }
                *p = text.to_string();
                self.leaf = Leaf::Paragraph { lines: 1 };
                return true;
            }
            if self.interrupts(text, all, false) || self.table_interrupts(text, next) {
                return false;
            }
        }
        // the indentation stays: the inline pass drops it, except inside code
        // spans and HTML, where the original keeps it
        let p = self.leaf_text();
        p.push('\n');
        p.push_str(line.rest());
        self.leaf = Leaf::Paragraph { lines: lines + 1 };
        true
    }

    /// Whether this line ends a paragraph or a table above it. `current` says
    /// that the paragraph's containers all continue on this line.
    fn interrupts(&self, text: &str, current: bool, in_table: bool) -> bool {
        text.is_empty()
            || thematic_break(text)
            || atx(text).is_some()
            || fence(text).is_some()
            || (self.open.len() <= MAX_DEPTH
                && (text.starts_with('>')
                    || list_marker(text).is_some_and(|m| {
                        // only a bullet or a "1." with content may cut in
                        !current
                            || in_table
                            || ((!m.ordered || m.number == 1) && !text[m.len..].trim().is_empty())
                    })))
            || html_start(text).is_some()
    }

    fn start(&mut self, mut line: Line, matched: usize) {
        // A list whose item did not match stays for now: the next item may follow.
        let keep = matched
            + usize::from(
                self.open
                    .get(matched)
                    .is_some_and(|&n| matches!(self.doc.nodes[n].kind, Kind::List { .. })),
            );
        self.open.truncate(keep);
        let mut opened = false;
        while self.open.len() <= MAX_DEPTH {
            let indent = line.indent(4);
            let text = line.text();
            if indent >= 4 {
                break;
            }
            if text.starts_with('>') {
                quote_marker(&mut line, indent);
                let quote = self.add(Kind::Quote);
                self.open.push(quote);
            } else if let Some(m) = list_marker(text).filter(|_| !thematic_break(text)) {
                line.advance(indent);
                line.bump(m.len);
                let spaces = line.indent(5);
                let padding = if line.blank() || spaces > 4 {
                    1
                } else {
                    spaces
                };
                line.advance(padding);
                self.add_item(&m, indent + m.len + padding);
            } else {
                break;
            }
            opened = true;
            self.last_blank = false;
        }
        if line.blank() {
            let quoted = self
                .open
                .last()
                .is_some_and(|&n| matches!(self.doc.nodes[n].kind, Kind::Quote));
            if !quoted && !opened {
                self.last_blank = true;
            }
            return;
        }
        self.start_leaf(line);
        self.last_blank = false;
    }

    fn start_leaf(&mut self, mut line: Line) {
        let indent = line.indent(4);
        if indent >= 4 {
            line.advance(4);
            let mut text = String::new();
            line.push_to(&mut text);
            let blank_from = text.len();
            self.add(Kind::Code(text));
            self.leaf = Leaf::Indented { blank_from };
            return;
        }
        let text = line.text();
        if let Some(end) = html_start(text).or_else(|| lone_tag(text)) {
            line.advance(indent);
            let done = html_ends(end, line.rest());
            let (_, first) = line.html();
            self.add(Kind::Html(vec![(indent, first)]));
            if !done {
                self.leaf = Leaf::Html { end };
            }
        } else if thematic_break(text) {
            self.add(Kind::Rule);
        } else if let Some((level, content)) = atx(text) {
            self.add(Kind::Heading(level, content.to_string()));
        } else if let Some((mark, len)) = fence(text) {
            self.add(Kind::Code(String::new()));
            self.leaf = Leaf::Fence { mark, len, indent };
        } else {
            self.add(Kind::Paragraph(text.to_string()));
            self.leaf = Leaf::Paragraph { lines: 1 };
        }
    }

    fn add_item(&mut self, m: &Marker, width: usize) {
        let same = self.open.last().is_some_and(|&n| {
            matches!(self.doc.nodes[n].kind,
                Kind::List { ordered, marker, .. } if ordered == m.ordered && marker == m.marker)
        });
        if !same {
            if self.top_is_list() {
                self.open.pop();
            }
            let list = self.add(Kind::List {
                ordered: m.ordered,
                marker: m.marker,
                loose: false,
            });
            self.open.push(list);
        }
        let item = self.add(Kind::Item { width });
        self.open.push(item);
    }

    fn top_is_list(&self) -> bool {
        self.open
            .last()
            .is_some_and(|&n| matches!(self.doc.nodes[n].kind, Kind::List { .. }))
    }

    /// Appends a node to the innermost container, and notes a blank line that
    /// thereby came to lie between two parts of a list.
    fn add(&mut self, kind: Kind) -> usize {
        if !matches!(kind, Kind::Item { .. }) && self.top_is_list() {
            self.open.pop();
        }
        let parent = *self.open.last().unwrap_or(&0);
        if self.last_blank && !self.doc.nodes[parent].children.is_empty() {
            let list = match self.doc.nodes[parent].kind {
                Kind::List { .. } => Some(parent),
                Kind::Item { .. } => self.open.iter().rev().nth(1).copied(),
                _ => None,
            };
            if let Some(n) = list
                && let Kind::List { loose, .. } = &mut self.doc.nodes[n].kind
            {
                *loose = true;
            }
        }
        let id = self.doc.nodes.len();
        self.doc.nodes.push(Node {
            kind,
            children: Vec::new(),
        });
        self.doc.nodes[parent].children.push(id);
        id
    }

    /// The open leaf is always the newest node.
    fn current_leaf(&self) -> usize {
        self.doc.nodes.len() - 1
    }

    fn leaf_text(&mut self) -> &mut String {
        let n = self.current_leaf();
        match &mut self.doc.nodes[n].kind {
            Kind::Paragraph(s) | Kind::Code(s) => s,
            _ => unreachable!("only text leaves are continued"),
        }
    }

    fn close_leaf(&mut self) {
        let n = self.doc.nodes.len() - 1;
        match std::mem::replace(&mut self.leaf, Leaf::None) {
            Leaf::Paragraph { .. } => {
                if let Kind::Paragraph(p) = &mut self.doc.nodes[n].kind {
                    strip_definitions(p, &mut self.doc.refs);
                    if p.is_empty() {
                        self.doc.nodes[n].kind = Kind::Nothing;
                    }
                }
            }
            Leaf::Indented { blank_from } => {
                if let Kind::Code(s) = &mut self.doc.nodes[n].kind {
                    s.truncate(blank_from);
                }
            }
            _ => {}
        }
    }

    /// Turns the paragraph into a table if `text` is the delimiter row below
    /// its only line, definitions aside.
    fn table(&mut self, text: &str, lines: usize) -> bool {
        let Some(columns) = delimiter_row(text) else {
            return false;
        };
        let n = self.current_leaf();
        let Kind::Paragraph(p) = &self.doc.nodes[n].kind else {
            return false;
        };
        if lines > 1 && !p.starts_with('[') {
            return false;
        }
        let mut head = p.clone();
        let mut refs = HashMap::new();
        strip_definitions(&mut head, &mut refs);
        // a backslash at the end of the line is a hard break, not a table head
        let slashes = head.len() - head.trim_end_matches('\\').len();
        if head.contains('\n') || slashes % 2 == 1 || header_columns(&head) != Some(columns) {
            return false;
        }
        for (key, url) in refs {
            self.doc.refs.entry(key).or_insert(url);
        }
        let cells = cells(&head, columns);
        self.doc.nodes[n].kind = Kind::Table { columns, cells };
        self.leaf = Leaf::Table { filled: 0 };
        true
    }

    /// A row that starts with a pipe, followed by a delimiter row, may cut a
    /// paragraph short. That takes a look at the line after this one.
    fn table_interrupts(&self, text: &str, next: Option<&str>) -> bool {
        if !self.options.has(Options::ENABLE_TABLES) || !text.starts_with('|') {
            return false;
        }
        let Some(next) = next else {
            return false;
        };
        let mut line = Line::new(next, true);
        self.match_containers(&mut line) == self.open.len()
            && line.indent(4) < 4
            && delimiter_row(line.text()).is_some_and(|n| header_columns(text) == Some(n))
    }

    fn table_row(&mut self, row: &str, mut filled: usize) -> bool {
        let n = self.current_leaf();
        let Kind::Table {
            columns,
            cells: all,
        } = &mut self.doc.nodes[n].kind
        else {
            return false;
        };
        let new = cells(row, *columns);
        let found = count_cells(row).min(*columns);
        filled += *columns - found;
        if found == 0 || filled > MAX_FILLED_CELLS {
            return false;
        }
        all.extend(new);
        self.leaf = Leaf::Table { filled };
        true
    }
}

fn quote_marker(line: &mut Line, indent: usize) {
    line.advance(indent);
    line.bump(1);
    line.advance(line.indent(1));
}

/// Positions of the pipes that separate cells.
fn pipes(row: &str) -> impl Iterator<Item = usize> {
    let b = row.as_bytes();
    (0..b.len()).filter(move |&i| b[i] == b'|' && (i == 0 || b[i - 1] != b'\\'))
}

fn header_columns(row: &str) -> Option<usize> {
    let row = row.trim_end();
    let (mut count, mut last) = (0, 0);
    for i in pipes(row) {
        count += 1;
        last = i;
    }
    if count == 0 {
        return None;
    }
    let mut columns: usize = count + 1;
    columns -= usize::from(row.starts_with('|'));
    columns -= usize::from(last + 1 == row.len());
    Some(columns)
}

/// The number of columns of a `|---|:-:|` line.
fn delimiter_row(text: &str) -> Option<usize> {
    let b = text.as_bytes();
    let (mut columns, mut pipe, mut hyphen, mut in_column) = (0, false, false, false);
    let mut start = true;
    for (i, &c) in b.iter().enumerate() {
        match c {
            b' ' => {}
            b':' => start = false,
            b'-' => {
                start = false;
                hyphen = true;
                in_column = true;
            }
            b'|' => {
                pipe = true;
                start = true;
                if i > 0 {
                    if !in_column {
                        return None;
                    }
                    columns += 1;
                    in_column = false;
                }
            }
            _ => return None,
        }
    }
    columns += usize::from(!start);
    (pipe && hyphen).then_some(columns)
}

/// The raw cells of a row, each trimmed.
fn row_cells(row: &str) -> impl Iterator<Item = &str> {
    let mut rest = row.strip_prefix('|').unwrap_or(row).trim_start();
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = pipes(rest).next();
        let cell = rest[..end.unwrap_or(rest.len())].trim_end();
        rest = rest[end.map_or(rest.len(), |e| e + 1)..].trim_start();
        Some(cell)
    })
}

fn count_cells(row: &str) -> usize {
    row_cells(row).count()
}

/// Exactly `columns` cells: short rows are filled, long ones cut. A backslash
/// before a pipe belongs to the table and goes away here.
fn cells(row: &str, columns: usize) -> Vec<String> {
    row_cells(row)
        .map(|c| c.replace("\\|", "|"))
        .chain(std::iter::repeat_with(String::new))
        .take(columns)
        .collect()
}

fn thematic_break(text: &str) -> bool {
    let Some(&mark @ (b'-' | b'_' | b'*')) = text.as_bytes().first() else {
        return false;
    };
    let mut n = 0;
    text.bytes().all(|c| {
        n += usize::from(c == mark);
        c == mark || c == b' ' || c == b'\t'
    }) && n >= 3
}

fn atx(text: &str) -> Option<(HeadingLevel, &str)> {
    use HeadingLevel::*;
    let n = text.bytes().take(7).take_while(|&c| c == b'#').count();
    let level = *[H1, H2, H3, H4, H5, H6].get(n.checked_sub(1)?)?;
    let rest = &text[n..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let mut body = rest.trim_matches([' ', '\t']);
    let stripped = body.trim_end_matches('#');
    if stripped.is_empty() || stripped.ends_with([' ', '\t']) {
        body = stripped.trim_end_matches([' ', '\t']);
    }
    Some((level, body))
}

fn setext(text: &str) -> Option<HeadingLevel> {
    let t = text.trim_end_matches([' ', '\t']);
    let level = match t.as_bytes().first()? {
        b'=' => HeadingLevel::H1,
        b'-' => HeadingLevel::H2,
        _ => return None,
    };
    t.bytes().all(|c| c == t.as_bytes()[0]).then_some(level)
}

fn fence(text: &str) -> Option<(u8, usize)> {
    let &mark = text.as_bytes().first()?;
    if mark != b'`' && mark != b'~' {
        return None;
    }
    let len = text.bytes().take_while(|&c| c == mark).count();
    (len >= 3 && !(mark == b'`' && text[len..].contains('`'))).then_some((mark, len))
}

fn closes_fence(text: &str, mark: u8, len: usize) -> bool {
    let n = text.bytes().take_while(|&c| c == mark).count();
    n >= len && text[n..].trim_matches([' ', '\t']).is_empty()
}

struct Marker {
    ordered: bool,
    marker: u8,
    number: u64,
    len: usize,
}

fn list_marker(text: &str) -> Option<Marker> {
    let b = text.as_bytes();
    let digits = b.iter().take(10).take_while(|c| c.is_ascii_digit()).count();
    let ordered = digits > 0;
    let marker = *b.get(digits)?;
    let fits = if ordered {
        digits <= 9 && (marker == b'.' || marker == b')')
    } else {
        matches!(marker, b'-' | b'+' | b'*')
    };
    if !fits || !matches!(b.get(digits + 1), None | Some(b' ' | b'\t')) {
        return None;
    }
    Some(Marker {
        ordered,
        marker,
        number: text[..digits].parse().unwrap_or(0),
        len: digits + 1,
    })
}

const BLOCK_TAGS: &str = " address article aside base basefont blockquote body caption center \
col colgroup dd details dialog dir div dl dt fieldset figcaption figure footer form frame \
frameset h1 h2 h3 h4 h5 h6 head header hr html iframe legend li link main menu menuitem nav \
noframes ol optgroup option p param search section summary table tbody td tfoot th thead title \
tr track ul ";

const RAW_TAGS: [&str; 4] = ["pre", "script", "style", "textarea"];

/// The kinds of HTML block that may interrupt a paragraph, told by how they end.
fn html_start(text: &str) -> Option<HtmlEnd> {
    let rest = text.strip_prefix('<')?;
    if rest.starts_with("!--") {
        return Some(HtmlEnd::Text("-->"));
    }
    if rest.starts_with('?') {
        return Some(HtmlEnd::Text("?>"));
    }
    if rest.starts_with("![CDATA[") {
        return Some(HtmlEnd::Text("]]>"));
    }
    if rest.starts_with('!') && rest.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic) {
        return Some(HtmlEnd::Text(">"));
    }
    let name_at = rest.strip_prefix('/').unwrap_or(rest);
    let len = name_at
        .bytes()
        .take(16)
        .take_while(u8::is_ascii_alphanumeric)
        .count();
    let name = name_at[..len].to_ascii_lowercase();
    let after = &name_at[len..];
    let ends = after.is_empty() || after.starts_with([' ', '\t', '>']);
    if !rest.starts_with('/') && ends && RAW_TAGS.contains(&name.as_str()) {
        return Some(HtmlEnd::RawTag);
    }
    let block =
        len > 0 && (ends || after.starts_with("/>")) && BLOCK_TAGS.contains(&format!(" {name} "));
    block.then_some(HtmlEnd::Blank)
}

/// Any other complete tag alone on its line; this one cannot interrupt.
fn lone_tag(text: &str) -> Option<HtmlEnd> {
    let n = scan::tag(text, &mut 0)?;
    text[n..].trim().is_empty().then_some(HtmlEnd::Blank)
}

fn html_ends(end: HtmlEnd, line: &str) -> bool {
    match end {
        HtmlEnd::Text(t) => line.contains(t),
        HtmlEnd::RawTag => line.match_indices("</").any(|(i, _)| {
            let rest = &line.as_bytes()[i + 2..];
            RAW_TAGS.iter().any(|t| {
                rest.len() > t.len()
                    && rest[..t.len()].eq_ignore_ascii_case(t.as_bytes())
                    && rest[t.len()] == b'>'
            })
        }),
        HtmlEnd::Blank => false,
    }
}

/// Moves the link reference definitions at the head of a paragraph into `refs`.
fn strip_definitions(p: &mut String, refs: &mut HashMap<String, String>) {
    let mut used = 0;
    loop {
        let rest = p[used..].trim_start_matches([' ', '\t']);
        let Some((key, url, n)) = definition(rest) else {
            break;
        };
        refs.entry(key).or_insert(url);
        used = p.len() - rest.len() + n;
    }
    if used > 0 {
        let rest = p[used..].trim_start_matches([' ', '\t']);
        p.drain(..p.len() - rest.len());
    }
}

fn definition(s: &str) -> Option<(String, String, usize)> {
    let b = s.as_bytes();
    let (label, n) = scan::label(s)?;
    if b.get(n) != Some(&b':') {
        return None;
    }
    let key = scan::label_key(label);
    if key.is_empty() {
        return None;
    }
    let at = scan::skip_space(b, n + 1);
    let (dest, after) = scan::destination(s, at, &mut 0)?;
    if after == at {
        return None;
    }
    // the length up to the next line, if nothing but space is left on this one
    let line_end = |i: usize| {
        let rest = s[i..].trim_start_matches([' ', '\t']);
        let at = s.len() - rest.len();
        match rest.bytes().next() {
            None => Some(at),
            Some(b'\n') => Some(at + 1),
            _ => None,
        }
    };
    let spaced = scan::skip_space(b, after);
    let titled = if spaced > after {
        scan::title(s, spaced, &mut 0).and_then(line_end)
    } else {
        None
    };
    let len = titled.or_else(|| line_end(after))?;
    Some((key, scan::unescape(dest), len))
}

impl Document {
    pub(super) fn into_events(mut self, src_len: usize, options: Options) -> Vec<Event> {
        enum Step {
            Node(usize, bool),
            End(TagEnd),
        }
        let mut inline = Inline::new(std::mem::take(&mut self.refs), src_len, options);
        let mut out = Vec::new();
        let mut todo: Vec<Step> = Vec::new();
        let push = |todo: &mut Vec<Step>, children: &[usize], tight: bool| {
            todo.extend(children.iter().rev().map(|&c| Step::Node(c, tight)));
        };
        push(&mut todo, &self.nodes[0].children, false);
        while let Some(step) = todo.pop() {
            let (n, tight) = match step {
                Step::End(end) => {
                    out.push(Event::End(end));
                    continue;
                }
                Step::Node(n, tight) => (n, tight),
            };
            let children = std::mem::take(&mut self.nodes[n].children);
            let mut open = |out: &mut Vec<Event>, tag: Tag, end: TagEnd| {
                out.push(Event::Start(tag));
                todo.push(Step::End(end));
            };
            match std::mem::replace(&mut self.nodes[n].kind, Kind::Nothing) {
                Kind::Document | Kind::Nothing => {}
                Kind::Quote => {
                    open(&mut out, Tag::BlockQuote(()), TagEnd::BlockQuote(()));
                    push(&mut todo, &children, false);
                }
                Kind::List { loose, .. } => {
                    open(&mut out, Tag::List(()), TagEnd::List(()));
                    push(&mut todo, &children, !loose);
                }
                Kind::Item { .. } => {
                    open(&mut out, Tag::Item, TagEnd::Item);
                    push(&mut todo, &children, tight);
                }
                Kind::Paragraph(text) => {
                    let text = text.trim_end_matches([' ', '\t']);
                    if tight {
                        inline.run(text, &mut out);
                    } else {
                        out.push(Event::Start(Tag::Paragraph));
                        inline.run(text, &mut out);
                        out.push(Event::End(TagEnd::Paragraph));
                    }
                }
                Kind::Heading(level, text) => {
                    out.push(Event::Start(Tag::Heading { level }));
                    inline.run(text.trim_end_matches([' ', '\t']), &mut out);
                    out.push(Event::End(TagEnd::Heading(())));
                }
                Kind::Code(text) => {
                    out.push(Event::Start(Tag::CodeBlock(())));
                    if !text.is_empty() {
                        out.push(Event::Text(text));
                    }
                    out.push(Event::End(TagEnd::CodeBlock));
                }
                Kind::Html(lines) => {
                    out.push(Event::Start(Tag::HtmlBlock));
                    for (indent, line) in lines {
                        // the original hands this indentation out as text,
                        // and a renderer shows it
                        if indent > 0 {
                            out.push(Event::Text(" ".repeat(indent)));
                        }
                        out.push(Event::Html(line));
                    }
                    out.push(Event::End(TagEnd::HtmlBlock));
                }
                Kind::Rule => out.push(Event::Rule),
                Kind::Table { columns, cells } => {
                    out.push(Event::Start(Tag::Table(())));
                    for (i, row) in cells.chunks(columns.max(1)).enumerate() {
                        let (tag, end) = if i == 0 {
                            (Tag::TableHead, TagEnd::TableHead)
                        } else {
                            (Tag::TableRow, TagEnd::TableRow)
                        };
                        out.push(Event::Start(tag));
                        for cell in row {
                            out.push(Event::Start(Tag::TableCell));
                            inline.run(cell, &mut out);
                            out.push(Event::End(TagEnd::TableCell));
                        }
                        out.push(Event::End(end));
                    }
                    out.push(Event::End(TagEnd::Table));
                }
            }
        }
        out
    }
}
