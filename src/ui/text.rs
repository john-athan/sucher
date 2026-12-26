//! Styled text: spans make a line, lines make a text.

use std::borrow::Cow;

use super::buffer::Buffer;
use super::layout::Rect;
use super::style::Style;
use super::width;

/// Characters in one style.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Span<'a> {
    pub content: Cow<'a, str>,
    pub style: Style,
}

/// A grapheme with its style, the unit that lands in a cell.
#[derive(Debug, Clone, Copy)]
pub(super) struct Grapheme<'a> {
    pub symbol: &'a str,
    pub style: Style,
}

impl<'a> Span<'a> {
    pub fn raw(content: impl Into<Cow<'a, str>>) -> Self {
        Self::styled(content, Style::default())
    }

    pub fn styled(content: impl Into<Cow<'a, str>>, style: Style) -> Self {
        Self {
            content: content.into(),
            style,
        }
    }

    pub fn width(&self) -> usize {
        width::str_width(&self.content)
    }

    /// Control characters are dropped here: none of them may reach the terminal.
    pub(super) fn graphemes(&self) -> impl Iterator<Item = Grapheme<'_>> {
        let style = self.style;
        width::graphemes(&self.content)
            .filter(|g| !g.contains(char::is_control))
            .map(move |symbol| Grapheme { symbol, style })
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        if area.is_empty() {
            return;
        }
        let (mut x, y) = (area.x, area.y);
        for (i, g) in self.graphemes().enumerate() {
            let w = width::cell_width(g.symbol);
            let next = x.saturating_add(w);
            if next > area.right() {
                break;
            }
            if i > 0 && x == area.x {
                // Only zero width graphemes so far: keep them in the first cell.
                buf[(x, y)].append_symbol(g.symbol).set_style(g.style);
            } else if i > 0 && w == 0 {
                buf[(x - 1, y)].append_symbol(g.symbol).set_style(g.style);
            } else {
                buf[(x, y)].set_symbol(g.symbol).set_style(g.style);
            }
            for hidden in x.saturating_add(1)..next {
                buf[(hidden, y)].reset();
            }
            x = next;
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Line<'a> {
    pub spans: Vec<Span<'a>>,
}

impl Line<'_> {
    pub fn width(&self) -> usize {
        self.spans.iter().map(Span::width).sum()
    }

    pub(super) fn graphemes(&self) -> impl Iterator<Item = Grapheme<'_>> {
        self.spans.iter().flat_map(Span::graphemes)
    }

    /// Draws into the first row of `area`, cutting off at its right edge.
    pub(super) fn render(&self, area: Rect, buf: &mut Buffer) {
        let mut area = area.intersection(buf.area);
        if area.is_empty() {
            return;
        }
        area.height = 1;
        for span in &self.spans {
            let w = u16::try_from(span.width()).unwrap_or(u16::MAX);
            if w == 0 {
                continue;
            }
            span.render(area, buf);
            if w >= area.width {
                break;
            }
            area.x += w;
            area.width -= w;
        }
    }
}

/// Newlines split a string into spans, which a line then shows joined.
fn spans(content: Cow<'_, str>) -> Vec<Span<'_>> {
    match content {
        Cow::Borrowed(s) => s.lines().map(Span::raw).collect(),
        Cow::Owned(s) => s.lines().map(|l| Span::raw(l.to_string())).collect(),
    }
}

impl<'a> From<&'a str> for Line<'a> {
    fn from(s: &'a str) -> Self {
        Self {
            spans: spans(s.into()),
        }
    }
}

impl From<String> for Line<'_> {
    fn from(s: String) -> Self {
        Self {
            spans: spans(s.into()),
        }
    }
}

impl<'a> From<Vec<Span<'a>>> for Line<'a> {
    fn from(spans: Vec<Span<'a>>) -> Self {
        Self { spans }
    }
}

impl<'a> From<Span<'a>> for Line<'a> {
    fn from(span: Span<'a>) -> Self {
        Self { spans: vec![span] }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Text<'a> {
    pub lines: Vec<Line<'a>>,
}

impl<'a> From<&'a str> for Text<'a> {
    /// One line per line of the string; an empty string is one empty line.
    fn from(s: &'a str) -> Self {
        let mut lines: Vec<Line> = s.lines().map(Line::from).collect();
        if s.is_empty() {
            lines.push(Line::default());
        }
        Self { lines }
    }
}

impl From<String> for Text<'_> {
    fn from(s: String) -> Self {
        let mut lines: Vec<Line> = s.lines().map(|l| Line::from(l.to_string())).collect();
        if s.is_empty() {
            lines.push(Line::default());
        }
        Self { lines }
    }
}

impl<'a> From<Line<'a>> for Text<'a> {
    fn from(line: Line<'a>) -> Self {
        Self { lines: vec![line] }
    }
}

impl<'a> From<Vec<Line<'a>>> for Text<'a> {
    fn from(lines: Vec<Line<'a>>) -> Self {
        Self { lines }
    }
}
