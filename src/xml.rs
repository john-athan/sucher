//! A small XML pull parser for the OOXML and EPUB parts sucher reads.
//!
//! It is not a validator: names, text and attribute values come out exactly as
//! written (no entity or line-ending rewriting), an entity reference is its own
//! [`Event::GeneralRef`], and a DOCTYPE is skipped whole, so custom entities are
//! never defined, let alone expanded (no billion laughs). Input is UTF-8 only,
//! with an optional BOM. The first error ends the stream: a reader that returned
//! `Err` returns [`Event::Eof`] from then on.
//!
//! Input is untrusted and the sheet loader streams it without a byte cap, so the
//! two things that could grow without end are bounded here: the size of one
//! token and the depth of open elements.

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{BufRead, ErrorKind};

/// Longest single token (text run, tag, comment). Matches the cap on the parts
/// that are read whole, so it only ever bites a streamed sheet.
const MAX_TOKEN: usize = 32 * 1024 * 1024;
/// Deepest element nesting; real documents stay below a few hundred.
const MAX_DEPTH: usize = 65_536;
/// Bytes held for the names of the open elements (needed to match end tags).
const MAX_OPEN_NAMES: usize = 4 * 1024 * 1024;

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// Malformed, over a limit, not UTF-8, or unreadable. No caller tells these
/// apart: each one keeps what it has parsed so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error;

#[derive(Debug)]
pub enum Event<'a> {
    Start(BytesStart<'a>),
    End(BytesEnd<'a>),
    /// A self-closed element, `<a/>`.
    Empty(BytesStart<'a>),
    Text(BytesText<'a>),
    /// `&name;`, without the `&` and `;`.
    GeneralRef(BytesRef<'a>),
    // Recognised so their content is never mistaken for text or tags; nothing
    // reads what is inside.
    CData,
    Comment,
    Decl,
    PI,
    DocType,
    Eof,
}

/// A qualified element or attribute name, `prefix:local`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QName<'a>(&'a str);

impl AsRef<str> for QName<'_> {
    fn as_ref(&self) -> &str {
        self.0
    }
}

#[derive(Debug)]
pub struct BytesStart<'a> {
    /// Everything between `<` and `>` (or `/>`).
    content: &'a str,
    name_len: usize,
}

impl<'a> BytesStart<'a> {
    fn new(content: &'a str) -> Self {
        let name_len = content.bytes().position(is_space).unwrap_or(content.len());
        Self { content, name_len }
    }

    pub fn name(&self) -> QName<'a> {
        QName(&self.content[..self.name_len])
    }

    /// The name without its namespace prefix.
    pub fn local_name(&self) -> QName<'a> {
        let name = &self.content[..self.name_len];
        QName(name.split_once(':').map_or(name, |(_, local)| local))
    }

    pub fn attributes(&self) -> Attributes<'a> {
        Attributes {
            src: self.content,
            pos: self.name_len,
            skip: false,
            seen: [""; INLINE_KEYS],
            seen_len: 0,
            seen_more: None,
        }
    }
}

#[derive(Debug)]
pub struct BytesEnd<'a>(&'a str);

impl<'a> BytesEnd<'a> {
    pub fn name(&self) -> QName<'a> {
        QName(self.0)
    }
}

#[derive(Debug)]
pub struct BytesText<'a>(&'a str);

impl AsRef<str> for BytesText<'_> {
    fn as_ref(&self) -> &str {
        self.0
    }
}

#[derive(Debug)]
pub struct BytesRef<'a>(&'a str);

impl AsRef<str> for BytesRef<'_> {
    fn as_ref(&self) -> &str {
        self.0
    }
}

#[derive(Debug)]
pub struct Attribute<'a> {
    pub key: QName<'a>,
    /// The raw text between the quotes, references not resolved.
    pub value: Cow<'a, str>,
}

/// A broken attribute. Iteration goes on with the next one where it can.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttrError;

/// Keys compared by a plain scan before a hash set takes over, so that a tag
/// with a huge number of attributes is not quadratic.
const INLINE_KEYS: usize = 8;

pub struct Attributes<'a> {
    src: &'a str,
    pos: usize,
    /// The last attribute was broken: drop the rest of its word first.
    skip: bool,
    seen: [&'a str; INLINE_KEYS],
    seen_len: usize,
    seen_more: Option<HashSet<&'a str>>,
}

impl<'a> Attributes<'a> {
    /// Remembers `key`; false when this element already had it.
    fn first_time(&mut self, key: &'a str) -> bool {
        if self.seen[..self.seen_len].contains(&key) {
            return false;
        }
        if self.seen_len < INLINE_KEYS {
            self.seen[self.seen_len] = key;
            self.seen_len += 1;
            return true;
        }
        self.seen_more.get_or_insert_default().insert(key)
    }

    /// The first position at or after `from` whose byte matches, else the end.
    fn seek(&self, from: usize, pred: impl Fn(u8) -> bool) -> usize {
        let rest = &self.src.as_bytes()[from..];
        from + rest.iter().position(|&b| pred(b)).unwrap_or(rest.len())
    }

    fn broken(&mut self, resume: usize) -> Option<Result<Attribute<'a>, AttrError>> {
        self.pos = resume;
        Some(Err(AttrError))
    }
}

impl<'a> Iterator for Attributes<'a> {
    type Item = Result<Attribute<'a>, AttrError>;

    fn next(&mut self) -> Option<Self::Item> {
        let src = self.src;
        let bytes = src.as_bytes();
        let end = bytes.len();
        if self.skip {
            self.skip = false;
            self.pos = self.seek(self.pos, is_space);
        }
        let start = self.seek(self.pos, |b| !is_space(b));
        if start == end {
            self.pos = end;
            return None;
        }
        // The key has at least one byte, whatever that byte is.
        let key_end = self.seek(start + 1, |b| b == b'=' || is_space(b));
        let eq = self.seek(key_end, |b| !is_space(b));
        if bytes.get(eq) != Some(&b'=') {
            return self.broken(eq);
        }
        let key = &src[start..key_end];
        if !self.first_time(key) {
            self.skip = true;
            return self.broken(eq);
        }
        let open = self.seek(eq + 1, |b| !is_space(b));
        let Some(&quote) = bytes.get(open) else {
            return self.broken(end);
        };
        if quote != b'"' && quote != b'\'' {
            self.skip = true;
            return self.broken(open);
        }
        let close = self.seek(open + 1, |b| b == quote);
        if close == end {
            return self.broken(end);
        }
        self.pos = close + 1;
        Some(Ok(Attribute {
            key: QName(key),
            value: Cow::Borrowed(&src[open + 1..close]),
        }))
    }
}

/// Resolves the five predefined entities and numeric character references in
/// `raw`. Anything else after `&` is an error: there are no custom entities.
pub fn unescape(raw: &str) -> Result<Cow<'_, str>, Error> {
    if !raw.contains('&') {
        return Ok(Cow::Borrowed(raw));
    }
    let mut parts = raw.split('&');
    let mut out = String::from(parts.next().unwrap_or_default());
    for part in parts {
        let (name, rest) = part.split_once(';').ok_or(Error)?;
        out.push(match name {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "apos" => '\'',
            "quot" => '"',
            _ => char_ref(name.strip_prefix('#').ok_or(Error)?)?,
        });
        out.push_str(rest);
    }
    Ok(Cow::Owned(out))
}

/// `65` or `x41` to its character. NUL and non-characters are rejected.
fn char_ref(number: &str) -> Result<char, Error> {
    let (digits, radix) = match number.strip_prefix('x') {
        Some(hex) => (hex, 16),
        None => (number, 10),
    };
    // `from_str_radix` would accept a leading `+`.
    if digits.starts_with('+') {
        return Err(Error);
    }
    match u32::from_str_radix(digits, radix) {
        Ok(0) | Err(_) => Err(Error),
        Ok(code) => char::from_u32(code).ok_or(Error),
    }
}

#[derive(Default)]
pub struct Config {
    trim: bool,
}

impl Config {
    /// Strip XML whitespace from both ends of text and drop what is then empty.
    pub fn trim_text(&mut self, trim: bool) {
        self.trim = trim;
    }
}

#[derive(Clone, Copy)]
enum State {
    Start,
    Text,
    /// At a `&`.
    Ref,
    /// At a `<`.
    Markup,
    Done,
}

/// What the bytes just collected are, before they are borrowed as an event.
enum Token {
    Start,
    End,
    Text,
    Ref,
    Question,
    Bang,
    Eof,
}

pub struct Reader<R> {
    source: R,
    state: State,
    config: Config,
    /// Names of the open elements back to back, and where each one begins.
    open_names: String,
    open_starts: Vec<usize>,
}

impl<'a> Reader<&'a [u8]> {
    #[allow(clippy::should_implement_trait)] // the name the callers know
    pub fn from_str(xml: &'a str) -> Self {
        Self::from_reader(xml.as_bytes())
    }
}

impl<R: BufRead> Reader<R> {
    pub fn from_reader(source: R) -> Self {
        Self {
            source,
            state: State::Start,
            config: Config::default(),
            open_names: String::new(),
            open_starts: Vec::new(),
        }
    }

    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.config
    }

    /// The next event, borrowing `buf`, which the token is appended to (clear it
    /// between calls to keep memory flat).
    pub fn read_event_into<'b>(&mut self, buf: &'b mut Vec<u8>) -> Result<Event<'b>, Error> {
        let from = buf.len();
        let event = match self.read_token(buf) {
            Ok(token) => self.event(token, &buf[from..]),
            Err(e) => Err(e),
        };
        if event.is_err() {
            self.state = State::Done;
        }
        event
    }

    /// Collects the bytes of the next token into `buf`.
    fn read_token(&mut self, buf: &mut Vec<u8>) -> Result<Token, Error> {
        let at = buf.len();
        loop {
            match self.state {
                State::Start => {
                    if self.fill()?.starts_with(BOM) {
                        self.source.consume(BOM.len());
                    }
                    self.state = State::Text;
                }
                State::Text => {
                    if self.config.trim {
                        self.skip_space()?;
                    }
                    let found = self.take_until(buf, at, |_, chunk| find(chunk, *b"<&"))?;
                    self.state = match (found, self.fill()?.first()) {
                        (false, _) => State::Done,
                        (true, Some(b'&')) => State::Ref,
                        (true, _) => State::Markup,
                    };
                    let empty = buf.len() == at;
                    match self.state {
                        State::Done if empty => return Ok(Token::Eof),
                        // Markup or a reference right away: no text in between.
                        State::Markup | State::Ref if empty => {}
                        _ => return Ok(Token::Text),
                    }
                }
                State::Ref => {
                    self.take_byte(buf, b'&');
                    let found = self.take_until(buf, at, |_, chunk| {
                        find(chunk, *b";&<").map(|i| i + usize::from(chunk[i] == b';'))
                    })?;
                    if !found || !buf.ends_with(b";") {
                        return Err(Error);
                    }
                    self.state = State::Text;
                    return Ok(Token::Ref);
                }
                State::Markup => {
                    self.state = State::Text;
                    self.take_byte(buf, b'<');
                    return self.read_markup(buf, at);
                }
                State::Done => return Ok(Token::Eof),
            }
        }
    }

    /// Collects the rest of a token whose `<` is already in `buf`.
    fn read_markup(&mut self, buf: &mut Vec<u8>, at: usize) -> Result<Token, Error> {
        let (token, found) = match self.fill()?.first() {
            None => return Err(Error),
            Some(b'!') => {
                self.take_byte(buf, b'!');
                let found =
                    match self.fill()?.first() {
                        // `<!-- -->`, at least seven bytes so `<!-->` stays open.
                        Some(b'-') => self
                            .take_until(buf, at, |head, chunk| find_close(head, chunk, b"--", 6))?,
                        Some(b'[') => self
                            .take_until(buf, at, |head, chunk| find_close(head, chunk, b"]]", 0))?,
                        Some(b'D' | b'd') => {
                            let mut doctype = Doctype::default();
                            self.take_until(buf, at, |_, chunk| doctype.end(chunk))?
                        }
                        _ => false,
                    };
                (Token::Bang, found)
            }
            Some(b'?') => {
                let found =
                    self.take_until(buf, at, |head, chunk| find_close(head, chunk, b"?", 0))?;
                (Token::Question, found)
            }
            Some(&first) => {
                // A `>` inside a quoted attribute value does not end the tag.
                let mut quote = None;
                let found = self.take_until(buf, at, |_, chunk| {
                    let mut done = 0;
                    loop {
                        let rest = &chunk[done..];
                        let i = match quote {
                            Some(q) => find(rest, [q])?,
                            None => find(rest, *b">\"'")?,
                        };
                        done += i + 1;
                        match (quote, rest[i]) {
                            (None, b'>') => return Some(done),
                            (None, q) => quote = Some(q),
                            (Some(_), _) => quote = None,
                        }
                    }
                })?;
                let token = if first == b'/' {
                    Token::End
                } else {
                    Token::Start
                };
                (token, found)
            }
        };
        if found { Ok(token) } else { Err(Error) }
    }

    /// Turns the collected bytes into the event, keeping the element stack.
    fn event<'b>(&mut self, token: Token, bytes: &'b [u8]) -> Result<Event<'b>, Error> {
        let text = std::str::from_utf8(bytes).map_err(|_| Error)?;
        let len = text.len();
        Ok(match token {
            Token::Eof => Event::Eof,
            Token::Text if self.config.trim => {
                let end = bytes.iter().rposition(|&b| !is_space(b));
                Event::Text(BytesText(&text[..end.map_or(0, |i| i + 1)]))
            }
            Token::Text => Event::Text(BytesText(text)),
            Token::Ref => Event::GeneralRef(BytesRef(&text[1..len - 1])),
            Token::Start => {
                let inner = &text[1..len - 1];
                match inner.strip_suffix('/') {
                    Some(inner) => Event::Empty(BytesStart::new(inner)),
                    None => {
                        let start = BytesStart::new(inner);
                        self.push(start.name().0)?;
                        Event::Start(start)
                    }
                }
            }
            Token::End => {
                // Whitespace before the `>` is allowed.
                let inner = &text[2..len - 1];
                let name = match inner.bytes().rposition(|b| !is_space(b)) {
                    Some(i) => &inner[..=i],
                    None => inner,
                };
                let at = self.open_starts.pop().ok_or(Error)?;
                if &self.open_names[at..] != name {
                    return Err(Error);
                }
                self.open_names.truncate(at);
                Event::End(BytesEnd(name))
            }
            Token::Question => {
                // `<?>` closes on its own opening `?`.
                if len < 4 {
                    return Err(Error);
                }
                let decl = text[2..len - 2]
                    .strip_prefix("xml")
                    .is_some_and(|rest| rest.bytes().next().is_none_or(is_space));
                if decl { Event::Decl } else { Event::PI }
            }
            Token::Bang => {
                if text.starts_with("<!--") {
                    Event::Comment
                } else if text.starts_with("<![CDATA[") {
                    Event::CData
                } else if bytes.len() > 9
                    && bytes[..9].eq_ignore_ascii_case(b"<!DOCTYPE")
                    && !bytes[9..len - 1].iter().all(|&b| is_space(b))
                {
                    Event::DocType
                } else {
                    return Err(Error);
                }
            }
        })
    }

    fn push(&mut self, name: &str) -> Result<(), Error> {
        if self.open_starts.len() >= MAX_DEPTH
            || self.open_names.len() + name.len() > MAX_OPEN_NAMES
        {
            return Err(Error);
        }
        self.open_starts.push(self.open_names.len());
        self.open_names.push_str(name);
        Ok(())
    }

    /// The source's buffered bytes, empty at the end of input.
    fn fill(&mut self) -> Result<&[u8], Error> {
        // Probe first, then borrow: a borrow cannot be returned from inside a
        // retry loop.
        loop {
            match self.source.fill_buf() {
                Ok(_) => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Err(Error),
            }
        }
        self.source.fill_buf().map_err(|_| Error)
    }

    /// Moves the byte just peeked at into `buf`.
    fn take_byte(&mut self, buf: &mut Vec<u8>, byte: u8) {
        buf.push(byte);
        self.source.consume(1);
    }

    /// Appends source bytes to `buf` up to where `end` says to stop. `end` gets
    /// the token so far (it began at `at`) and the next chunk, and returns how much of the
    /// chunk still belongs to the token. False if the input ran out first.
    fn take_until(
        &mut self,
        buf: &mut Vec<u8>,
        at: usize,
        mut end: impl FnMut(&[u8], &[u8]) -> Option<usize>,
    ) -> Result<bool, Error> {
        loop {
            let chunk = self.fill()?;
            if chunk.is_empty() {
                return Ok(false);
            }
            let stop = end(&buf[at..], chunk);
            let take = stop.unwrap_or(chunk.len());
            if buf.len() - at + take > MAX_TOKEN {
                return Err(Error);
            }
            buf.extend_from_slice(&chunk[..take]);
            self.source.consume(take);
            if stop.is_some() {
                return Ok(true);
            }
        }
    }

    fn skip_space(&mut self) -> Result<(), Error> {
        loop {
            let chunk = self.fill()?;
            let n = chunk
                .iter()
                .position(|&b| !is_space(b))
                .unwrap_or(chunk.len());
            if n == 0 {
                return Ok(());
            }
            self.source.consume(n);
        }
    }
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\r' | b'\n' | b'\t')
}

/// The first position of any of `needles`, eight bytes at a time: sheet parts
/// run to hundreds of megabytes and a byte loop shows.
fn find<const N: usize>(haystack: &[u8], needles: [u8; N]) -> Option<usize> {
    const ONES: u64 = u64::from_ne_bytes([1; 8]);
    const HIGH: u64 = ONES << 7;
    let (words, tail) = haystack.as_chunks::<8>();
    for (i, word) in words.iter().enumerate() {
        let word = u64::from_le_bytes(*word);
        let mut hits = 0;
        for n in needles {
            // Sets the high bit of each zero byte; bits above the first one may
            // be false, the lowest is exact.
            let x = word ^ (ONES * u64::from(n));
            hits |= x.wrapping_sub(ONES) & !x & HIGH;
        }
        if hits != 0 {
            return Some(i * 8 + hits.trailing_zeros() as usize / 8);
        }
    }
    let done = haystack.len() - tail.len();
    tail.iter()
        .position(|b| needles.contains(b))
        .map(|i| done + i)
}

/// The end of a token closed by `mark` followed by `>`, where `mark` may have
/// arrived in an earlier chunk (`head`, the token so far). The `>` must sit at
/// least `min` bytes into the token.
fn find_close(head: &[u8], chunk: &[u8], mark: &[u8], min: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(i) = find(&chunk[at..], *b">") {
        let gt = at + i;
        // The byte `back` places before this `>`.
        let before = |back: usize| match gt.checked_sub(back) {
            Some(k) => Some(chunk[k]),
            None => head.len().checked_sub(back - gt).map(|k| head[k]),
        };
        let marked = mark
            .iter()
            .rev()
            .zip(1..)
            .all(|(&b, n)| before(n) == Some(b));
        if marked && head.len() + gt >= min {
            return Some(gt + 1);
        }
        at = gt + 1;
    }
    None
}

/// Where the skip through a `<!DOCTYPE` stands. A `>` only ends it outside
/// quotes and outside the `[...]` internal subset. Nothing is read out of it.
#[derive(Default, Clone, Copy)]
enum Doctype {
    /// Before the internal subset, maybe inside a quoted identifier.
    #[default]
    Head,
    HeadQuoted(u8),
    Subset,
    /// Just after `<` in the subset, with how much of `!--` has matched.
    Open(u8),
    /// In a comment, with the number of `-` just seen (at most 2).
    Comment(u8),
    /// In a processing instruction; true right after a `?`.
    Instruction(bool),
    Declaration,
    DeclarationQuoted(u8),
    /// After the `]`.
    Tail,
}

impl Doctype {
    /// How many bytes of `chunk` belong to the DOCTYPE, once it closes in it.
    fn end(&mut self, chunk: &[u8]) -> Option<usize> {
        use Doctype::*;
        for (i, &b) in chunk.iter().enumerate() {
            *self = match (*self, b) {
                (Head | Tail, b'>') => return Some(i + 1),
                (Head, b'"' | b'\'') => HeadQuoted(b),
                (Head, b'[') => Subset,
                (HeadQuoted(q), _) if b == q => Head,
                (Subset, b']') => Tail,
                (Subset, b'<') => Open(0),
                (Open(0), b'?') => Instruction(false),
                (Open(0), b'!') => Open(1),
                (Open(1), b'-') => Open(2),
                (Open(2), b'-') => Comment(0),
                (Open(_) | Declaration, b'>') => Subset,
                (Open(_) | Declaration, b'"' | b'\'') => DeclarationQuoted(b),
                (Open(_), _) => Declaration,
                (DeclarationQuoted(q), _) if b == q => Declaration,
                (Comment(2), b'>') => Subset,
                (Comment(n), b'-') => Comment((n + 1).min(2)),
                (Comment(_), _) => Comment(0),
                (Instruction(true), b'>') => Subset,
                (Instruction(_), _) => Instruction(b == b'?'),
                (same, _) => same,
            };
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    /// The events of `source` as short strings, `ERR` for the failure.
    fn dump<R: BufRead>(mut reader: Reader<R>, trim: bool) -> Vec<String> {
        reader.config_mut().trim_text(trim);
        let mut buf = Vec::new();
        let mut out = Vec::new();
        let start = |e: &BytesStart| {
            let mut s = e.name().as_ref().to_string();
            for a in e.attributes() {
                match a {
                    Ok(a) => s += &format!(" {}={}", a.key.as_ref(), a.value),
                    Err(AttrError) => s += " !",
                }
            }
            s
        };
        loop {
            buf.clear();
            out.push(match reader.read_event_into(&mut buf) {
                Ok(Event::Eof) => break,
                Ok(Event::Start(e)) => format!("<{}", start(&e)),
                Ok(Event::Empty(e)) => format!("/{}", start(&e)),
                Ok(Event::End(e)) => format!(">{}", e.name().as_ref()),
                Ok(Event::Text(t)) => format!("'{}", t.as_ref()),
                Ok(Event::GeneralRef(r)) => format!("&{}", r.as_ref()),
                Ok(other) => format!("{other:?}"),
                Err(Error) => "ERR".to_string(),
            });
            assert!(out.len() < 1_000_000, "endless stream");
        }
        out
    }

    /// Parsed from a string and byte by byte; both must agree.
    fn events(xml: &str) -> Vec<String> {
        let whole = dump(Reader::from_str(xml), false);
        let slow = BufReader::with_capacity(1, xml.as_bytes());
        // A BOM is only recognised when it arrives in one piece.
        if !xml.starts_with('\u{feff}') {
            assert_eq!(dump(Reader::from_reader(slow), false), whole, "{xml:?}");
        }
        whole
    }

    #[test]
    fn elements_text_and_references() {
        assert_eq!(
            events("\u{feff}<?xml version=\"1.0\"?><a:b x='1' y=\">&amp;\">t &lt;<c/></a:b >"),
            ["Decl", "<a:b x=1 y=>&amp;", "'t ", "&lt", "/c", ">a:b"]
        );
    }

    #[test]
    fn local_name_drops_the_prefix() {
        let start = BytesStart::new("opf:item id=\"a\"");
        assert_eq!(start.local_name().as_ref(), "item");
        assert_eq!(BytesStart::new("item").local_name().as_ref(), "item");
    }

    #[test]
    fn trimming_drops_blank_text() {
        let got = dump(Reader::from_str(" <a> x </a> \n"), true);
        assert_eq!(got, ["<a", "'x", ">a"]);
    }

    #[test]
    fn markup_is_not_text() {
        assert_eq!(
            events("<!-- a > --><![CDATA[<b>]] >]]><?p ?>?><!--->--><a/>"),
            ["Comment", "CData", "PI", "'?>", "Comment", "/a"]
        );
    }

    #[test]
    fn doctype_entities_are_never_defined() {
        let xml = "<!DOCTYPE r SYSTEM \"a>b\" [<!ENTITY a \"]>\"><!-- ] > --><?p ]>?>\
                   <!ENTITY b \"&a;&a;&a;\">]><r>&b;</r>";
        assert_eq!(events(xml), ["DocType", "<r", "&b", ">r"]);
        assert_eq!(unescape("&b;"), Err(Error));
    }

    #[test]
    fn the_first_error_ends_the_stream() {
        for bad in [
            "<a></b>",
            "</a>",
            "<a",
            "<a b='>",
            "<!-->",
            "<![cdata[x]]>",
            "<!DOCTYPE>",
            "<!x>",
            "<?>",
            "<",
            "a & b",
            "&amp",
        ] {
            let got = events(bad);
            assert_eq!(got.last().map(String::as_str), Some("ERR"), "{bad:?}");
        }
        let got = dump(Reader::from_reader(&b"<a>\xff</a>"[..]), false);
        assert_eq!(got, ["<a", "ERR"]);
    }

    #[test]
    fn broken_attributes_do_not_hide_the_rest() {
        assert_eq!(events("<a k=1 b c='2' c='3' d=\"4\"e='5' f='>"), ["ERR"]);
        assert_eq!(
            events("<a k=1 b c='2' c='3' d=\"4\"e='5' f=>"),
            ["<a ! ! c=2 ! d=4 e=5 !"]
        );
    }

    #[test]
    fn many_attributes_are_deduplicated() {
        let mut xml = String::from("<a");
        for i in 0..50_000 {
            xml += &format!(" k{i}=''");
        }
        xml += " k0='' k40000=''/>";
        let got = events_of_one(&xml);
        assert_eq!(got.matches('!').count(), 2);
    }

    fn events_of_one(xml: &str) -> String {
        dump(Reader::from_str(xml), false).concat()
    }

    #[test]
    fn unescape_takes_predefined_and_numeric() {
        assert_eq!(
            unescape("&lt;&gt;&amp;&apos;&quot;&#65;&#x42;;").unwrap(),
            "<>&'\"AB;"
        );
        for bad in ["&", "&nbsp;", "&#0;", "&#+1;", "&#xD800;", "&#X41;", "&;"] {
            assert!(unescape(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn depth_is_bounded() {
        let got = events_of_one(&"<a>".repeat(MAX_DEPTH + 5));
        assert!(got.ends_with("<aERR"));
        let long = format!("<{}>", "n".repeat(MAX_OPEN_NAMES + 1));
        assert_eq!(events_of_one(&long), "ERR");
    }

    #[test]
    fn token_size_is_bounded_on_a_stream() {
        use std::io::Read;
        for head in ["", "<a b='", "<!--", "<!DOCTYPE d [", "&"] {
            let endless = head.as_bytes().chain(std::io::repeat(b'x'));
            let got = dump(Reader::from_reader(BufReader::new(endless)), false);
            assert_eq!(got, ["ERR"], "{head:?}");
        }
    }

    #[test]
    fn damaged_input_always_terminates() {
        let good = "\u{feff}<?xml version='1.0'?><!DOCTYPE r [<!ENTITY a 'b'><!--c-->]>\
                    <r xmlns:x=\"u\"><x:c r=\"A1\" t='s'><v>1 &amp; 2</v></x:c>\
                    <![CDATA[<]]><!-- d --><?p q?><e/></r>";
        let bytes = good.as_bytes();
        // xorshift, seeded so a failure repeats.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for round in 0..20_000 {
            let mut bad = bytes.to_vec();
            if round < bytes.len() {
                bad.truncate(round);
            } else {
                for _ in 0..=below(4) {
                    let at = below(bad.len());
                    bad[at] ^= 1 << below(8);
                }
            }
            let chunked = BufReader::with_capacity(1 + below(9), &bad[..]);
            let got = dump(Reader::from_reader(chunked), round % 2 == 0);
            assert!(got.len() <= bad.len() + 1);
        }
    }

    #[test]
    fn find_agrees_with_a_byte_loop() {
        let data: Vec<u8> = (0..200u32).map(|i| (i * 37 % 7) as u8 + b'<').collect();
        for from in 0..data.len() {
            for needle in b'<'..b'<' + 8 {
                let want = data[from..].iter().position(|&b| b == needle || b == 0);
                assert_eq!(find(&data[from..], [needle, 0]), want);
            }
        }
    }
}
