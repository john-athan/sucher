// The HTML tokenizer. The standard describes it as a per-character state
// machine; here each construct is scanned as one slice, which is the same
// language: comments, doctypes and raw text all end at a fixed pattern.

use std::collections::HashSet;

use super::Attribute;
use super::entities::NAMED;
use super::tree::{Builder, Doctype, Next, Tag, Token};

pub(super) fn run(input: &str) -> Builder {
    let mut t = Tokenizer {
        src: input,
        pos: 0,
        text: String::new(),
        tree: Builder::new(input.len()),
    };
    let mut next = Next::Data;
    while t.pos < t.src.len() {
        next = match next {
            Next::Data => t.data(),
            Next::Raw(name, kind) => t.raw(&name, kind),
            Next::Plaintext => {
                let rest = &t.src[t.pos..];
                t.pos = t.src.len();
                push_replacing_nul(&mut t.text, rest);
                Next::Plaintext
            }
        };
    }
    t.flush();
    t.tree.token(Token::Eof);
    t.tree
}

/// How the content of a text-only element is read.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum RawKind {
    /// `<title>`, `<textarea>`: character references apply.
    Rcdata,
    Rawtext,
    Script,
}

struct Tokenizer<'a> {
    src: &'a str,
    pos: usize,
    /// Characters not yet handed to the tree builder.
    text: String,
    tree: Builder,
}

fn is_space(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | 0x0c | b' ' | b'\r')
}

fn push_replacing_nul(out: &mut String, s: &str) {
    for (i, part) in s.split('\0').enumerate() {
        if i > 0 {
            out.push('\u{fffd}');
        }
        out.push_str(part);
    }
}

/// Whether `rest` starts with `<name` or `</name` (given as `open`) followed by
/// something that ends a tag name.
fn starts_tag(rest: &[u8], open: &str, name: &str) -> bool {
    let n = open.len() + name.len();
    rest.len() > n
        && rest.starts_with(open.as_bytes())
        && rest[open.len()..n].eq_ignore_ascii_case(name.as_bytes())
        && (is_space(rest[n]) || matches!(rest[n], b'/' | b'>'))
}

impl<'a> Tokenizer<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(is_space) {
            self.pos += 1;
        }
    }

    /// Consume up to (not including) the first byte `stop` matches. `stop` only
    /// ever matches ASCII, so the cut is on a char boundary.
    fn take_until(&mut self, stop: impl Fn(u8) -> bool) -> &'a str {
        let rest = self.rest();
        let n = rest.bytes().position(stop).unwrap_or(rest.len());
        self.pos += n;
        &rest[..n]
    }

    /// Consume through the first `>`, or to the end.
    fn through_gt(&mut self) -> (&'a str, bool) {
        let body = self.take_until(|b| b == b'>');
        let closed = self.peek().is_some();
        self.pos += usize::from(closed);
        (body, closed)
    }

    fn flush(&mut self) {
        if !self.text.is_empty() {
            let text = std::mem::take(&mut self.text);
            self.tree.token(Token::text(text));
        }
    }

    fn emit(&mut self, token: Token) -> Next {
        self.flush();
        self.tree.token(token)
    }

    /// The data state, until a token changes how the input is read.
    fn data(&mut self) -> Next {
        while self.pos < self.src.len() {
            let run = self.take_until(|b| matches!(b, b'<' | b'&' | 0));
            self.text.push_str(run);
            match self.peek() {
                Some(b'&') => {
                    self.pos += 1;
                    self.pos += char_ref(self.rest(), false, &mut self.text);
                }
                Some(0) => {
                    self.pos += 1;
                    self.emit(Token::Null);
                }
                Some(_) => {
                    self.pos += 1;
                    let next = self.markup();
                    if !matches!(next, Next::Data) {
                        return next;
                    }
                }
                None => {}
            }
        }
        Next::Data
    }

    /// Everything that can follow a `<` in the data state.
    fn markup(&mut self) -> Next {
        match self.peek() {
            Some(b'!') => {
                self.pos += 1;
                self.declaration()
            }
            Some(b'/') => {
                self.pos += 1;
                match self.peek() {
                    Some(b) if b.is_ascii_alphabetic() => self.tag(true),
                    Some(b'>') => {
                        // Dropped, but it ends the "first newline" rule of `<pre>`.
                        self.pos += 1;
                        self.flush();
                        self.tree.ignore_lf = false;
                        Next::Data
                    }
                    Some(_) => self.bogus_comment(),
                    None => {
                        self.text.push_str("</");
                        Next::Data
                    }
                }
            }
            Some(b) if b.is_ascii_alphabetic() => self.tag(false),
            Some(b'?') => self.bogus_comment(),
            _ => {
                self.text.push('<');
                Next::Data
            }
        }
    }

    fn bogus_comment(&mut self) -> Next {
        self.through_gt();
        self.emit(Token::Comment)
    }

    /// After `<!`: a comment, a doctype or (in SVG/MathML) a CDATA section.
    fn declaration(&mut self) -> Next {
        let rest = self.rest();
        if let Some(body) = rest.strip_prefix("--") {
            // `<!-->` and `<!--->` are complete; else the first `-->` or `--!>`.
            let len = if body.starts_with('>') {
                1
            } else if body.starts_with("->") {
                2
            } else {
                comment_end(body)
            };
            self.pos += 2 + len;
            self.emit(Token::Comment)
        } else if rest
            .as_bytes()
            .get(..7)
            .is_some_and(|k| k.eq_ignore_ascii_case(b"doctype"))
        {
            self.pos += 7;
            let (body, closed) = self.through_gt();
            let doctype = doctype(body, closed);
            self.flush();
            self.tree.doctype(doctype);
            Next::Data
        } else if let Some(body) = rest.strip_prefix("[CDATA[")
            && self.tree.in_foreign_content()
        {
            let (body, len) = match body.find("]]>") {
                Some(end) => (&body[..end], end + 3),
                None => (body, body.len()),
            };
            self.pos += 7 + len;
            for (i, part) in body.split('\0').enumerate() {
                if i > 0 {
                    self.emit(Token::Null);
                }
                self.text.push_str(part);
            }
            Next::Data
        } else {
            self.bogus_comment()
        }
    }

    /// A start or end tag, from the first letter of its name. A tag the input
    /// ends inside of is dropped.
    fn tag(&mut self, end: bool) -> Next {
        let mut name = String::new();
        push_replacing_nul(
            &mut name,
            self.take_until(|b| is_space(b) || matches!(b, b'/' | b'>')),
        );
        name.make_ascii_lowercase();
        let mut tag = Tag {
            end,
            name,
            attrs: Vec::new(),
            self_closing: false,
        };
        // Names seen, once a tag has too many attributes to compare one by one.
        let mut seen: HashSet<String> = HashSet::new();
        loop {
            self.skip_space();
            match self.peek() {
                None => return Next::Data,
                Some(b'>') => {
                    self.pos += 1;
                    break;
                }
                Some(b'/') => {
                    self.pos += 1;
                    if self.peek() == Some(b'>') {
                        self.pos += 1;
                        tag.self_closing = true;
                        break;
                    }
                }
                Some(_) => {
                    let Some(attr) = self.attribute() else {
                        return Next::Data;
                    };
                    // The first of two equal names wins.
                    let duplicate = if tag.attrs.len() < 16 {
                        tag.attrs.iter().any(|a| a.name == attr.name)
                    } else {
                        if seen.is_empty() {
                            seen.extend(tag.attrs.iter().map(|a| a.name.clone()));
                        }
                        !seen.insert(attr.name.clone())
                    };
                    if !duplicate && !end {
                        tag.attrs.push(attr);
                    }
                }
            }
        }
        self.emit(Token::Tag(tag))
    }

    /// One attribute, or None when the input ends in a quoted value.
    fn attribute(&mut self) -> Option<Attribute> {
        // The first character belongs to the name whatever it is, even `=`.
        let start = self.pos;
        self.pos += self.rest().chars().next().map_or(0, char::len_utf8);
        self.take_until(|b| is_space(b) || matches!(b, b'/' | b'>' | b'='));
        let mut name = String::new();
        push_replacing_nul(&mut name, &self.src[start..self.pos]);
        name.make_ascii_lowercase();
        let mut value = String::new();
        self.skip_space();
        if self.peek() == Some(b'=') {
            self.pos += 1;
            self.skip_space();
            match self.peek() {
                Some(quote @ (b'"' | b'\'')) => {
                    self.pos += 1;
                    let raw = self.take_until(|b| b == quote);
                    self.peek()?;
                    self.pos += 1;
                    decode(raw, true, &mut value);
                }
                _ => {
                    let raw = self.take_until(|b| is_space(b) || b == b'>');
                    decode(raw, true, &mut value);
                }
            }
        }
        Some(Attribute { name, value })
    }

    /// The content of a text-only element, up to and including its end tag.
    fn raw(&mut self, name: &str, kind: RawKind) -> Next {
        let rest = self.rest();
        let end = match kind {
            RawKind::Script => script_end(rest.as_bytes()),
            _ => rest
                .match_indices("</")
                .map(|(i, _)| i)
                .find(|&i| starts_tag(&rest.as_bytes()[i..], "</", name)),
        };
        let body = &rest[..end.unwrap_or(rest.len())];
        if kind == RawKind::Rcdata {
            decode(body, false, &mut self.text);
        } else {
            push_replacing_nul(&mut self.text, body);
        }
        self.pos += body.len();
        if end.is_some() {
            self.pos += 2;
            self.tag(true)
        } else {
            Next::Data
        }
    }
}

/// Length of a comment body including its terminator.
fn comment_end(body: &str) -> usize {
    let b = body.as_bytes();
    for (i, _) in body.match_indices('-') {
        if b[i..].starts_with(b"-->") {
            return i + 3;
        }
        if b[i..].starts_with(b"--!>") {
            return i + 4;
        }
    }
    b.len()
}

/// Where a `<script>` body ends. Inside `<!--`, a nested `<script>` hides the
/// next `</script>` (the standard's "double escaped" states).
fn script_end(body: &[u8]) -> Option<usize> {
    #[derive(PartialEq)]
    enum State {
        Plain,
        Escaped,
        Double,
    }
    let mut state = State::Plain;
    let mut dashes = 0;
    let mut i = 0;
    while i < body.len() {
        let rest = &body[i..];
        if rest[0] == b'<' {
            dashes = 0;
            if starts_tag(rest, "</", "script") {
                if state != State::Double {
                    return Some(i);
                }
                state = State::Escaped;
                i += "</script".len();
                continue;
            }
            if state == State::Plain && rest.starts_with(b"<!--") {
                state = State::Escaped;
                dashes = 2;
                i += 4;
                continue;
            }
            if state == State::Escaped && starts_tag(rest, "<", "script") {
                state = State::Double;
                i += "<script".len();
                continue;
            }
        } else if rest[0] == b'-' {
            dashes += 1;
        } else {
            if rest[0] == b'>' && dashes >= 2 {
                state = State::Plain;
            }
            dashes = 0;
        }
        i += 1;
    }
    None
}

/// Append `raw` to `out` with character references resolved and NUL replaced.
fn decode(mut raw: &str, in_attribute: bool, out: &mut String) {
    while let Some(i) = raw.find('&') {
        push_replacing_nul(out, &raw[..i]);
        raw = &raw[i + 1..];
        raw = &raw[char_ref(raw, in_attribute, out)..];
    }
    push_replacing_nul(out, raw);
}

/// Resolve the reference following a `&`; returns how many bytes it used. When
/// there is none, the `&` itself is appended and nothing is used.
fn char_ref(rest: &str, in_attribute: bool, out: &mut String) -> usize {
    let b = rest.as_bytes();
    if b.first() == Some(&b'#') {
        return numeric_ref(b, out);
    }
    let run = b.iter().take_while(|c| c.is_ascii_alphanumeric()).count();
    let find = |name: &str| {
        NAMED
            .binary_search_by(|(n, _)| (*n).cmp(name))
            .ok()
            .map(|i| NAMED[i].1)
    };
    // Longest first: the full name with `;`, then a legacy name (at most six
    // letters) as a prefix of the run.
    if b.get(run) == Some(&b';')
        && let Some(v) = find(&rest[..run + 1])
    {
        out.push_str(v);
        return run + 1;
    }
    for len in (2..=run.min(6)).rev() {
        if let Some(v) = find(&rest[..len]) {
            // For historical reasons `?a=1&copy=2` in a URL stays literal.
            let literal = in_attribute
                && b.get(len)
                    .is_some_and(|c| *c == b'=' || c.is_ascii_alphanumeric());
            if literal {
                break;
            }
            out.push_str(v);
            return len;
        }
    }
    out.push('&');
    0
}

/// What Windows-1252 has where Unicode has C1 controls; 0 keeps the control.
#[rustfmt::skip]
const C1: [u16; 32] = [
    0x20ac, 0, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021,
    0x02c6, 0x2030, 0x0160, 0x2039, 0x0152, 0, 0x017d, 0,
    0, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014,
    0x02dc, 0x2122, 0x0161, 0x203a, 0x0153, 0, 0x017e, 0x0178,
];

fn numeric_ref(b: &[u8], out: &mut String) -> usize {
    let hex = matches!(b.get(1), Some(b'x' | b'X'));
    let (radix, start) = if hex { (16, 2) } else { (10, 1) };
    let mut n: u32 = 0;
    let mut i = start;
    while let Some(d) = b.get(i).and_then(|&c| char::from(c).to_digit(radix)) {
        n = n.saturating_mul(radix).saturating_add(d);
        i += 1;
    }
    if i == start {
        out.push('&');
        return 0;
    }
    if let 0x80..=0x9f = n
        && C1[n as usize - 0x80] != 0
    {
        n = u32::from(C1[n as usize - 0x80]);
    }
    out.push(match char::from_u32(n) {
        Some('\0') | None => '\u{fffd}',
        Some(c) => c,
    });
    i + usize::from(b.get(i) == Some(&b';'))
}

/// The parts of `<!DOCTYPE ...>` that decide quirks mode. `body` is what lies
/// between the keyword and the first `>`.
fn doctype(body: &str, closed: bool) -> Doctype {
    let space = |c: char| c.is_ascii() && is_space(c as u8);
    let mut d = Doctype {
        force_quirks: !closed,
        ..Doctype::default()
    };
    let s = body.trim_start_matches(space);
    if s.is_empty() {
        d.force_quirks = true;
        return d;
    }
    let end = s.find(space).unwrap_or(s.len());
    d.name = s[..end].to_ascii_lowercase();
    let s = s[end..].trim_start_matches(space);
    if s.is_empty() {
        return d;
    }
    let keyword = s.as_bytes().get(..6).map(|k| k.to_ascii_lowercase());
    let public = match keyword.as_deref() {
        Some(b"public") => true,
        Some(b"system") => false,
        _ => {
            // Anything else starts a bogus doctype, which EOF no longer changes.
            d.force_quirks = true;
            return d;
        }
    };
    // A quoted string and what follows it; None when missing or unterminated.
    let quoted = |s: &str| -> Option<(String, usize)> {
        let q = s.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let len = s[1..].find(q)?;
        Some((s[1..1 + len].replace('\0', "\u{fffd}"), len + 2))
    };
    let mut s = s[6..].trim_start_matches(space);
    if public {
        let Some((id, used)) = quoted(s) else {
            d.force_quirks = true;
            return d;
        };
        d.public = Some(id);
        s = s[used..].trim_start_matches(space);
        if s.is_empty() {
            return d;
        }
    }
    if !public || s.starts_with(['"', '\'']) {
        let Some((id, used)) = quoted(s) else {
            d.force_quirks = true;
            return d;
        };
        d.system = Some(id);
        if !s[used..].trim_start_matches(space).is_empty() {
            d.force_quirks = false;
        }
    } else {
        d.force_quirks = true;
    }
    d
}
