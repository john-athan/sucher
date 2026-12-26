//! The MIME tree: header blocks, multipart delimiters, nested messages, and
//! which parts make up the body.

use super::charset::Charset;
use super::date;
use super::fields::{self, ContentType, Mailbox};
use super::transfer::Encoding;
use std::borrow::Cow;
use std::cell::Cell;
use std::ops::Range;

/// Containers (multiparts and messages) inside each other.
const MAX_DEPTH: usize = 64;
const MAX_PARTS: usize = 10_000;
/// Base64 or quoted-printable messages inside each other.
const MAX_ENCODED_NESTING: usize = 3;
const MAX_HEADERS: usize = 65_536;
const MAX_HEADER_BLOCK: usize = 1 << 20;

// Lists a part is in.
const TEXT_BODY: u8 = 1;
const HTML_BODY: u8 = 2;
const ATTACHMENT: u8 = 4;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Html,
    Binary,
    /// Binary, but marked to be shown inside the message.
    InlineBinary,
    Multipart,
    Message,
}

struct PartData {
    /// 0 is the outer message.
    message: usize,
    /// The enclosing multipart.
    parent: Option<usize>,
    /// Which buffer `body` points into: 0 the input, else a decoded message.
    source: usize,
    body: Range<usize>,
    encoding: Encoding,
    content_type: Option<ContentType>,
    disposition: Option<ContentType>,
    kind: Kind,
    lists: u8,
}

/// A parsed message borrowing its bytes.
pub struct Message<'a> {
    raw: &'a [u8],
    decoded: Vec<Vec<u8>>,
    parts: Vec<PartData>,
    /// The value ranges of the outer message's headers, last one of a name.
    headers: Headers,
}

#[derive(Default)]
struct Headers {
    subject: Option<Range<usize>>,
    from: Option<Range<usize>>,
    to: Option<Range<usize>>,
    cc: Option<Range<usize>>,
    date: Option<Range<usize>>,
}

/// The first body part to show.
#[derive(Debug, PartialEq)]
pub enum Body {
    /// HTML, charset decoded.
    Html(String),
    /// Plain text as written; empty when the message has no body.
    Text(String),
}

/// A leaf part of a message.
#[derive(Clone, Copy)]
pub struct Part<'m> {
    message: &'m Message<'m>,
    data: &'m PartData,
}

impl<'m> Part<'m> {
    /// The `filename` of the disposition, else the `name` of the type.
    pub fn name(self) -> Option<&'m str> {
        let data = self.data;
        data.disposition
            .as_ref()
            .and_then(|d| d.param("filename"))
            .or_else(|| data.content_type.as_ref()?.param("name"))
    }

    /// The lowercase subtype of the Content-Type, `png` in `image/png`.
    pub fn subtype(self) -> Option<&'m str> {
        self.data.content_type.as_ref()?.subtype.as_deref()
    }

    /// Neither text nor a nested message.
    pub fn is_binary(self) -> bool {
        matches!(self.data.kind, Kind::Binary | Kind::InlineBinary)
    }

    /// The body with its transfer encoding undone.
    pub fn decoded(self) -> Cow<'m, [u8]> {
        self.data.encoding.decode(self.message.body_of(self.data))
    }

    /// `decoded().len()` without the copy where possible.
    pub fn decoded_len(self) -> usize {
        self.data
            .encoding
            .decoded_len(self.message.body_of(self.data))
    }

    fn text(self) -> String {
        let mut out = String::new();
        let charset = self
            .data
            .content_type
            .as_ref()
            .and_then(|c| c.param("charset"))
            .map_or_else(Charset::default, Charset::from_label);
        charset.decode_into(&self.decoded(), &mut out);
        out
    }
}

impl Message<'_> {
    fn source(&self, source: usize) -> &[u8] {
        match source.checked_sub(1) {
            None => self.raw,
            Some(i) => self.decoded.get(i).map_or(&[], Vec::as_slice),
        }
    }

    fn body_of(&self, part: &PartData) -> &[u8] {
        self.source(part.source)
            .get(part.body.clone())
            .unwrap_or_default()
    }

    fn header(&self, range: &Option<Range<usize>>) -> Option<&[u8]> {
        self.raw.get(range.clone()?)
    }

    fn mailboxes(&self, range: &Option<Range<usize>>) -> Vec<Mailbox> {
        self.header(range).map_or_else(Vec::new, fields::addresses)
    }

    /// The decoded `Subject`.
    pub fn subject(&self) -> Option<String> {
        self.header(&self.headers.subject).map(fields::text)
    }

    pub fn from(&self) -> Vec<Mailbox> {
        self.mailboxes(&self.headers.from)
    }

    pub fn to(&self) -> Vec<Mailbox> {
        self.mailboxes(&self.headers.to)
    }

    pub fn cc(&self) -> Vec<Mailbox> {
        self.mailboxes(&self.headers.cc)
    }

    /// The `Date` as RFC 3339, in the offset it was written in.
    pub fn date(&self) -> Option<String> {
        date::rfc3339(self.header(&self.headers.date)?)
    }

    fn part<'m>(&'m self, data: &'m PartData) -> Part<'m> {
        Part {
            message: self,
            data,
        }
    }

    fn first_in(&self, list: u8) -> Option<Part<'_>> {
        self.parts
            .iter()
            .find(|p| p.message == 0 && p.lists & list != 0)
            .map(|p| self.part(p))
    }

    /// The HTML body when the message really has one, else its text body.
    pub fn body(&self) -> Body {
        match self.first_in(HTML_BODY) {
            Some(part) if part.data.kind == Kind::Html => Body::Html(part.text()),
            // An HTML part is never in the text list without leading the HTML
            // list, so what is left to show here is plain text or nothing.
            _ => Body::Text(
                self.first_in(TEXT_BODY)
                    .filter(|p| p.data.kind == Kind::Text)
                    .map_or_else(String::new, Part::text),
            ),
        }
    }

    /// Everything to list as attached, in document order: what RFC 8621 calls
    /// an attachment, and every other binary part, so that an image shown in
    /// the body (or inside a forwarded message) is not lost.
    pub fn attachments(&self) -> Vec<Part<'_>> {
        self.parts
            .iter()
            .filter(|p| {
                p.kind != Kind::Multipart
                    && (p.message == 0 && p.lists & ATTACHMENT != 0
                        || matches!(p.kind, Kind::Binary | Kind::InlineBinary))
            })
            .map(|p| self.part(p))
            .collect()
    }
}

// ---------------------------------------------------------------- parsing

#[derive(Clone, Copy, PartialEq)]
enum Mime {
    Mixed,
    Alternative,
    Related,
    Digest,
    Plain,
    Html,
    OtherText,
    Media,
    Message,
    Other,
}

#[derive(Clone, Copy)]
struct Class {
    multipart: bool,
    inline: bool,
    text: bool,
    mime: Mime,
}

fn classify(content_type: Option<&ContentType>, parent: Mime) -> Class {
    let class = |multipart, inline, text, mime| Class {
        multipart,
        inline,
        text,
        mime,
    };
    let Some(c) = content_type else {
        return match parent {
            Mime::Digest => class(false, false, false, Mime::Message),
            _ => class(false, true, true, Mime::Plain),
        };
    };
    let subtype = c.subtype.as_deref();
    match c.ctype.as_str() {
        "multipart" => {
            let mime = match subtype {
                Some("mixed") => Mime::Mixed,
                Some("alternative") => Mime::Alternative,
                Some("related") => Mime::Related,
                Some("digest") => Mime::Digest,
                _ => Mime::Other,
            };
            class(true, false, false, mime)
        }
        "text" => match subtype {
            Some("plain") => class(false, true, true, Mime::Plain),
            Some("html") => class(false, true, true, Mime::Html),
            _ => class(false, false, true, Mime::OtherText),
        },
        "image" | "audio" | "video" => class(false, true, false, Mime::Media),
        "message" if matches!(subtype, Some("rfc822" | "global")) => {
            class(false, false, false, Mime::Message)
        }
        _ => class(false, false, false, Mime::Other),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Disposition {
    None,
    Inline,
    Other,
}

/// What the classification needs to remember about the enclosing container.
#[derive(Clone, Copy)]
struct Container {
    mime: Mime,
    in_alternative: bool,
    parts: usize,
    /// How long the two body lists were when it opened.
    html_before: usize,
    text_before: usize,
    need_html: bool,
    need_text: bool,
}

impl Container {
    fn message() -> Self {
        Container {
            mime: Mime::Message,
            in_alternative: false,
            parts: 0,
            html_before: 0,
            text_before: 0,
            need_html: true,
            need_text: true,
        }
    }

    fn shows_inline(&self, disposition: Disposition) -> bool {
        match disposition {
            Disposition::Inline => true,
            Disposition::None => self.mime == Mime::Related && self.parts != 1,
            Disposition::Other => false,
        }
    }

    /// The lists a leaf belongs to (RFC 8621 4.1.4).
    fn lists(&mut self, class: Class, attached: bool, disposition_inline_ok: bool) -> u8 {
        let media = class.mime == Mime::Media;
        let inline = class.inline
            && !attached
            && (self.parts == 1 || self.mime != Mime::Related && (media || disposition_inline_ok));
        if !inline {
            return ATTACHMENT;
        }
        let list = |text, html, attachment| {
            (if text { TEXT_BODY } else { 0 })
                | (if html { HTML_BODY } else { 0 })
                | (if attachment { ATTACHMENT } else { 0 })
        };
        if self.mime == Mime::Alternative {
            return match class.mime {
                Mime::Plain => list(self.need_text, false, false),
                Mime::Html => list(false, self.need_html, false),
                _ => ATTACHMENT,
            };
        }
        if self.in_alternative {
            match class.mime {
                Mime::Plain => self.need_html = false,
                Mime::Html => self.need_text = false,
                _ => {}
            }
        }
        list(
            self.need_text,
            self.need_html,
            media && !(self.need_text && self.need_html),
        )
    }
}

/// A `--boundary` line.
#[derive(Clone, Copy)]
struct Delimiter {
    frame: usize,
    line: usize,
    /// Start of the following line.
    next: usize,
    close: bool,
}

impl Delimiter {
    /// Where the content before the delimiter ends: the line break belongs to
    /// the delimiter.
    fn content_end(&self, src: &[u8], floor: usize) -> usize {
        let before = src.get(floor..self.line).unwrap_or_default();
        let trimmed = before
            .strip_suffix(b"\n")
            .map_or(before, |b| b.strip_suffix(b"\r").unwrap_or(b));
        floor + trimmed.len()
    }
}

fn line_after(src: &[u8], from: usize) -> usize {
    src.get(from..)
        .and_then(|tail| tail.iter().position(|&b| b == b'\n'))
        .map_or(src.len(), |i| from + i + 1)
}

/// First occurrence in linear time (Knuth-Morris-Pratt): the boundary comes
/// from the sender and may be long and repetitive.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if hay.len() < needle.len() {
        return None;
    }
    let mut back = vec![0; needle.len()];
    let mut len = 0;
    for i in 1..needle.len() {
        while len > 0 && needle[i] != needle[len] {
            len = back[len - 1];
        }
        len += usize::from(needle[i] == needle[len]);
        back[i] = len;
    }
    let mut len = 0;
    for (i, &byte) in hay.iter().enumerate() {
        while len > 0 && byte != needle[len] {
            len = back[len - 1];
        }
        len += usize::from(byte == needle[len]);
        if len == needle.len() {
            return Some(i + 1 - len);
        }
    }
    None
}

struct Encoded {
    source: usize,
    base: usize,
    open: usize,
    resume: Option<Delimiter>,
}

enum FrameKind {
    /// `Some` when the message was transfer-encoded and has its own buffer.
    Message(Option<Encoded>),
    Multipart {
        boundary: Vec<u8>,
        closed: bool,
    },
}

struct Frame {
    kind: FrameKind,
    /// The part holding this container; None for the outer message.
    part: Option<usize>,
    message: usize,
    state: Container,
}

#[derive(Default)]
struct MessageState {
    root: Option<usize>,
    text: usize,
    html: usize,
}

struct Block {
    body: usize,
    /// Set when a delimiter cut the header block.
    delimiter: Option<Delimiter>,
    blank_line: bool,
    eof: bool,
    fields: usize,
    skipped: bool,
    content_type: Option<ContentType>,
    disposition: Option<ContentType>,
    encoding: Encoding,
    headers: Headers,
}

/// Where the parser goes on.
enum Next {
    Part(usize),
    /// Into a decoded message held by `part`.
    Enter(Vec<u8>, usize, Option<Delimiter>),
    SourceEnd,
}

struct Parser<'a> {
    out: Message<'a>,
    messages: Vec<MessageState>,
    frames: Vec<Frame>,
    source: usize,
    /// The first frame of the current source; delimiters do not cross it.
    base: usize,
    /// Open multiparts of the current source.
    open: usize,
    nesting: usize,
    headers_seen: usize,
    stopped: bool,
    /// The last delimiter search, kept while the open boundaries stay the
    /// same. Without it, broken mail with many mid-line boundaries would
    /// search to the end of the input once per part.
    last_seek: Cell<Option<(usize, Option<Delimiter>)>>,
}

/// Parses a message. None when the input has neither a header nor a blank
/// line.
pub fn parse(raw: &[u8]) -> Option<Message<'_>> {
    let mut p = Parser {
        out: Message {
            raw,
            decoded: Vec::new(),
            parts: Vec::new(),
            headers: Headers::default(),
        },
        messages: Vec::new(),
        frames: Vec::new(),
        source: 0,
        base: 0,
        open: 0,
        nesting: 0,
        headers_seen: 0,
        stopped: false,
        last_seek: Cell::new(None),
    };
    p.run();
    p.messages.first()?.root?;
    Some(p.out)
}

/// The buffer is moved out while it is read, so that the parser can change.
fn take_source<'a>(raw: &'a [u8], decoded: &mut [Vec<u8>], source: usize) -> Cow<'a, [u8]> {
    match source.checked_sub(1) {
        None => Cow::Borrowed(raw),
        Some(i) => Cow::Owned(decoded.get_mut(i).map(std::mem::take).unwrap_or_default()),
    }
}

fn put_source(decoded: &mut [Vec<u8>], source: usize, bytes: Cow<'_, [u8]>) {
    if let (Some(i), Cow::Owned(bytes)) = (source.checked_sub(1), bytes)
        && let Some(slot) = decoded.get_mut(i)
    {
        *slot = bytes;
    }
}

impl Parser<'_> {
    fn run(&mut self) {
        let raw = self.out.raw;
        self.open_message(None, None);
        let mut next = Next::Part(0);
        while !self.stopped {
            let source = self.source;
            let src = take_source(raw, &mut self.out.decoded, source);
            next = match next {
                Next::Part(offset) => {
                    let next = self.part(&src, offset);
                    put_source(&mut self.out.decoded, source, src);
                    next
                }
                Next::Enter(bytes, part, resume) => {
                    put_source(&mut self.out.decoded, source, src);
                    self.out.decoded.push(bytes);
                    self.enter(part, resume)
                }
                Next::SourceEnd if source == 0 => break,
                Next::SourceEnd => {
                    let resume = self.leave(&src);
                    put_source(&mut self.out.decoded, source, src);
                    let parent = take_source(raw, &mut self.out.decoded, self.source);
                    let next = self.advance(&parent, resume);
                    put_source(&mut self.out.decoded, self.source, parent);
                    next
                }
            };
        }
        if self.stopped {
            self.extend_last_part();
        }
        loop {
            let source = self.source;
            let src = take_source(raw, &mut self.out.decoded, source);
            if source == 0 {
                self.unwind(&src, 0, None);
                break;
            }
            self.leave(&src);
            put_source(&mut self.out.decoded, source, src);
        }
    }

    /// The part limit cut the parse: the last leaf takes the rest.
    fn extend_last_part(&mut self) {
        let len = self.out.source(self.source).len();
        let Some(Frame {
            kind: FrameKind::Multipart { .. },
            part,
            ..
        }) = self.frames.last()
        else {
            return;
        };
        let part = *part;
        if let Some(last) = self.out.parts.last_mut()
            && last.parent == part
            && !matches!(last.kind, Kind::Multipart | Kind::Message)
        {
            last.body.end = len;
        }
    }

    fn open_message(&mut self, part: Option<usize>, encoded: Option<Encoded>) {
        let message = self.messages.len();
        self.messages.push(MessageState::default());
        self.frames.push(Frame {
            kind: FrameKind::Message(encoded),
            part,
            message,
            state: Container::message(),
        });
    }

    fn enter(&mut self, part: usize, resume: Option<Delimiter>) -> Next {
        let encoded = Encoded {
            source: self.source,
            base: self.base,
            open: self.open,
            resume,
        };
        if let Some(part) = self.out.parts.get_mut(part) {
            part.kind = Kind::Message;
        }
        self.open_message(Some(part), Some(encoded));
        self.base = self.frames.len() - 1;
        self.open = 0;
        self.last_seek.set(None);
        self.source = self.out.decoded.len();
        self.nesting += 1;
        Next::Part(0)
    }

    /// Closes the decoded message being read and returns to its parent.
    fn leave(&mut self, src: &[u8]) -> Option<Delimiter> {
        self.unwind(src, self.base + 1, None);
        let frame = self.frames.pop()?;
        let FrameKind::Message(Some(encoded)) = frame.kind else {
            return None;
        };
        self.close_message(frame.message, frame.part, true);
        self.source = encoded.source;
        self.base = encoded.base;
        self.open = encoded.open;
        self.last_seek.set(None);
        self.nesting = self.nesting.saturating_sub(1);
        encoded.resume
    }

    /// A nested message without a single part was no message after all.
    fn close_message(&mut self, message: usize, holder: Option<usize>, encoded: bool) {
        if self.messages.get(message).is_some_and(|m| m.root.is_none())
            && let Some(part) = holder.and_then(|i| self.out.parts.get_mut(i))
        {
            part.kind = if encoded { Kind::Binary } else { Kind::Text };
        }
    }

    /// Ends the containers above the first `keep`, at `delimiter` or at the
    /// end of the source.
    fn unwind(&mut self, src: &[u8], keep: usize, delimiter: Option<Delimiter>) {
        while self.frames.len() > keep {
            let Some(frame) = self.frames.pop() else {
                break;
            };
            match frame.kind {
                FrameKind::Multipart { closed, .. } => {
                    if !closed {
                        self.open = self.open.saturating_sub(1);
                        self.last_seek.set(None);
                        self.finish_multipart(&frame);
                    }
                }
                FrameKind::Message(_) => {
                    // A nested message ends where its delimiter starts.
                    let inner = self.frames.len() > keep;
                    if let Some(part) = frame.part.and_then(|i| self.out.parts.get_mut(i)) {
                        let end = delimiter.map_or(src.len(), |d| {
                            d.content_end(src, if inner { 0 } else { part.body.start })
                        });
                        part.body = part.body.start.min(end)..end;
                    }
                    self.close_message(frame.message, frame.part, false);
                }
            }
        }
    }

    /// A multipart/alternative that offered only one of text and HTML shows
    /// it in both lists.
    fn finish_multipart(&mut self, frame: &Frame) {
        let (message, state) = (frame.message, frame.state);
        if !(state.mime == Mime::Alternative && state.need_html && state.need_text) {
            return;
        }
        let Some(m) = self.messages.get_mut(message) else {
            return;
        };
        let text_same = m.text == state.text_before;
        let html_same = m.html == state.html_before;
        let (from, to) = match (text_same, html_same) {
            (true, false) => (HTML_BODY, TEXT_BODY),
            (false, true) => (TEXT_BODY, HTML_BODY),
            _ => return,
        };
        let first_child = frame.part.map_or(0, |i| i + 1);
        for part in self.out.parts.iter_mut().skip(first_child) {
            if part.message == message && part.lists & from != 0 && part.lists & to == 0 {
                part.lists |= to;
                if to == TEXT_BODY {
                    m.text += 1;
                } else {
                    m.html += 1;
                }
            }
        }
    }

    fn add_lists(&mut self, part: usize, message: usize, lists: u8) {
        let Some(part) = self.out.parts.get_mut(part) else {
            return;
        };
        let added = lists & !part.lists;
        part.lists |= lists;
        if let Some(m) = self.messages.get_mut(message) {
            m.text += usize::from(added & TEXT_BODY != 0);
            m.html += usize::from(added & HTML_BODY != 0);
        }
    }

    /// The `--boundary` line of an open multipart at `line`, innermost first.
    fn delimiter_at(&self, src: &[u8], line: usize) -> Option<Delimiter> {
        let after = src.get(line..)?.strip_prefix(b"--")?;
        self.frames
            .iter()
            .enumerate()
            .skip(self.base)
            .rev()
            .find_map(|(frame, f)| {
                let FrameKind::Multipart {
                    boundary,
                    closed: false,
                } = &f.kind
                else {
                    return None;
                };
                let close = match after.strip_prefix(boundary.as_slice())? {
                    [b'-', b'-', ..] => true,
                    [] | [b'\n' | b'\r' | b' ' | b'\t', ..] => false,
                    _ => return None,
                };
                Some(Delimiter {
                    frame,
                    line,
                    next: line_after(src, line + 2 + boundary.len()),
                    close,
                })
            })
    }

    /// The next delimiter line at or after `from`.
    fn seek(&self, src: &[u8], from: usize) -> Option<Delimiter> {
        if self.open == 0 {
            return None;
        }
        // Still valid from any later line start up to what it found.
        if let Some((searched, found)) = self.last_seek.get()
            && from >= searched
            && found.is_none_or(|d| from <= d.line)
            && (from == searched || src.get(from.wrapping_sub(1)) == Some(&b'\n'))
        {
            return found;
        }
        let mut line = from;
        let found = loop {
            if let Some(found) = self.delimiter_at(src, line) {
                break Some(found);
            }
            match src
                .get(line..)
                .and_then(|r| r.iter().position(|&b| b == b'\n'))
            {
                Some(i) => line += i + 1,
                None => break None,
            }
        };
        self.last_seek.set(Some((from, found)));
        found
    }

    /// A boundary that some broken sender put in the middle of a line.
    fn mid_line(&self, src: &[u8], frame: usize, from: usize, limit: usize) -> Option<Delimiter> {
        let FrameKind::Multipart { boundary, .. } = &self.frames.get(frame)?.kind else {
            return None;
        };
        let mut needle = b"--".to_vec();
        needle.extend_from_slice(boundary);
        let line = from + find(src.get(from..limit)?, &needle)?;
        let after = line + needle.len();
        Some(Delimiter {
            frame,
            line,
            next: line_after(src, after),
            close: src.get(after..).is_some_and(|r| r.starts_with(b"--")),
        })
    }

    /// Follows delimiters until one starts a part.
    fn advance(&mut self, src: &[u8], mut delimiter: Option<Delimiter>) -> Next {
        while let Some(found) = delimiter {
            self.unwind(src, found.frame + 1, Some(found));
            if !found.close {
                return Next::Part(found.next);
            }
            // Closed frames stay until an outer delimiter or the end.
            if let Some(mut frame) = self.frames.pop() {
                if let FrameKind::Multipart { closed, .. } = &mut frame.kind
                    && !std::mem::replace(closed, true)
                {
                    self.open -= 1;
                    self.last_seek.set(None);
                    self.finish_multipart(&frame);
                }
                self.frames.push(frame);
            }
            delimiter = self.seek(src, found.next);
        }
        Next::SourceEnd
    }

    /// Opens a multipart if its first delimiter can be found; otherwise it is
    /// a leaf ending at the returned delimiter.
    fn open_multipart(
        &mut self,
        src: &[u8],
        boundary: &str,
        mime: Mime,
        part: usize,
        message: usize,
        body: usize,
    ) -> Result<Delimiter, Option<Delimiter>> {
        if boundary.is_empty() {
            return Err(self.seek(src, body));
        }
        let Some(parent) = self.frames.last() else {
            return Err(None);
        };
        let mut state = parent.state;
        state.in_alternative |= mime == Mime::Alternative;
        state.mime = mime;
        state.parts = 0;
        if let Some(m) = self.messages.get(message) {
            (state.html_before, state.text_before) = (m.html, m.text);
        }
        self.frames.push(Frame {
            kind: FrameKind::Multipart {
                boundary: boundary.as_bytes().to_vec(),
                closed: false,
            },
            part: Some(part),
            message,
            state,
        });
        self.open += 1;
        self.last_seek.set(None);
        let frame = self.frames.len() - 1;
        match self.seek(src, body) {
            Some(d) if d.frame == frame && !d.close => Ok(d),
            Some(close) if close.frame == frame => Ok(self
                .mid_line(src, frame, body, close.line)
                .filter(|d| !d.close)
                .unwrap_or(close)),
            other => {
                let limit = other.map_or(src.len(), |d| d.line);
                if let Some(d) = self.mid_line(src, frame, body, limit) {
                    return Ok(d);
                }
                self.frames.pop();
                self.open -= 1;
                self.last_seek.set(None);
                Err(other)
            }
        }
    }

    /// The delimiter that ends a leaf.
    fn leaf_end(
        &self,
        src: &[u8],
        body: usize,
        known: Option<Option<Delimiter>>,
    ) -> Option<Delimiter> {
        let found = known.unwrap_or_else(|| self.seek(src, body));
        let innermost = self
            .frames
            .iter()
            .enumerate()
            .skip(self.base)
            .rev()
            .find(|(_, f)| matches!(f.kind, FrameKind::Multipart { closed: false, .. }))
            .map(|(i, _)| i);
        let Some(innermost) = innermost else {
            return found;
        };
        if found.is_some_and(|d| d.frame == innermost) {
            return found;
        }
        let limit = found.map_or(src.len(), |d| d.line);
        self.mid_line(src, innermost, body, limit).or(found)
    }

    /// The header fields from `offset` to the blank line.
    fn header_block(&mut self, src: &[u8], offset: usize) -> Block {
        let mut block = Block {
            body: src.len(),
            delimiter: None,
            blank_line: false,
            eof: true,
            fields: 0,
            skipped: false,
            content_type: None,
            disposition: None,
            encoding: Encoding::None,
            headers: Headers::default(),
        };
        let end_of_block = offset.saturating_add(MAX_HEADER_BLOCK);
        let space = |b: u8| matches!(b, b' ' | b'\t' | b'\r' | b'\x0c');
        let mut line = offset;
        'lines: while line < src.len() {
            if self.open > 0
                && let Some(d) = self.delimiter_at(src, line)
            {
                (block.body, block.delimiter, block.eof) = (d.line, Some(d), false);
                return block;
            }
            let skip = src[line..].iter().take_while(|&&b| space(b)).count();
            match src.get(line + skip) {
                None => return block,
                Some(b'\n') => {
                    (block.body, block.blank_line, block.eof) = (line + skip + 1, true, false);
                    return block;
                }
                Some(_) => {}
            }
            let mut start = line + skip;
            // The field runs to a line break not followed by white space.
            let mut end = start;
            loop {
                end = line_after(src, end);
                if !matches!(src.get(end), Some(b' ' | b'\t')) {
                    break;
                }
            }
            // A line without a colon is no field; a folded line after it may be.
            let (name, colon) = loop {
                let field = &src[start..end];
                let lead = field.iter().take_while(|&&b| b == b':').count();
                let found = field[lead..]
                    .iter()
                    .position(|&b| b == b':' || b == b'\n')
                    .map(|i| lead + i);
                match found {
                    Some(i) if field[i] == b':' => break (&field[..i], start + i),
                    _ => {}
                }
                let Some(next) = found.map(|i| start + i + 1).filter(|&n| n < end) else {
                    line = end;
                    continue 'lines;
                };
                let skip = src[next..end].iter().take_while(|&&b| space(b)).count();
                match src[next..end].get(skip) {
                    None if end == src.len() => return block,
                    None => {
                        line = end;
                        continue 'lines;
                    }
                    Some(b'\n') => {
                        (block.body, block.blank_line, block.eof) = (next + skip + 1, true, false);
                        return block;
                    }
                    Some(_) => start = next + skip,
                }
            };
            line = end;
            if block.skipped || end > end_of_block || self.headers_seen >= MAX_HEADERS {
                block.skipped = true;
                continue;
            }
            self.headers_seen += 1;
            block.fields += 1;
            let value = colon + 1..end;
            let trimmed = name
                .iter()
                .rposition(|&b| b != b' ' && b != b'\t')
                .map_or(0, |i| i + 1);
            let name = &name[..trimmed];
            let is = |known: &str| name.eq_ignore_ascii_case(known.as_bytes());
            if is("content-type") {
                block.content_type = fields::content_type(&src[value]);
            } else if is("content-disposition") {
                block.disposition = fields::content_type(&src[value]);
            } else if is("content-transfer-encoding") {
                block.encoding = Encoding::parse(&src[value]);
            } else if is("subject") {
                block.headers.subject = Some(value);
            } else if is("from") {
                block.headers.from = Some(value);
            } else if is("to") {
                block.headers.to = Some(value);
            } else if is("cc") {
                block.headers.cc = Some(value);
            } else if is("date") {
                block.headers.date = Some(value);
            }
        }
        block
    }

    fn part(&mut self, src: &[u8], offset: usize) -> Next {
        let id = self.out.parts.len();
        if id >= MAX_PARTS {
            self.stopped = true;
            return Next::SourceEnd;
        }
        let block = self.header_block(src, offset);
        let body = block
            .delimiter
            .map_or(block.body, |d| d.content_end(src, offset));
        let Some(frame) = self.frames.last_mut() else {
            return Next::SourceEnd;
        };
        let message = frame.message;
        let in_multipart = matches!(frame.kind, FrameKind::Multipart { .. });
        let parent = frame.part.filter(|_| in_multipart);
        let first = self.messages.get(message).is_none_or(|m| m.root.is_none());
        if block.fields == 0
            && !block.skipped
            && (block.eof || !block.blank_line && !in_multipart && first)
        {
            return self.advance(src, block.delimiter);
        }
        frame.state.parts += 1;
        let mut class = classify(block.content_type.as_ref(), frame.state.mime);
        let disposition = block.disposition.as_ref().map(|d| d.ctype.as_str());
        let attached = disposition.is_some_and(|d| d.eq_ignore_ascii_case("attachment"));
        let disposition = match disposition {
            None => Disposition::None,
            Some(d) if d.eq_ignore_ascii_case("inline") => Disposition::Inline,
            Some(_) => Disposition::Other,
        };
        // A named text part beside the first one is a file, not body.
        let named = matches!(class.mime, Mime::Plain | Mime::Html)
            && block
                .disposition
                .as_ref()
                .and_then(|d| d.param("filename"))
                .or_else(|| block.content_type.as_ref()?.param("name"))
                .is_some_and(|name| !name.is_empty());
        let boundary = block
            .content_type
            .as_ref()
            .filter(|_| class.multipart)
            .and_then(|c| c.param("boundary"))
            .map(str::to_string);

        if first {
            if let Some(m) = self.messages.get_mut(message) {
                m.root = Some(id);
            }
            if message == 0 {
                self.out.headers = block.headers;
            }
        }
        self.out.parts.push(PartData {
            message,
            parent,
            source: self.source,
            body: body..body,
            encoding: block.encoding,
            content_type: block.content_type,
            disposition: block.disposition,
            kind: Kind::Text,
            lists: 0,
        });

        // What a broken multipart turns into: a text leaf nobody shows.
        let broken = |class: Class| Class {
            multipart: false,
            inline: false,
            text: true,
            mime: match class.mime {
                Mime::Plain => Mime::Plain,
                _ => Mime::OtherText,
            },
        };
        let mut known = block.delimiter.map(Some);
        if let Some(boundary) = boundary {
            if block.delimiter.is_some() || self.frames.len() >= MAX_DEPTH {
                class = broken(class);
            } else {
                match self.open_multipart(src, &boundary, class.mime, id, message, body) {
                    Ok(delimiter) => {
                        if let Some(part) = self.out.parts.get_mut(id) {
                            part.kind = Kind::Multipart;
                        }
                        return self.advance(src, Some(delimiter));
                    }
                    Err(end) => {
                        class = broken(class);
                        known = Some(end);
                    }
                }
            }
        } else if class.mime == Mime::Message
            && block.encoding == Encoding::None
            && block.delimiter.is_none()
            && self.frames.len() < MAX_DEPTH
        {
            // A nested message is always an attachment.
            self.add_lists(id, message, ATTACHMENT);
            if let Some(part) = self.out.parts.get_mut(id) {
                part.kind = Kind::Message;
            }
            self.open_message(Some(id), None);
            return Next::Part(body);
        }

        let delimiter = self.leaf_end(src, body, known);
        let end = delimiter.map_or(src.len(), |d| {
            // A delimiter of an outer multipart may cut into the headers.
            let outer = d.frame + 1 < self.frames.len();
            d.content_end(src, if outer { 0 } else { body })
        });
        if let Some(part) = self.out.parts.get_mut(id) {
            part.body = body.min(end)..end;
        }

        if class.mime == Mime::Message {
            self.add_lists(id, message, ATTACHMENT);
            if let Some(part) = self.out.parts.get_mut(id) {
                part.kind = Kind::Binary;
            }
            if block.encoding != Encoding::None
                && self.nesting < MAX_ENCODED_NESTING
                && self.frames.len() < MAX_DEPTH
            {
                let body = src.get(body.min(end)..end).unwrap_or_default();
                let decoded = block.encoding.decode(body).into_owned();
                return Next::Enter(decoded, id, delimiter);
            }
        } else if let Some(frame) = self.frames.last_mut() {
            let kind = match class.mime {
                Mime::Html if class.text => Kind::Html,
                _ if class.text => Kind::Text,
                _ if frame.state.shows_inline(disposition) => Kind::InlineBinary,
                _ => Kind::Binary,
            };
            let lists = frame.state.lists(class, attached, !named);
            if let Some(part) = self.out.parts.get_mut(id) {
                part.kind = kind;
            }
            self.add_lists(id, message, lists);
        }
        self.advance(src, delimiter)
    }
}
