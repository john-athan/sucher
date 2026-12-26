//! Header field grammars: RFC 2047 encoded words, unstructured text,
//! Content-Type with RFC 2231 parameters, and address lists. They accept the
//! same broken input the same way as the parser this replaces, which is why
//! they are character state machines and not a strict grammar.

use super::charset::Charset;
use super::transfer::{b_word, q_word};

fn lossy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

fn is_fws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

fn trim_fws(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|&b| !is_fws(b))
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|&b| !is_fws(b))
        .map_or(start, |e| e + 1);
    &bytes[start..end]
}

// ------------------------------------------------------------- RFC 2047

/// An encoded word is never longer than this; it also bounds the search for
/// its end.
const MAX_WORD: usize = 998;

struct Word<'a> {
    charset: &'a [u8],
    base64: bool,
    payload: &'a [u8],
}

impl Word<'_> {
    fn decode(&self) -> Option<Vec<u8>> {
        if self.base64 {
            b_word(self.payload)
        } else {
            q_word(self.payload)
        }
    }

    fn charset(&self) -> Charset {
        Charset::from_label(&lossy(self.charset))
    }
}

/// `=?charset[*lang]?B|Q?payload?=` at the start of `input`, and its length.
fn encoded_word(input: &[u8]) -> Option<(Word<'_>, usize)> {
    let rest = input.strip_prefix(b"=?")?;
    let mark = rest.iter().take(MAX_WORD).position(|&b| b == b'?')?;
    let (charset, rest) = rest.split_at(mark);
    if charset.iter().any(|&b| b <= b' ' || b >= 0x7F) {
        return None;
    }
    let charset = charset.split(|&b| b == b'*').next().unwrap_or_default();
    if charset.is_empty() {
        return None;
    }
    let (base64, payload) = match rest {
        [b'?', b'b' | b'B', b'?', payload @ ..] => (true, payload),
        [b'?', b'q' | b'Q', b'?', payload @ ..] => (false, payload),
        _ => return None,
    };
    let window = &payload[..payload.len().min(MAX_WORD + 1)];
    let end = window.windows(2).position(|w| w == b"?=")?;
    let word = Word {
        charset,
        base64,
        payload: &payload[..end],
    };
    Some((word, input.len() - payload.len() + end + 2))
}

/// A `Subject`-like value: folds become one space, encoded words are decoded,
/// and the space between two of them disappears.
pub(super) fn text(value: &[u8]) -> String {
    let value = trim_fws(value);
    let encoded = value.windows(2).any(|w| w == b"=?");
    if !encoded && let Ok(value) = std::str::from_utf8(value) {
        return unfold(value);
    }
    let mut out = String::with_capacity(value.len());
    // Bytes of adjacent words in one charset, decoded together so that a
    // character split between two words survives.
    let mut pending: Vec<u8> = Vec::new();
    let mut charset: Option<&[u8]> = None;
    let mut after_word = false;
    let mut rest = value;
    let flush = |charset: &mut Option<&[u8]>, pending: &mut Vec<u8>, out: &mut String| {
        if let Some(label) = charset.take() {
            Charset::from_label(&lossy(label)).decode_into(pending, out);
            pending.clear();
        }
    };
    let push_space = |space: &[u8], out: &mut String| {
        if space.iter().any(|&b| b == b'\n' || b == b'\r') {
            out.push(' ');
        } else {
            out.push_str(&lossy(space));
        }
    };
    // Space after a word, held back until it is known whether a word follows.
    let mut held: Option<&[u8]> = None;
    while let Some(&byte) = rest.first() {
        if is_fws(byte) {
            let len = rest.iter().take_while(|&&b| is_fws(b)).count();
            let (space, after) = rest.split_at(len);
            rest = after;
            if after_word && encoded_word(after).is_some() {
                held = Some(space);
            } else {
                flush(&mut charset, &mut pending, &mut out);
                push_space(space, &mut out);
                after_word = false;
            }
            continue;
        }
        if byte == b'=' {
            let held = held.take();
            if let Some((word, len)) = encoded_word(rest) {
                if !charset.is_some_and(|c| c.eq_ignore_ascii_case(word.charset)) {
                    flush(&mut charset, &mut pending, &mut out);
                }
                if let Some(bytes) = word.decode() {
                    pending.extend_from_slice(&bytes);
                    charset = Some(word.charset);
                    after_word = true;
                    rest = &rest[len..];
                    continue;
                }
            }
            if let Some(space) = held {
                flush(&mut charset, &mut pending, &mut out);
                push_space(space, &mut out);
            }
        }
        flush(&mut charset, &mut pending, &mut out);
        after_word = false;
        let end = rest[1..]
            .iter()
            .position(|&b| matches!(b, b'=' | b'\r' | b'\n'))
            .map_or(rest.len(), |i| i + 1);
        let mut len = end;
        if matches!(rest.get(end), Some(b'\r' | b'\n')) {
            len -= rest[..end].iter().rev().take_while(|&&b| is_fws(b)).count();
        }
        out.push_str(&lossy(&rest[..len]));
        rest = &rest[len..];
    }
    flush(&mut charset, &mut pending, &mut out);
    out
}

fn unfold(mut rest: &str) -> String {
    let mut out = String::with_capacity(rest.len());
    while let Some(at) = rest.find(['\n', '\r']) {
        out.push_str(rest[..at].trim_end_matches([' ', '\t']));
        out.push(' ');
        rest = rest[at..].trim_start_matches([' ', '\t', '\r', '\n']);
    }
    out.push_str(rest);
    out
}

// --------------------------------------------- Content-Type / -Disposition

/// A parsed `Content-Type` or `Content-Disposition`; names, type and subtype
/// are lowercase.
pub(super) struct ContentType {
    pub(super) ctype: String,
    pub(super) subtype: Option<String>,
    params: Vec<(String, String)>,
}

impl ContentType {
    pub(super) fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Type,
    SubType,
    Name,
    Value,
    Quoted,
    Comment,
}

/// Ordering of the RFC 2231 pieces of one parameter name.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    Param,
    Language,
    First,
    Continued,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Charset,
    Plain,
    Encoded,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Section {
    name: String,
    class: Class,
    index: u32,
    kind: Kind,
    value: String,
}

/// A message cannot make a header carry more parameters than this.
const MAX_PARAMS: u32 = 1000;

struct TypeParser<'a> {
    src: &'a [u8],
    state: State,
    outer: State,
    depth: usize,
    ctype: Option<String>,
    subtype: Option<String>,
    name: Option<String>,
    charset: Option<String>,
    position: u32,
    params: Vec<(String, String)>,
    sections: Vec<Section>,
    budget: u32,
    continued: bool,
    token: Option<(usize, usize)>,
    values: String,
    has_values: bool,
    continuation: bool,
    encoded: bool,
    escaped: bool,
    strip_breaks: bool,
    token_start: bool,
    apostrophes: u8,
}

/// `%XX` decoding; an escape cut off at the very end is dropped. False (and
/// `out` unchanged) for any other broken escape.
fn percent(input: &[u8], out: &mut Vec<u8>) -> bool {
    let start = out.len();
    let hex = |b: u8| char::from(b).to_digit(16);
    let mut at = 0;
    while let Some(&byte) = input.get(at) {
        if byte != b'%' {
            out.push(byte);
            at += 1;
            continue;
        }
        match input[at + 1..] {
            [h, l, ..] if hex(h).is_some() && hex(l).is_some() => {
                out.push((hex(h).unwrap_or(0) * 16 + hex(l).unwrap_or(0)) as u8);
                at += 3;
            }
            [] => break,
            [h] if hex(h).is_some() => break,
            _ => {
                out.truncate(start);
                return false;
            }
        }
    }
    true
}

pub(super) fn content_type(src: &[u8]) -> Option<ContentType> {
    let mut p = TypeParser {
        src,
        state: State::Type,
        outer: State::Type,
        depth: 0,
        ctype: None,
        subtype: None,
        name: None,
        charset: None,
        position: 0,
        params: Vec::new(),
        sections: Vec::new(),
        budget: MAX_PARAMS,
        continued: false,
        token: None,
        values: String::new(),
        has_values: false,
        continuation: false,
        encoded: false,
        escaped: false,
        strip_breaks: false,
        token_start: true,
        apostrophes: 0,
    };
    p.run();
    if p.continued {
        p.assemble();
    }
    Some(ContentType {
        ctype: p.ctype?,
        subtype: p.subtype,
        params: p.params,
    })
}

impl TypeParser<'_> {
    fn run(&mut self) {
        let src = self.src;
        let mut pos = 0;
        while let Some(&ch) = src.get(pos) {
            let index = pos;
            pos += 1;
            match ch {
                b' ' | b'\t' => {
                    self.token_start = true;
                    if self.state == State::Quoted {
                        self.extend(index);
                    }
                    continue;
                }
                b'\n' => {
                    let folded = matches!(src.get(pos), Some(b' ' | b'\t'));
                    match self.state {
                        State::Type | State::Name | State::SubType => {
                            self.add_attribute();
                        }
                        State::Value => {
                            if folded && self.is_value_start() {
                                pos += 1;
                                self.token_start = true;
                                continue;
                            }
                            self.add_value();
                        }
                        State::Quoted => {
                            if folded {
                                pos += 1;
                                self.strip_breaks = true;
                                continue;
                            }
                            self.add_value();
                        }
                        State::Comment => {}
                    }
                    if !folded {
                        return;
                    }
                    if self.state != State::Type {
                        self.state = State::Name;
                        pos += 1;
                        self.token_start = true;
                    }
                    continue;
                }
                b'/' if self.state == State::Type => {
                    self.add_attribute();
                    self.state = State::SubType;
                    continue;
                }
                b';' => match self.state {
                    State::Type | State::SubType | State::Name => {
                        self.add_attribute();
                        self.state = State::Name;
                        continue;
                    }
                    State::Value => {
                        if self.escaped {
                            self.escaped = false;
                        } else {
                            self.add_value();
                            self.state = State::Name;
                        }
                        continue;
                    }
                    _ => {}
                },
                b'*' if self.state == State::Name => {
                    if !self.continuation {
                        self.continuation = self.add_attribute();
                    } else if !self.encoded {
                        self.add_position();
                        self.encoded = true;
                    } else {
                        self.reset();
                    }
                    continue;
                }
                b'=' => match self.state {
                    State::Name => {
                        if !self.continuation {
                            if !self.add_attribute() {
                                continue;
                            }
                        } else if !self.encoded {
                            self.encoded = !self.add_position();
                        } else {
                            self.reset();
                        }
                        self.state = State::Value;
                        self.apostrophes = 0;
                        continue;
                    }
                    State::Value | State::Quoted
                        if self.token_start && src.get(pos) == Some(&b'?') =>
                    {
                        if let Some(len) = self.word(index) {
                            pos = index + len;
                            continue;
                        }
                    }
                    _ => {}
                },
                b'"' => match self.state {
                    State::Value if self.is_value_start() => {
                        self.token_start = true;
                        self.state = State::Quoted;
                        continue;
                    }
                    State::Quoted => {
                        if !self.escaped {
                            self.add_value();
                            self.state = State::Name;
                            continue;
                        }
                        self.escaped = false;
                    }
                    State::Value => {}
                    _ => continue,
                },
                b'\\' => match self.state {
                    State::Quoted | State::Value => {
                        if !self.escaped {
                            self.add_partial(Some(index));
                            self.escaped = true;
                            continue;
                        }
                        self.escaped = false;
                    }
                    State::Comment => self.escaped = !self.escaped,
                    _ => continue,
                },
                b'\''
                    if self.encoded
                        && !self.escaped
                        && self.apostrophes < 2
                        && matches!(self.state, State::Value | State::Quoted) =>
                {
                    self.add_charset_or_language();
                    continue;
                }
                b'(' if self.state != State::Quoted => {
                    if self.escaped {
                        self.escaped = false;
                    } else {
                        match self.state {
                            State::Type | State::Name | State::SubType => {
                                self.add_attribute();
                            }
                            State::Value => self.add_value(),
                            _ => {}
                        }
                        if self.state == State::Comment {
                            self.depth += 1;
                        } else {
                            self.outer = self.state;
                            self.depth = 1;
                            self.state = State::Comment;
                        }
                    }
                    continue;
                }
                b')' if self.state == State::Comment => {
                    if self.escaped {
                        self.escaped = false;
                    } else {
                        self.depth -= 1;
                        if self.depth == 0 {
                            self.state = self.outer;
                        }
                        self.reset();
                    }
                    continue;
                }
                b'\r' => continue,
                _ => {}
            }
            self.escaped = false;
            self.token_start = false;
            self.extend(index);
        }
        match self.state {
            State::Type | State::Name | State::SubType => {
                self.add_attribute();
            }
            State::Value | State::Quoted => self.add_value(),
            State::Comment => {}
        }
    }

    fn reset(&mut self) {
        self.token = None;
        self.token_start = true;
    }

    fn is_value_start(&self) -> bool {
        self.token.is_none() && !self.has_values
    }

    fn extend(&mut self, index: usize) {
        let start = self.token.map_or(index, |(start, _)| start);
        self.token = Some((start, index + 1));
    }

    fn add_attribute(&mut self) -> bool {
        let Some((start, end)) = self.token else {
            return false;
        };
        let mut word = lossy(&self.src[start..end]).into_owned();
        word.make_ascii_lowercase();
        match self.state {
            State::Name => self.name = Some(word),
            State::Type => self.ctype = Some(word),
            State::SubType => self.subtype = Some(word),
            _ => {}
        }
        self.reset();
        true
    }

    fn add_position(&mut self) -> bool {
        let Some((start, end)) = self.token else {
            return false;
        };
        self.position = lossy(&self.src[start..end]).parse().unwrap_or(0);
        self.reset();
        true
    }

    fn take_budget(&mut self) -> bool {
        let left = self.budget > 0;
        self.budget = self.budget.saturating_sub(1);
        left
    }

    /// The two apostrophes of `charset'language'value`.
    fn add_charset_or_language(&mut self) {
        self.apostrophes += 1;
        let Some((start, end)) = self.token else {
            return;
        };
        let word = lossy(&self.src[start..end]).into_owned();
        if self.charset.is_none() {
            self.charset = Some(word);
        } else if self.take_budget() {
            let name = format!("{}-language", self.name.as_deref().unwrap_or("unknown"));
            let index = self.params.len() as u32;
            self.params.push((name.clone(), word));
            self.sections.push(Section {
                name,
                class: Class::Language,
                index,
                kind: Kind::Plain,
                value: String::new(),
            });
            self.continued = true;
        }
        self.reset();
    }

    fn add_partial(&mut self, backslash: Option<usize>) {
        let Some((start, mut end)) = self.token else {
            return;
        };
        let quoted = self.state == State::Quoted;
        if quoted && let Some(backslash) = backslash {
            end = backslash;
        }
        self.values.push_str(&lossy(&self.src[start..end]));
        if !quoted {
            self.values.push(' ');
        }
        self.has_values = true;
        self.reset();
    }

    /// An encoded word inside a value; its length when it decodes.
    fn word(&mut self, at: usize) -> Option<usize> {
        let src = self.src;
        let (word, len) = encoded_word(&src[at..])?;
        let bytes = word.decode()?;
        self.add_partial(None);
        word.charset().decode_into(&bytes, &mut self.values);
        self.has_values = true;
        Some(len)
    }

    fn add_value(&mut self) {
        if self.name.is_none() || self.is_value_start() {
            return;
        }
        let Some(name) = self.name.take() else {
            return;
        };
        let mut value = std::mem::take(&mut self.values);
        if let Some((start, end)) = self.token {
            let token = &self.src[start..end];
            if std::mem::take(&mut self.strip_breaks) {
                let kept: Vec<u8> = token
                    .iter()
                    .copied()
                    .filter(|&b| b != b'\r' && b != b'\n')
                    .collect();
                value.push_str(&lossy(&kept));
            } else {
                value.push_str(&lossy(token));
            }
        }
        self.has_values = false;
        if !self.continuation {
            if self.take_budget() {
                self.params.push((name, value));
            }
        } else {
            let encoded = std::mem::take(&mut self.encoded);
            let charset = self.charset.take().filter(|_| encoded);
            let position = std::mem::take(&mut self.position);
            self.continuation = false;
            if self.take_budget() {
                let (class, index) = if position > 0 {
                    self.continued = true;
                    (Class::Continued, position.min((1 << 28) - 1))
                } else {
                    let index = self.params.len() as u32;
                    let decoded = match encoded {
                        true => decode_extended(&value, charset.as_deref()),
                        false => value.clone(),
                    };
                    self.params.push((name.clone(), decoded));
                    (Class::First, index)
                };
                if let Some(charset) = charset {
                    self.sections.push(Section {
                        name: name.clone(),
                        class,
                        index,
                        kind: Kind::Charset,
                        value: charset,
                    });
                }
                let kind = if encoded { Kind::Encoded } else { Kind::Plain };
                self.sections.push(Section {
                    name,
                    class,
                    index,
                    kind,
                    value,
                });
            }
        }
        self.reset();
    }

    /// Joins `name*0`, `name*1`, ... and drops the language entries that do
    /// not belong to the first value.
    fn assemble(&mut self) {
        let mut sections = std::mem::take(&mut self.sections);
        sections.extend(
            self.params
                .iter()
                .zip(0..)
                .map(|((name, _), index)| Section {
                    name: name.clone(),
                    class: Class::Param,
                    index,
                    kind: Kind::Plain,
                    value: String::new(),
                }),
        );
        sections.sort_unstable();
        let mut removed = vec![false; self.params.len()];
        for run in sections.chunk_by(|a, b| a.name == b.name) {
            let first = run
                .first()
                .filter(|s| s.class == Class::Param)
                .map(|s| s.index);
            for s in run {
                if s.class == Class::Language
                    && Some(s.index) != first
                    && let Some(gone) = removed.get_mut(s.index as usize)
                {
                    *gone = true;
                }
            }
            let Some(split) = run.iter().position(|s| s.class == Class::Continued) else {
                continue;
            };
            let (head, tail) = run.split_at(split);
            let leading = head
                .iter()
                .filter(|s| s.class == Class::First && Some(s.index) == first);
            let mut joined = String::new();
            if let Some(index) = first
                && leading.clone().next().is_none()
                && let Some((_, base)) = self.params.get(index as usize)
            {
                joined.push_str(base);
            }
            let parts = leading.chain(tail);
            let charset = parts
                .clone()
                .find(|s| s.kind == Kind::Charset)
                .map(|s| s.value.as_str());
            let charset = Charset::from_label(charset.unwrap_or(""));
            let mut bytes = Vec::new();
            let flush = |bytes: &mut Vec<u8>, joined: &mut String| {
                if !bytes.is_empty() {
                    charset.decode_into(bytes, joined);
                    bytes.clear();
                }
            };
            for s in parts {
                match s.kind {
                    Kind::Charset => {}
                    Kind::Encoded if percent(s.value.as_bytes(), &mut bytes) => {}
                    Kind::Encoded | Kind::Plain => {
                        flush(&mut bytes, &mut joined);
                        joined.push_str(&s.value);
                    }
                }
            }
            flush(&mut bytes, &mut joined);
            match first.and_then(|i| self.params.get_mut(i as usize)) {
                Some(param) => param.1 = joined,
                None => {
                    if let Some(s) = run.first() {
                        self.params.push((s.name.clone(), joined));
                    }
                }
            }
        }
        let mut gone = removed.into_iter();
        self.params.retain(|_| !gone.next().unwrap_or(false));
    }
}

fn decode_extended(value: &str, charset: Option<&str>) -> String {
    let mut bytes = Vec::new();
    if !percent(value.as_bytes(), &mut bytes) {
        return value.to_string();
    }
    let mut out = String::new();
    Charset::from_label(charset.unwrap_or("")).decode_into(&bytes, &mut out);
    out
}

// ------------------------------------------------------------- addresses

/// One mailbox of an address header. Group names are not kept: the members
/// of a group are listed like any other mailbox.
#[derive(Debug, PartialEq)]
pub struct Mailbox {
    pub name: Option<String>,
    pub address: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum At {
    Name,
    Address,
    Quote,
    Comment,
}

/// One of the three things a mailbox is assembled from.
#[derive(Default)]
struct Acc {
    text: String,
    count: usize,
}

impl Acc {
    fn push(&mut self, space: bool, text: &str) {
        if space {
            self.text.push(' ');
        }
        self.text.push_str(text);
        self.count += 1;
    }

    fn get(&self) -> Option<String> {
        (self.count > 0).then(|| self.text.clone())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum List {
    Name,
    Mail,
    Comment,
}

/// What the last address token allows to follow.
#[derive(Clone, Copy, PartialEq)]
enum MailTail {
    Closed,
    Atom,
    Separator,
}

struct Pending<'a> {
    list: List,
    space: bool,
    charset: &'a [u8],
    bytes: Vec<u8>,
}

struct AddressParser<'a> {
    src: &'a [u8],
    state: At,
    outer: At,
    depth: usize,
    token: Option<(usize, usize)>,
    email: bool,
    mail_tail: MailTail,
    control_at: Option<usize>,
    mail_invalid: bool,
    token_start: bool,
    escaped: bool,
    address_quoted: bool,
    glued: bool,
    last_encoded: bool,
    name: Acc,
    mail: Acc,
    comment: Acc,
    pending: Option<Pending<'a>>,
    out: Vec<Mailbox>,
}

pub(super) fn addresses(src: &[u8]) -> Vec<Mailbox> {
    let mut p = AddressParser {
        src,
        state: At::Name,
        outer: At::Name,
        depth: 0,
        token: None,
        email: false,
        mail_tail: MailTail::Closed,
        control_at: None,
        mail_invalid: false,
        token_start: true,
        escaped: false,
        address_quoted: false,
        glued: false,
        last_encoded: true,
        name: Acc::default(),
        mail: Acc::default(),
        comment: Acc::default(),
        pending: None,
        out: Vec::new(),
    };
    p.run();
    p.add_token();
    p.add_address();
    p.out
}

impl<'a> AddressParser<'a> {
    fn run(&mut self) {
        let src = self.src;
        let mut pos = 0;
        while let Some(&byte) = src.get(pos) {
            let after = &src[pos + 1..];
            // Which bytes mean something depends on where we are.
            let special = match byte {
                ..=0x20 | 0x7F | b'=' | b'\\' => true,
                b'"' => self.state != At::Comment,
                b'(' => self.state != At::Quote,
                b',' | b'<' | b'@' | b':' | b';' => self.state == At::Name,
                b'>' => self.state == At::Address,
                b')' => self.state == At::Comment,
                _ => false,
            };
            if !special {
                self.extend(pos, pos + 1);
                pos += 1;
                continue;
            }
            match byte {
                b'\n' => {
                    self.add_token();
                    if !matches!(after.first(), Some(b' ' | b'\t')) {
                        return;
                    }
                    if self.state == At::Quote {
                        pos += 1;
                    } else {
                        self.token_start = true;
                        pos += 2;
                    }
                }
                b' ' | b'\t' => {
                    self.token_start = true;
                    self.glued &= !self.escaped;
                    self.escaped = false;
                    if self.state == At::Quote {
                        let first = self.token.map_or(pos, |(first, _)| first);
                        self.token = Some((first, pos + 1));
                    }
                    pos += 1;
                }
                b'\r' => {
                    if self.token.is_some()
                        && self.control_at.is_none()
                        && after.first() != Some(&b'\n')
                    {
                        self.control_at = Some(pos);
                    }
                    pos += 1;
                }
                b'\\' if !self.escaped && self.address_quoted && self.state == At::Address => {
                    self.extend(pos, pos + 1);
                    self.escaped = true;
                    pos += 1;
                }
                b'\\' if !self.escaped => {
                    let glued = !self.token_start;
                    if let Some((first, _)) = self.token {
                        if self.state == At::Quote {
                            self.token = Some((first, pos));
                        }
                        self.add_token();
                    }
                    self.escaped = true;
                    self.glued = glued;
                    pos += 1;
                }
                b'=' if self.token_start && !self.escaped && after.first() == Some(&b'?') => {
                    match self.word(pos) {
                        Some(len) => pos += len,
                        None => {
                            self.extend(pos, pos + 1);
                            pos += 1;
                        }
                    }
                }
                b',' => {
                    self.add_token();
                    self.add_address();
                    pos += 1;
                }
                b'<' => {
                    self.email = false;
                    self.add_token();
                    self.state = At::Address;
                    pos += 1;
                }
                b'>' => {
                    self.address_quoted = false;
                    self.add_token();
                    self.state = At::Name;
                    self.mail_tail = MailTail::Closed;
                    pos += 1;
                }
                b'"' if !self.escaped && self.state == At::Name => {
                    match self.quoted_local_part(pos) {
                        Some(end) => {
                            let control = |&b: &u8| (b < 0x20 && b != b'\t') || b == 0x7F;
                            if self.control_at.is_none() && src[pos..end].iter().any(control) {
                                self.control_at = Some(pos);
                            }
                            self.extend(pos, end);
                            pos = end;
                        }
                        None => {
                            self.state = At::Quote;
                            self.add_token();
                            pos += 1;
                        }
                    }
                }
                b'"' if !self.escaped && self.state == At::Address => {
                    self.address_quoted = !self.address_quoted;
                    self.extend(pos, pos + 1);
                    pos += 1;
                }
                b'"' if !self.escaped => {
                    self.add_token();
                    self.state = At::Name;
                    pos += 1;
                }
                b'@' => {
                    self.email = true;
                    self.extend(pos, pos + 1);
                    pos += 1;
                }
                b'(' if !self.escaped && self.state == At::Comment => {
                    self.depth += 1;
                    self.extend(pos, pos + 1);
                    pos += 1;
                }
                b'(' if !self.escaped => {
                    self.add_token();
                    self.outer = self.state;
                    self.state = At::Comment;
                    self.depth = 1;
                    self.last_encoded = false;
                    pos += 1;
                }
                b')' if !self.escaped && self.depth > 1 => {
                    self.depth -= 1;
                    self.extend(pos, pos + 1);
                    pos += 1;
                }
                b')' if !self.escaped => {
                    self.add_token();
                    self.depth = 0;
                    self.state = self.outer;
                    self.last_encoded = false;
                    pos += 1;
                }
                b':' if !self.escaped => {
                    // A group starts: what stood before was its name.
                    self.add_token();
                    self.flush_word();
                    self.reset_lists();
                    pos += 1;
                }
                b';' => {
                    self.add_token();
                    self.add_address();
                    pos += 1;
                }
                _ => {
                    let control = (byte < 0x20 && byte != b'\t') || byte == 0x7F;
                    if control && self.control_at.is_none() {
                        self.control_at = Some(pos);
                    }
                    self.extend(pos, pos + 1);
                    pos += 1;
                }
            }
        }
    }

    /// The end of `"..."` when it is the local part of an address.
    fn quoted_local_part(&self, open: usize) -> Option<usize> {
        let mut at = open + 1;
        loop {
            match *self.src.get(at..)? {
                [b'"', b'@', ..] => return Some(at + 1),
                [b'\\', escaped, ..] if escaped != b'\n' => at += 2,
                [b'"' | b'\\' | b'\n', ..] | [] => return None,
                _ => at += 1,
            }
        }
    }

    fn extend(&mut self, start: usize, end: usize) {
        self.escaped = false;
        self.token_start = false;
        self.token = Some((self.token.map_or(start, |(first, _)| first), end));
    }

    fn acc(&mut self, list: List) -> &mut Acc {
        match list {
            List::Name => &mut self.name,
            List::Mail => &mut self.mail,
            List::Comment => &mut self.comment,
        }
    }

    fn add_token(&mut self) {
        let Some((start, end)) = self.token.take() else {
            return;
        };
        let control = self.control_at.take().is_some_and(|at| at < end);
        let continues_mail = match self.mail_tail {
            MailTail::Closed => false,
            MailTail::Atom => self.src.get(start) == Some(&b'.'),
            MailTail::Separator => true,
        };
        let (list, separated) = match self.state {
            At::Name if !self.email && !continues_mail => (List::Name, true),
            At::Name | At::Address => (List::Mail, false),
            At::Quote => (List::Name, false),
            At::Comment => (List::Comment, true),
        };
        self.flush_word();
        let space = separated && !std::mem::take(&mut self.glued) && self.acc(list).count > 0;
        self.mail_invalid |= control && list == List::Mail;
        let src = self.src;
        if self.state != At::Comment {
            self.mail_tail = match list {
                List::Mail if matches!(src.get(end.wrapping_sub(1)), Some(b'@' | b'.')) => {
                    MailTail::Separator
                }
                List::Mail => MailTail::Atom,
                List::Name | List::Comment => MailTail::Closed,
            };
        }
        self.acc(list).push(space, &lossy(&src[start..end]));
        self.email = false;
        self.token_start = true;
        self.escaped = false;
        self.last_encoded = false;
    }

    /// An encoded word outside quotes or inside them; its length when it
    /// decodes.
    fn word(&mut self, at: usize) -> Option<usize> {
        let src = self.src;
        let (word, len) = encoded_word(&src[at..])?;
        let bytes = word.decode()?;
        let list = if self.state == At::Comment {
            List::Comment
        } else {
            List::Name
        };
        match &mut self.pending {
            Some(p)
                if self.token.is_none()
                    && self.last_encoded
                    && p.list == list
                    && p.charset.eq_ignore_ascii_case(word.charset) =>
            {
                p.bytes.extend_from_slice(&bytes);
            }
            _ => {
                self.flush_word();
                self.add_token();
                let space =
                    !self.last_encoded && self.state != At::Quote && self.acc(list).count > 0;
                self.pending = Some(Pending {
                    list,
                    space,
                    charset: word.charset,
                    bytes,
                });
            }
        }
        self.last_encoded = true;
        Some(len)
    }

    fn flush_word(&mut self) {
        let Some(p) = self.pending.take() else {
            return;
        };
        let mut text = String::new();
        Charset::from_label(&lossy(p.charset)).decode_into(&p.bytes, &mut text);
        self.acc(p.list).push(p.space, &text);
    }

    fn reset_lists(&mut self) {
        self.name = Acc::default();
        self.mail = Acc::default();
        self.comment = Acc::default();
        self.mail_tail = MailTail::Closed;
        self.mail_invalid = false;
    }

    fn add_address(&mut self) {
        self.flush_word();
        if self.mail_invalid {
            self.reset_lists();
            self.out.push(Mailbox {
                name: None,
                address: None,
            });
            return;
        }
        let with_comment =
            |name: &Acc, comment: &Acc| Some(format!("{} ({})", name.text, comment.text));
        let (n, m, c) = (&self.name, &self.mail, &self.comment);
        let spaced = n.text.chars().any(char::is_whitespace);
        let (name, address) = match (m.count > 0, n.count > 0, c.count > 0) {
            (true, true, true) => (with_comment(n, c), m.get()),
            (true, true, false) => (n.get(), m.get()),
            (true, false, true) => (c.get(), m.get()),
            (true, false, false) => (None, m.get()),
            (false, true, true) if spaced => (with_comment(n, c), None),
            (false, true, true) => (c.get(), n.get()),
            (false, true, false) => (n.get(), None),
            (false, false, true) => (c.get(), None),
            (false, false, false) => return,
        };
        self.reset_lists();
        self.out.push(Mailbox { name, address });
    }
}
