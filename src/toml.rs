// A TOML 1.1 reader for sucher's one config file. The only answer a broken file
// gets is "use the defaults", so this reports no positions, just `None`; what
// matters is that it refuses exactly what a full TOML parser refuses. That
// includes numbers and dates that do not fit, wherever they stand: a config that
// was ignored before must not start to apply.

use std::collections::BTreeMap;

/// Arrays and inline tables may nest this deep, and a key may have this many
/// dotted parts. The parser recurses, so both are caps on the stack.
const MAX_DEPTH: usize = 80;

pub type Table = BTreeMap<String, Value>;

/// A parsed value. Numbers and dates are checked but not kept: no setting is one.
#[derive(Debug, PartialEq)]
pub enum Value {
    String(String),
    Boolean(bool),
    Integer,
    Float,
    Datetime,
    Array(Vec<Value>),
    Table(Table),
}

/// Parse a whole document; `None` if any part of it is not valid TOML.
pub fn parse(text: &str) -> Option<Table> {
    let mut p = Parser {
        text: text.strip_prefix('\u{feff}').unwrap_or(text),
        at: 0,
    };
    p.document().map(Node::into_table)
}

/// How a table came to be, which decides what may still be added to it.
#[derive(Clone, Copy, Default)]
struct Flags {
    /// Named only as the parent of something else, so a header may still define it.
    implicit: bool,
    /// Made by a dotted key.
    dotted: bool,
    /// Written as `{ ... }`, and closed for good.
    inline: bool,
}

/// The tree while it is being built, with what TOML's redefinition rules need.
enum Node {
    Leaf(Value),
    Array(Vec<Node>),
    /// `[[name]]`: the only kind of array that later headers can extend.
    Tables(Vec<Node>),
    Table(Flags, BTreeMap<String, Node>),
}

impl Node {
    fn into_value(self) -> Value {
        match self {
            Node::Leaf(value) => value,
            Node::Array(items) | Node::Tables(items) => {
                Value::Array(items.into_iter().map(Node::into_value).collect())
            }
            table => Value::Table(table.into_table()),
        }
    }

    fn into_table(self) -> Table {
        match self {
            Node::Table(_, map) => map.into_iter().map(|(k, v)| (k, v.into_value())).collect(),
            _ => Table::new(),
        }
    }
}

type Map = BTreeMap<String, Node>;

struct Header {
    path: Vec<String>,
    key: String,
    array: bool,
}

/// Walk from a `[header]` or a dotted key to the table that holds its last part,
/// creating implicit tables on the way. `None` where TOML forbids the step.
fn descend<'t>(mut table: &'t mut Map, path: &[String], dotted: bool) -> Option<&'t mut Node> {
    let (first, rest) = path.split_first()?;
    let mut node = table
        .entry(first.clone())
        .or_insert_with(|| implicit(dotted));
    enter(node, dotted)?;
    for key in rest {
        table = children(node)?;
        node = table.entry(key.clone()).or_insert_with(|| implicit(dotted));
        enter(node, dotted)?;
    }
    Some(node)
}

fn implicit(dotted: bool) -> Node {
    let flags = Flags {
        implicit: true,
        dotted,
        inline: false,
    };
    Node::Table(flags, Map::new())
}

/// May a path run through this node?
fn enter(node: &mut Node, dotted: bool) -> Option<()> {
    match node {
        Node::Tables(_) => Some(()),
        Node::Table(flags, _) if !flags.inline => {
            if dotted {
                // Dotted keys may not add to a table that has its own header.
                if !flags.implicit {
                    return None;
                }
                flags.dotted = true;
            }
            Some(())
        }
        _ => None,
    }
}

/// The entries behind a node that `enter` let through.
fn children(node: &mut Node) -> Option<&mut Map> {
    match node {
        Node::Table(_, map) => Some(map),
        Node::Tables(items) => match items.last_mut()? {
            Node::Table(_, map) => Some(map),
            _ => None,
        },
        _ => None,
    }
}

/// Put a key of a `[section]` (or of the top level) into that table.
fn insert(table: &mut Map, mut path: Vec<String>, value: Node) -> Option<()> {
    let key = path.pop()?;
    let target = if path.is_empty() {
        table
    } else {
        let parent = descend(table, &path, true)?;
        if !matches!(parent, Node::Table(flags, _) if flags.implicit) {
            return None;
        }
        children(parent)?
    };
    vacant(target, key, value)
}

/// Put a key of a `{ inline table }` into it. Its dotted tables are closed with
/// it, so their rules differ slightly from a section's.
fn insert_inline(table: &mut Map, mut path: Vec<String>, value: Node) -> Option<()> {
    let key = path.pop()?;
    let mut target = table;
    for part in path {
        let node = target.entry(part).or_insert_with(|| {
            let flags = Flags {
                implicit: true,
                dotted: true,
                inline: true,
            };
            Node::Table(flags, Map::new())
        });
        target = match node {
            Node::Table(flags, map) if flags.implicit => map,
            _ => return None,
        };
    }
    vacant(target, key, value)
}

fn vacant(table: &mut Map, key: String, value: Node) -> Option<()> {
    match table.entry(key) {
        std::collections::btree_map::Entry::Vacant(slot) => {
            slot.insert(value);
            Some(())
        }
        std::collections::btree_map::Entry::Occupied(_) => None,
    }
}

/// File a finished `[section]` under its header.
fn close_section(root: &mut Map, header: Header, flags: Flags, section: Map) -> Option<()> {
    let parent = if header.path.is_empty() {
        root
    } else {
        children(descend(root, &header.path, false)?)?
    };
    let table = Node::Table(flags, section);
    if header.array {
        match parent
            .entry(header.key)
            .or_insert_with(|| Node::Tables(Vec::new()))
        {
            Node::Tables(items) => items.push(table),
            _ => return None,
        }
        Some(())
    } else {
        vacant(parent, header.key, table)
    }
}

/// Start the `[section]` for a header, taking over a table that so far only
/// existed because a longer header named it.
fn open_section(root: &mut Map, header: &Header) -> Option<Map> {
    if header.array {
        return Some(Map::new());
    }
    let parent = if header.path.is_empty() {
        root
    } else {
        children(descend(root, &header.path, false)?)?
    };
    match parent.remove(&header.key) {
        None => Some(Map::new()),
        Some(Node::Table(flags, map)) if flags.implicit && !flags.dotted => Some(map),
        Some(_) => None,
    }
}

fn is_bare_key(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// What ends an unquoted word.
fn is_delimiter(b: u8) -> bool {
    b".=,[]{} \t#\r\n".contains(&b)
}

fn is_control(c: char) -> bool {
    (c < ' ' && c != '\t') || c == '\u{7f}'
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn eat(&mut self, token: &str) -> bool {
        let found = self.rest().starts_with(token);
        if found {
            self.at += token.len();
        }
        found
    }

    fn next_char(&mut self) -> Option<char> {
        let c = self.rest().chars().next()?;
        self.at += c.len_utf8();
        Some(c)
    }

    fn take_while(&mut self, keep: impl Fn(u8) -> bool) -> &'a str {
        let rest = self.rest();
        let n = rest.bytes().position(|b| !keep(b)).unwrap_or(rest.len());
        self.at += n;
        &rest[..n]
    }

    fn whitespace(&mut self) {
        self.take_while(|b| b == b' ' || b == b'\t');
    }

    fn newline(&mut self) -> bool {
        self.eat("\n") || self.eat("\r\n")
    }

    fn comment(&mut self) -> Option<()> {
        if self.eat("#") {
            let body = self.take_while(|b| b != b'\r' && b != b'\n');
            if body.chars().any(is_control) {
                return None;
            }
        }
        Some(())
    }

    /// The rest of a line after a header or a value.
    fn line_end(&mut self) -> Option<()> {
        self.whitespace();
        self.comment()?;
        (self.newline() || self.rest().is_empty()).then_some(())
    }

    /// Whitespace, comments and line breaks, as arrays and inline tables allow.
    fn blank(&mut self) -> Option<()> {
        loop {
            self.whitespace();
            self.comment()?;
            if !self.newline() {
                // A comment must run to a line break, never to a lone CR.
                return (self.peek() != Some(b'\r')).then_some(());
            }
        }
    }

    fn document(&mut self) -> Option<Node> {
        let mut root = Map::new();
        let mut section = Map::new();
        let mut header: Option<Header> = None;
        loop {
            self.whitespace();
            match self.peek() {
                None => break,
                Some(b'#' | b'\r' | b'\n') => self.line_end()?,
                Some(b'[') => {
                    // The previous section is filed before the next one opens.
                    match header.take() {
                        // A header's table is explicit: nothing may define it again.
                        Some(done) => close_section(
                            &mut root,
                            done,
                            Flags::default(),
                            std::mem::take(&mut section),
                        )?,
                        None => root = std::mem::take(&mut section),
                    }
                    let next = self.header()?;
                    section = open_section(&mut root, &next)?;
                    header = Some(next);
                }
                Some(_) => {
                    let (path, value) = self.key_value(0)?;
                    insert(&mut section, path, value)?;
                    self.line_end()?;
                }
            }
        }
        match header {
            Some(done) => close_section(&mut root, done, Flags::default(), section)?,
            None => root = section,
        }
        Some(Node::Table(Flags::default(), root))
    }

    fn header(&mut self) -> Option<Header> {
        let array = self.eat("[[");
        if !array {
            self.eat("[");
        }
        self.whitespace();
        let mut path = self.key()?;
        let key = path.pop()?;
        if !self.eat(if array { "]]" } else { "]" }) {
            return None;
        }
        self.line_end()?;
        Some(Header { path, key, array })
    }

    /// A possibly dotted key and the whitespace after it.
    fn key(&mut self) -> Option<Vec<String>> {
        let mut parts = Vec::new();
        loop {
            parts.push(self.simple_key()?);
            if parts.len() > MAX_DEPTH {
                return None;
            }
            self.whitespace();
            if !self.eat(".") {
                return Some(parts);
            }
            self.whitespace();
        }
    }

    fn simple_key(&mut self) -> Option<String> {
        // A multi-line string is no key: its third quote is left over and fails.
        match self.peek()? {
            b'"' => {
                self.at += 1;
                self.basic_string(false)
            }
            b'\'' => {
                self.at += 1;
                self.literal_string(false)
            }
            _ => {
                let word = self.take_while(is_bare_key);
                (!word.is_empty()).then(|| word.to_string())
            }
        }
    }

    fn key_value(&mut self, depth: usize) -> Option<(Vec<String>, Node)> {
        let path = self.key()?;
        // Between braces the `=` and the value may sit on later lines.
        if depth > 0 {
            self.blank()?;
        }
        if !self.eat("=") {
            return None;
        }
        if depth > 0 {
            self.blank()?;
        }
        self.whitespace();
        let value = self.value(depth)?;
        Some((path, value))
    }

    fn value(&mut self, depth: usize) -> Option<Node> {
        let string = |s| Node::Leaf(Value::String(s));
        match self.peek()? {
            b'"' => {
                let multiline = self.eat("\"\"\"");
                if !multiline {
                    self.at += 1;
                }
                self.basic_string(multiline).map(string)
            }
            b'\'' => {
                let multiline = self.eat("'''");
                if !multiline {
                    self.at += 1;
                }
                self.literal_string(multiline).map(string)
            }
            b'[' if depth < MAX_DEPTH => {
                self.at += 1;
                self.array(depth + 1)
            }
            b'{' if depth < MAX_DEPTH => {
                self.at += 1;
                self.inline_table(depth + 1)
            }
            b'[' | b'{' => None,
            _ => self.scalar().map(Node::Leaf),
        }
    }

    fn array(&mut self, depth: usize) -> Option<Node> {
        let mut items = Vec::new();
        loop {
            self.blank()?;
            if self.eat("]") {
                return Some(Node::Array(items));
            }
            items.push(self.value(depth)?);
            self.blank()?;
            if !self.eat(",") {
                return self.eat("]").then_some(Node::Array(items));
            }
        }
    }

    fn inline_table(&mut self, depth: usize) -> Option<Node> {
        let mut map = Map::new();
        let flags = Flags {
            inline: true,
            ..Flags::default()
        };
        loop {
            self.blank()?;
            if self.eat("}") {
                return Some(Node::Table(flags, map));
            }
            let (path, value) = self.key_value(depth)?;
            insert_inline(&mut map, path, value)?;
            self.blank()?;
            if !self.eat(",") {
                return self.eat("}").then_some(Node::Table(flags, map));
            }
        }
    }

    /// A string after its opening `"` or `"""`.
    fn basic_string(&mut self, multiline: bool) -> Option<String> {
        let mut out = String::new();
        if multiline {
            self.newline();
        }
        loop {
            match self.next_char()? {
                '"' if !multiline => return Some(out),
                '"' => {
                    if self.closing_quotes(b'"', &mut out)? {
                        return Some(out);
                    }
                }
                '\\' => self.escape(multiline, &mut out)?,
                '\n' if multiline => out.push('\n'),
                '\r' if multiline && self.eat("\n") => out.push_str("\r\n"),
                c if is_control(c) => return None,
                c => out.push(c),
            }
        }
    }

    /// A string after its opening `'` or `'''`: no escapes.
    fn literal_string(&mut self, multiline: bool) -> Option<String> {
        let mut out = String::new();
        if multiline {
            self.newline();
        }
        loop {
            match self.next_char()? {
                '\'' if !multiline => return Some(out),
                '\'' => {
                    if self.closing_quotes(b'\'', &mut out)? {
                        return Some(out);
                    }
                }
                '\n' if multiline => out.push('\n'),
                '\r' if multiline && self.eat("\n") => out.push_str("\r\n"),
                c if is_control(c) => return None,
                c => out.push(c),
            }
        }
    }

    /// One quote of a multi-line string was read. Three end it, and up to two
    /// more in front of those belong to the text. `true` when it ended.
    fn closing_quotes(&mut self, quote: u8, out: &mut String) -> Option<bool> {
        let more = self.rest().bytes().take_while(|&b| b == quote).count();
        let count = 1 + more;
        let (content, ends) = match count {
            1 | 2 => (count, false),
            3..=5 => (count - 3, true),
            _ => return None,
        };
        self.at += more;
        out.extend(std::iter::repeat_n(char::from(quote), content));
        Some(ends)
    }

    /// The escape sequence after its backslash.
    fn escape(&mut self, multiline: bool, out: &mut String) -> Option<()> {
        let c = match self.next_char()? {
            'b' => '\u{8}',
            'e' => '\u{1b}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '"' => '"',
            '\\' => '\\',
            'x' => self.hex(2)?,
            'u' => self.hex(4)?,
            'U' => self.hex(8)?,
            // A backslash at a line's end swallows the break and the indent.
            ' ' | '\t' | '\r' | '\n' if multiline => {
                self.at -= 1;
                self.whitespace();
                if !self.newline() {
                    return None;
                }
                loop {
                    self.whitespace();
                    if !self.newline() {
                        return (self.peek() != Some(b'\r')).then_some(());
                    }
                }
            }
            _ => return None,
        };
        out.push(c);
        Some(())
    }

    fn hex(&mut self, digits: usize) -> Option<char> {
        let mut code = 0;
        for _ in 0..digits {
            code = code * 16 + self.next_char()?.to_digit(16)?;
        }
        char::from_u32(code)
    }

    /// An unquoted value: a boolean, a number or a date. It is read as far as it
    /// could belong together, dots and spaces included, then judged whole.
    fn scalar(&mut self) -> Option<Value> {
        let start = self.at;
        let mut end;
        loop {
            self.take_while(|b| b == b'.' || !is_delimiter(b));
            end = self.at;
            self.whitespace();
            // `1979-05-27 07:32:00` is one value; a further word joins too and
            // then fails to be anything.
            match self.peek() {
                Some(b) if self.at > end && (!is_delimiter(b)) && b != b'"' && b != b'\'' => {}
                _ => break,
            }
        }
        self.at = end;
        classify(&self.text[start..end])
    }
}

fn classify(word: &str) -> Option<Value> {
    match word {
        "true" => return Some(Value::Boolean(true)),
        "false" => return Some(Value::Boolean(false)),
        "inf" | "+inf" | "-inf" | "nan" | "+nan" | "-nan" => return Some(Value::Float),
        _ => {}
    }
    let signed = word.starts_with(['+', '-']);
    let body = if signed { &word[1..] } else { word };
    if !body.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = body.strip_prefix(prefix) {
            let digits = without_underscores(digits, radix)?;
            return (!signed && integer_fits(&digits, radix)).then_some(Value::Integer);
        }
    }
    let after = body.trim_start_matches(|c: char| c.is_ascii_digit());
    if after.starts_with(['-', ':']) {
        return (!signed && is_datetime(word)).then_some(Value::Datetime);
    }
    if body.contains(['.', 'e', 'E']) {
        is_float(word, body).then_some(Value::Float)
    } else {
        let digits = without_underscores(body, 10)?;
        if digits.len() > 1 && digits.starts_with('0') {
            return None;
        }
        let number = format!("{}{digits}", if word.starts_with('-') { "-" } else { "" });
        integer_fits(&number, 10).then_some(Value::Integer)
    }
}

/// The digits with their `_` separators removed; each must sit between digits.
fn without_underscores(text: &str, radix: u32) -> Option<String> {
    let ok = !text.is_empty()
        && text
            .split('_')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_digit(radix)));
    ok.then(|| text.replace('_', ""))
}

fn integer_fits(digits: &str, radix: u32) -> bool {
    i128::from_str_radix(digits, radix).is_ok() || u128::from_str_radix(digits, radix).is_ok()
}

fn is_float(word: &str, body: &str) -> bool {
    let (mantissa, exponent) = match body.split_once(['e', 'E']) {
        Some((m, e)) => (m, Some(e.strip_prefix(['+', '-']).unwrap_or(e))),
        None => (body, None),
    };
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (mantissa, None),
    };
    let digits = |part| without_underscores(part, 10);
    digits(whole).is_some_and(|w| w.len() == 1 || !w.starts_with('0'))
        && fraction.is_none_or(|f| digits(f).is_some())
        && exponent.is_none_or(|e| digits(e).is_some())
        && word
            .replace('_', "")
            .parse::<f64>()
            .is_ok_and(f64::is_finite)
}

/// A date, a time, or both with an optional offset (RFC 3339, seconds optional).
fn is_datetime(text: &str) -> bool {
    let mut rest = text.as_bytes();
    datetime(&mut rest).is_some() && rest.is_empty()
}

fn datetime(rest: &mut &[u8]) -> Option<()> {
    if rest.get(2) != Some(&b':') {
        let year = digits(rest, 4)?;
        let month = after(rest, b"-", 2)?;
        let day = after(rest, b"-", 2)?;
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            2 => 28 + u32::from(leap),
            4 | 6 | 9 | 11 => 30,
            1..=12 => 31,
            _ => return None,
        };
        if !(1..=days).contains(&day) {
            return None;
        }
        if rest.is_empty() {
            return Some(());
        }
        one_of(rest, b"Tt ")?;
        time(rest)?;
        if rest.is_empty() || one_of(rest, b"Zz").is_some() {
            return Some(());
        }
        one_of(rest, b"+-")?;
        let hours = digits(rest, 2)?;
        let minutes = after(rest, b":", 2)?;
        (hours <= 23 && minutes <= 59).then_some(())
    } else {
        time(rest)
    }
}

fn time(rest: &mut &[u8]) -> Option<()> {
    let hour = digits(rest, 2)?;
    let minute = after(rest, b":", 2)?;
    let mut second = 0;
    if one_of(rest, b":").is_some() {
        second = digits(rest, 2)?;
        if one_of(rest, b".").is_some() {
            let n = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            if n == 0 {
                return None;
            }
            *rest = &rest[n..];
        }
    }
    (hour <= 23 && minute <= 59 && second <= 60).then_some(())
}

fn one_of(rest: &mut &[u8], set: &[u8]) -> Option<()> {
    let (first, tail) = rest.split_first()?;
    set.contains(first).then(|| *rest = tail)
}

fn after(rest: &mut &[u8], separator: &[u8], width: usize) -> Option<u32> {
    one_of(rest, separator)?;
    digits(rest, width)
}

/// A number written with exactly `width` digits.
fn digits(rest: &mut &[u8], width: usize) -> Option<u32> {
    let n = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    if n != width {
        return None;
    }
    let value = rest[..n]
        .iter()
        .fold(0, |v, b| v * 10 + u32::from(b - b'0'));
    *rest = &rest[n..];
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(table: &Table, key: &str) -> String {
        match &table[key] {
            Value::String(s) => s.clone(),
            other => panic!("{key}: {other:?}"),
        }
    }

    #[test]
    fn reads_every_way_to_write_a_setting() {
        let t = parse(
            "\u{feff}# c\r\na = \"x\\ty\\u00e9\" # c\n'b' = 'C:\\n'\n\"c d\"=\"\"\"\n1 \\\n   2\"\"\"\"\n\
             e = '''\n''f'''''\ng = false\nx.y = 'dotted'\nz = {\n k = 'v',\n}\n[ t . u ]\nv = [1, 'a', [],]\n",
        )
        .unwrap();
        assert_eq!(string(&t, "a"), "x\ty\u{e9}");
        assert_eq!(string(&t, "b"), "C:\\n");
        assert_eq!(string(&t, "c d"), "1 2\"");
        assert_eq!(string(&t, "e"), "''f''");
        assert_eq!(t["g"], Value::Boolean(false));
        let Value::Table(x) = &t["x"] else { panic!() };
        assert_eq!(string(x, "y"), "dotted");
        let Value::Table(z) = &t["z"] else { panic!() };
        assert_eq!(string(z, "k"), "v");
        let Value::Table(t_) = &t["t"] else { panic!() };
        assert!(matches!(t_["u"], Value::Table(_)));
    }

    #[test]
    fn numbers_and_dates() {
        for good in [
            "0",
            "-0",
            "+1_000",
            "0xFF",
            "0o7",
            "0b1",
            "3.14",
            "-1e-9",
            "inf",
            "-nan",
            "1979-05-27",
            "07:32",
            "1979-05-27 07:32:00.5Z",
            "1979-05-27t07:32-07:00",
        ] {
            assert!(parse(&format!("a = {good}")).is_some(), "{good}");
        }
        for bad in [
            "01",
            "1__0",
            "_1",
            "1_",
            "+0x1",
            "0X1",
            ".5",
            "5.",
            "1e999",
            "2021-02-29",
            "24:00",
            "1979-05-27Z",
            "yes",
            "True",
            "1 2",
            "999999999999999999999999999999999999999999",
        ] {
            assert!(parse(&format!("a = {bad}")).is_none(), "{bad}");
        }
    }

    #[test]
    fn redefinitions_are_refused() {
        for bad in [
            "a=1\na=2",
            "[t]\n[t]",
            "a=1\n[a]",
            "a.b=1\n[a]",
            "[a.b]\n[a]\nb.c=1",
            "a={}\n[a.b]",
            "a={}\na.b=1",
            "a=[]\n[[a]]",
            "[[a]]\n[a]",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
        for good in [
            "[a.b]\n[a]",
            "[[a]]\n[a.b]\n[[a]]\n[a.b]",
            "a.b=1\n[a.c]",
            "a={b.c=1,b.d=2}",
        ] {
            assert!(parse(good).is_some(), "{good}");
        }
    }

    #[test]
    fn nesting_is_capped() {
        let nest = |n: usize| format!("a={}{}", "[".repeat(n), "]".repeat(n));
        assert!(parse(&nest(80)).is_some());
        assert!(parse(&nest(81)).is_none());
        assert!(parse(&"a=[".repeat(500_000)).is_none());
        assert!(parse(&format!("a={}", "{a=".repeat(500_000))).is_none());
        assert!(parse(&format!("{}a=1", "a.".repeat(500_000))).is_none());
        assert!(parse(&format!("[{}a]", "a.".repeat(500_000))).is_none());
    }
}
