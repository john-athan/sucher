//! CommonMark plus the two GFM extensions the viewer switches on: tables and
//! strikethrough. The event stream has the shape of pulldown-cmark's, which the
//! renderers were written against, with one difference: neighbouring text is
//! always one event, so a renderer never sees a word cut in half.
//!
//! The input is a stranger's file. Nothing here recurses, nesting and reference
//! expansion are capped, and every search that can fail is either remembered or
//! paid for from a budget, so the work stays linear.

mod blocks;
mod entities;
mod inline;
mod scan;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Options(u8);

impl Options {
    pub const ENABLE_TABLES: Options = Options(1);
    pub const ENABLE_STRIKETHROUGH: Options = Options(2);

    pub fn empty() -> Options {
        Options(0)
    }

    pub fn insert(&mut self, other: Options) {
        self.0 |= other.0;
    }

    fn has(self, other: Options) -> bool {
        self.0 & other.0 != 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HeadingLevel {
    H1,
    H2,
    H3,
    H4,
    H5,
    H6,
}

/// The `()` payloads carry nothing. They are there so that patterns written
/// for the richer original (`Tag::List(_)`) still match.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Tag {
    Paragraph,
    Heading { level: HeadingLevel },
    BlockQuote(()),
    CodeBlock(()),
    HtmlBlock,
    List(()),
    Item,
    Table(()),
    TableHead,
    TableRow,
    TableCell,
    Emphasis,
    Strong,
    Strikethrough,
    Link { dest_url: String },
    Image,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TagEnd {
    Paragraph,
    Heading(()),
    BlockQuote(()),
    CodeBlock,
    HtmlBlock,
    List(()),
    Item,
    Table,
    TableHead,
    TableRow,
    TableCell,
    Emphasis,
    Strong,
    Strikethrough,
    Link,
    Image,
}

/// The renderers drop raw HTML, so nothing reads those two payloads. They are
/// carried so that a test can tell how far a piece of HTML reached.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Event {
    Start(Tag),
    End(TagEnd),
    Text(String),
    Code(String),
    Html(#[allow(dead_code)] String),
    InlineHtml(#[allow(dead_code)] String),
    SoftBreak,
    HardBreak,
    Rule,
}

pub struct Parser {
    events: std::vec::IntoIter<Event>,
}

impl Parser {
    pub fn new_ext(src: &str, options: Options) -> Parser {
        let doc = blocks::parse(src, options);
        Parser {
            events: doc.into_events(src.len(), options).into_iter(),
        }
    }
}

impl Iterator for Parser {
    type Item = Event;

    fn next(&mut self) -> Option<Event> {
        self.events.next()
    }
}
