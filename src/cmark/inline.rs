//! The inline pass over one block: code spans, links, raw HTML, breaks, and the
//! delimiter runs that become emphasis and strikethrough.

use super::{Event, Options, Tag, TagEnd, scan};
use std::collections::HashMap;

enum Piece {
    Event(Event),
    /// An index into `delims`.
    Delim(usize),
}

struct Delim {
    mark: u8,
    /// The run as written, and what of it has not been matched yet.
    len: usize,
    left: usize,
    can_open: bool,
    can_close: bool,
    /// Tags this run turned into, innermost first.
    opens: Vec<Tag>,
    closes: Vec<TagEnd>,
}

struct Bracket {
    piece: usize,
    /// Where the bracketed text starts in the source.
    start: usize,
    /// How many delimiters were waiting to be paired before it.
    live: usize,
    image: bool,
}

pub(super) struct Inline {
    refs: HashMap<String, String>,
    options: Options,
    /// Bytes of reference destinations that may still be copied into links:
    /// one long definition used a thousand times must not grow without bound.
    expansion: usize,
    /// Bytes that failed link and tag scans may still look at.
    budget: usize,
    pieces: Vec<Piece>,
    delims: Vec<Delim>,
    /// Those not yet paired. Each is looked at once, however deeply images
    /// nest around it.
    live: Vec<usize>,
    brackets: Vec<Bracket>,
    /// Link openers below this index are dead: links do not nest.
    link_floor: usize,
    text: String,
}

impl Inline {
    pub(super) fn new(refs: HashMap<String, String>, src_len: usize, options: Options) -> Inline {
        Inline {
            refs,
            options,
            expansion: src_len.max(100_000),
            budget: src_len.saturating_mul(4).max(100_000),
            pieces: Vec::new(),
            delims: Vec::new(),
            live: Vec::new(),
            brackets: Vec::new(),
            link_floor: 0,
            text: String::new(),
        }
    }

    pub(super) fn run(&mut self, s: &str, out: &mut Vec<Event>) {
        self.scan(s);
        self.flush();
        self.emphasis(0);
        self.brackets.clear();
        self.link_floor = 0;
        for piece in self.pieces.drain(..) {
            match piece {
                Piece::Event(Event::Text(t)) => push_text(out, t),
                Piece::Event(e) => out.push(e),
                Piece::Delim(i) => {
                    let d = &mut self.delims[i];
                    out.extend(d.closes.drain(..).map(Event::End));
                    if d.left > 0 {
                        let mark = char::from(d.mark);
                        push_text(out, std::iter::repeat_n(mark, d.left).collect());
                    }
                    out.extend(d.opens.drain(..).rev().map(Event::Start));
                }
            }
        }
        self.delims.clear();
    }

    fn flush(&mut self) {
        if !self.text.is_empty() {
            let t = std::mem::take(&mut self.text);
            self.pieces.push(Piece::Event(Event::Text(t)));
        }
    }

    fn push(&mut self, e: Event) {
        self.flush();
        self.pieces.push(Piece::Event(e));
    }

    fn scan(&mut self, s: &str) {
        let b = s.as_bytes();
        // Where each length of backtick run occurs, last first, so that a span
        // that never closes costs no search.
        let mut ticks: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'`' {
                let n = run_length(b, i);
                ticks.entry(n).or_default().push(i);
                i += n;
            } else {
                i += 1;
            }
        }
        ticks.values_mut().for_each(|v| v.reverse());
        // Ends of raw HTML that are known to be missing from here on.
        let mut missing: Vec<&str> = Vec::new();

        let mut i = 0;
        let mut done = 0;
        while i < b.len() {
            let c = b[i];
            if !matches!(
                c,
                b'\\' | b'`' | b'*' | b'_' | b'~' | b'[' | b']' | b'!' | b'<' | b'&' | b'\n'
            ) {
                i += 1;
                continue;
            }
            self.text.push_str(&s[done..i]);
            done = i;
            match c {
                b'\\' => match b.get(i + 1) {
                    Some(b'\n') => {
                        self.push(Event::HardBreak);
                        i = after_indent(b, i + 2);
                        done = i;
                    }
                    Some(x) if x.is_ascii_punctuation() => {
                        // the escaped character starts the next plain stretch
                        done = i + 1;
                        i += 2;
                    }
                    _ => i += 1,
                },
                b'\n' => {
                    let kept = self.text.trim_end_matches([' ', '\t']).len();
                    let spaces = self.text.len() - kept;
                    self.text.truncate(kept);
                    self.push(if spaces >= 2 {
                        Event::HardBreak
                    } else {
                        Event::SoftBreak
                    });
                    i = after_indent(b, i + 1);
                    done = i;
                }
                b'`' => {
                    let n = run_length(b, i);
                    let closer = ticks.get_mut(&n).and_then(|v| {
                        while v.last().is_some_and(|&at| at <= i) {
                            v.pop();
                        }
                        v.last().copied()
                    });
                    if let Some(at) = closer {
                        self.push(Event::Code(code_span(&s[i + n..at])));
                        i = at + n;
                        done = i;
                    } else {
                        i += n;
                    }
                }
                b'*' | b'_' => i = self.delimiter(s, i, &mut done),
                b'~' if self.options.has(Options::ENABLE_STRIKETHROUGH) => {
                    i = self.delimiter(s, i, &mut done)
                }
                b'[' => {
                    self.bracket(i + 1, false);
                    i += 1;
                    done = i;
                }
                b'!' if b.get(i + 1) == Some(&b'[') => {
                    self.bracket(i + 2, true);
                    i += 2;
                    done = i;
                }
                b']' => {
                    if let Some(end) = self.close_bracket(s, i) {
                        i = end;
                        done = i;
                    } else {
                        i += 1;
                    }
                }
                b'<' => {
                    if let Some((url, n)) = scan::autolink(&s[i..]) {
                        self.push(Event::Start(Tag::Link {
                            dest_url: url.to_string(),
                        }));
                        self.push(Event::Text(url.to_string()));
                        self.push(Event::End(TagEnd::Link));
                        i += n;
                        done = i;
                    } else if let Some(n) = self.raw_html(&s[i..], &mut missing) {
                        self.push(Event::InlineHtml(s[i..i + n].to_string()));
                        i += n;
                        done = i;
                    } else {
                        i += 1;
                    }
                }
                b'&' => {
                    if let Some(n) = scan::reference(&s[i..], &mut self.text) {
                        i += n;
                        done = i;
                    } else {
                        i += 1;
                    }
                }
                _ => i += 1,
            }
        }
        self.text.push_str(&s[done..]);
    }

    fn raw_html(&mut self, s: &str, missing: &mut Vec<&'static str>) -> Option<usize> {
        let (from, end) = if s.starts_with("<!--") {
            // `<!-->` and `<!--->` are whole comments
            (2, "-->")
        } else if s.starts_with("<?") {
            (2, "?>")
        } else if s.starts_with("<![CDATA[") {
            (9, "]]>")
        } else if s.starts_with("<!") && s.as_bytes().get(2).is_some_and(u8::is_ascii_alphabetic) {
            (3, ">")
        } else {
            if self.budget == 0 {
                return None;
            }
            let mut looked = 0;
            let found = scan::tag(s, &mut looked);
            if found.is_none() {
                self.budget = self.budget.saturating_sub(looked);
            }
            return found;
        };
        if missing.contains(&end) {
            return None;
        }
        let found = s[from..].find(end);
        if found.is_none() {
            missing.push(end);
        }
        Some(from + found? + end.len())
    }

    fn delimiter(&mut self, s: &str, i: usize, done: &mut usize) -> usize {
        let b = s.as_bytes();
        let mark = b[i];
        let len = run_length(b, i);
        let prev = s[..i].chars().next_back();
        let next = s[i + len..].chars().next();
        let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
        let punct = |c: Option<char>| c.is_some_and(is_punctuation);
        let left = !space(next) && (!punct(next) || space(prev) || punct(prev));
        let right = !space(prev) && (!punct(prev) || space(next) || punct(next));
        let (can_open, can_close) = match mark {
            b'*' => (left, right),
            b'_' => (
                left && (!right || punct(prev)),
                right && (!left || punct(next)),
            ),
            // strikethrough follows the original, which is laxer than GFM
            _ if len == 2 => (
                !space(next),
                !space(prev) && (!punct(prev) || space(next) || punct(next)),
            ),
            _ if len == 1 => (
                !space(next) && (space(prev) || punct(prev)),
                !space(prev) && (space(next) || punct(next)),
            ),
            _ => (false, false),
        };
        if can_open || can_close {
            self.flush();
            self.pieces.push(Piece::Delim(self.delims.len()));
            self.live.push(self.delims.len());
            self.delims.push(Delim {
                mark,
                len,
                left: len,
                can_open,
                can_close,
                opens: Vec::new(),
                closes: Vec::new(),
            });
            *done = i + len;
        }
        i + len
    }

    /// Pairs the delimiters from `from` on. `bottom` remembers, per kind of
    /// closer, how far down the stack a search has already failed.
    fn emphasis(&mut self, from: usize) {
        let mut openers: Vec<usize> = Vec::new();
        let mut bottom = [0usize; 13];
        for at in from..self.live.len() {
            let i = self.live[at];
            let (mark, len, can_open, can_close) = {
                let d = &self.delims[i];
                (d.mark, d.len, d.can_open, d.can_close)
            };
            // one failed tilde closer hides the openers below it from all
            // tildes, as the original does
            let key = match mark {
                b'*' => usize::from(can_open) * 3 + len % 3,
                b'_' => 6 + usize::from(can_open) * 3 + len % 3,
                _ => 12,
            };
            while can_close && self.delims[i].left > 0 {
                let low = bottom[key].min(openers.len());
                let found = openers[low..].iter().rposition(|&o| {
                    let o = &self.delims[o];
                    o.mark == mark
                        && if mark == b'~' {
                            o.len == len
                        } else {
                            !(can_open || o.can_close)
                                || !(o.len + len).is_multiple_of(3)
                                || len.is_multiple_of(3)
                        }
                });
                let Some(at) = found else {
                    bottom[key] = openers.len();
                    break;
                };
                let at = low + at;
                let o = openers[at];
                openers.truncate(at + 1);
                let both = self.delims[o].left >= 2 && self.delims[i].left >= 2;
                let (used, tag, end) = if mark == b'~' {
                    (len, Tag::Strikethrough, TagEnd::Strikethrough)
                } else if both {
                    (2, Tag::Strong, TagEnd::Strong)
                } else {
                    (1, Tag::Emphasis, TagEnd::Emphasis)
                };
                self.delims[o].left -= used;
                self.delims[o].opens.push(tag);
                self.delims[i].left -= used;
                self.delims[i].closes.push(end);
                if self.delims[o].left == 0 {
                    openers.pop();
                }
                for b in &mut bottom {
                    *b = (*b).min(openers.len());
                }
            }
            if can_open && self.delims[i].left > 0 {
                openers.push(i);
            }
        }
        // what was seen here is out of reach for anything further out
        self.live.truncate(from);
    }

    fn bracket(&mut self, start: usize, image: bool) {
        self.flush();
        self.link_floor = self.link_floor.min(self.brackets.len());
        self.brackets.push(Bracket {
            piece: self.pieces.len(),
            start,
            live: self.live.len(),
            image,
        });
        let literal = if image { "![" } else { "[" };
        self.pieces
            .push(Piece::Event(Event::Text(literal.to_string())));
    }

    /// Makes a link or image of the newest bracket if what follows the `]` at
    /// `i` allows it, and returns where to read on.
    fn close_bracket(&mut self, s: &str, i: usize) -> Option<usize> {
        let open = self.brackets.pop()?;
        if !open.image && self.brackets.len() < self.link_floor {
            return None;
        }
        let (url, end) = match self.inline_target(s, i + 1) {
            Some(found) => found,
            None => self.reference_target(s, open.start, i)?,
        };
        self.flush();
        let (tag, tag_end) = if open.image {
            (Tag::Image, TagEnd::Image)
        } else {
            (Tag::Link { dest_url: url }, TagEnd::Link)
        };
        self.pieces[open.piece] = Piece::Event(Event::Start(tag));
        // emphasis inside the brackets pairs only inside them
        self.emphasis(open.live);
        self.push(Event::End(tag_end));
        if !open.image {
            self.link_floor = self.brackets.len();
        }
        Some(end)
    }

    /// `(destination "title")`.
    fn inline_target(&mut self, s: &str, at: usize) -> Option<(String, usize)> {
        let b = s.as_bytes();
        if b.get(at) != Some(&b'(') || self.budget == 0 {
            return None;
        }
        let start = scan::skip_space(b, at + 1);
        let mut looked = start;
        let found = (|| {
            let (dest, after) = scan::destination(s, start, &mut looked)?;
            let mut j = scan::skip_space(b, after);
            if j > after && matches!(b.get(j), Some(b'"' | b'\'' | b'(')) {
                let end = scan::title(s, j, &mut looked)?;
                j = scan::skip_space(b, end);
            }
            (b.get(j) == Some(&b')')).then(|| (scan::unescape(dest), j + 1))
        })();
        if found.is_none() {
            self.budget = self.budget.saturating_sub(looked - at);
        }
        found
    }

    /// `[label]`, `[]` or nothing, resolved against the definitions.
    fn reference_target(&mut self, s: &str, start: usize, close: usize) -> Option<(String, usize)> {
        if self.refs.is_empty() {
            return None;
        }
        let own = || {
            // the bracketed text itself must be usable as a label
            let inner = &s[start - 1..(close + 1).min(s.len())];
            scan::label(inner)
                .filter(|&(_, n)| n == inner.len())
                .map(|(l, _)| l)
        };
        let (label, end) = match scan::label(&s[close + 1..]) {
            Some((l, n)) if !l.trim().is_empty() => (l, close + 1 + n),
            _ => {
                let collapsed = s[close + 1..].starts_with("[]");
                (own()?, close + 1 + if collapsed { 2 } else { 0 })
            }
        };
        let url = self.refs.get(&scan::label_key(label))?;
        self.expansion = self.expansion.checked_sub(url.len())?;
        Some((url.clone(), end))
    }
}

fn after_indent(b: &[u8], mut i: usize) -> usize {
    while matches!(b.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    i
}

fn run_length(b: &[u8], i: usize) -> usize {
    b[i..].iter().take_while(|&&c| c == b[i]).count()
}

/// Appends to the last event if that is text too.
fn push_text(out: &mut Vec<Event>, t: String) {
    match out.last_mut() {
        Some(Event::Text(last)) => last.push_str(&t),
        _ => out.push(Event::Text(t)),
    }
}

fn code_span(raw: &str) -> String {
    let s = raw.replace('\n', " ");
    let padded = s.len() >= 2 && s.starts_with(' ') && s.ends_with(' ');
    if padded && s.bytes().any(|c| c != b' ') {
        s[1..s.len() - 1].to_string()
    } else {
        s
    }
}

/// Punctuation and symbols, for the flanking rules. The standard library has no
/// general categories, so these are the blocks that hold nearly all of them.
fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(c,
            '\u{a1}'..='\u{a9}' | '\u{ab}'..='\u{ac}' | '\u{ae}'..='\u{b1}' | '\u{b4}'
            | '\u{b6}'..='\u{b8}' | '\u{bb}' | '\u{bf}' | '\u{d7}' | '\u{f7}'
            | '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205e}' | '\u{20a0}'..='\u{20c0}'
            | '\u{2190}'..='\u{245f}' | '\u{2500}'..='\u{2775}' | '\u{2794}'..='\u{2bff}'
            | '\u{2e00}'..='\u{2e52}' | '\u{3001}'..='\u{3004}' | '\u{3008}'..='\u{3020}'
            | '\u{fe10}'..='\u{fe19}' | '\u{fe30}'..='\u{fe6b}' | '\u{ff01}'..='\u{ff0f}'
            | '\u{ff1a}'..='\u{ff20}' | '\u{ff3b}'..='\u{ff40}' | '\u{ff5b}'..='\u{ff65}'
            | '\u{1f300}'..='\u{1faff}')
}
