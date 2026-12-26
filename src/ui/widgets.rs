//! The widgets sucher draws: bordered blocks, paragraphs, lists and the eraser.

use std::collections::VecDeque;

use super::buffer::Buffer;
use super::layout::Rect;
use super::style::Style;
use super::text::{Grapheme, Line, Text};
use super::width::cell_width;

/// Something that draws itself into part of a buffer.
pub trait Widget {
    fn render(self, area: Rect, buf: &mut Buffer);
}

/// A widget with a memory between frames, such as a scroll position.
pub trait StatefulWidget {
    type State;
    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State);
}

/// Blanks an area, so that a popup is not see-through.
pub struct Clear;

impl Widget for Clear {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                buf[(x, y)].reset();
            }
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Borders(u8);

impl Borders {
    pub const TOP: Self = Self(1);
    const RIGHT: Self = Self(2);
    const BOTTOM: Self = Self(4);
    const LEFT: Self = Self(8);
    pub const ALL: Self = Self(15);

    const fn has(self, side: Self) -> bool {
        self.0 & side.0 != 0
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub enum BorderType {
    #[default]
    Plain,
    Rounded,
}

/// A frame around other content, with an optional title in its top edge.
#[derive(Debug, Default, Clone)]
pub struct Block<'a> {
    borders: Borders,
    border_type: BorderType,
    border_style: Style,
    title: Option<Line<'a>>,
}

impl<'a> Block<'a> {
    pub fn borders(mut self, borders: Borders) -> Self {
        self.borders = borders;
        self
    }

    pub fn border_type(mut self, border_type: BorderType) -> Self {
        self.border_type = border_type;
        self
    }

    pub fn border_style(mut self, style: Style) -> Self {
        self.border_style = style;
        self
    }

    pub fn title(mut self, title: impl Into<Line<'a>>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// What is left of `area` inside the borders and below the title.
    pub fn inner(&self, area: Rect) -> Rect {
        let mut inner = area;
        if self.borders.has(Borders::LEFT) {
            inner.x = inner.x.saturating_add(1).min(inner.right());
            inner.width = inner.width.saturating_sub(1);
        }
        if self.borders.has(Borders::TOP) || self.title.is_some() {
            inner.y = inner.y.saturating_add(1).min(inner.bottom());
            inner.height = inner.height.saturating_sub(1);
        }
        if self.borders.has(Borders::RIGHT) {
            inner.width = inner.width.saturating_sub(1);
        }
        if self.borders.has(Borders::BOTTOM) {
            inner.height = inner.height.saturating_sub(1);
        }
        inner
    }
}

impl Widget for Block<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        if area.is_empty() {
            return;
        }
        let [top_left, top_right, bottom_left, bottom_right] = match self.border_type {
            BorderType::Plain => ["┌", "┐", "└", "┘"],
            BorderType::Rounded => ["╭", "╮", "╰", "╯"],
        };
        let (left, top) = (area.left(), area.top());
        let (right, bottom) = (area.right() - 1, area.bottom() - 1);
        let mut put = |x: u16, y: u16, symbol: &str| {
            buf[(x, y)].set_symbol(symbol).set_style(self.border_style);
        };
        for y in top..=bottom {
            if self.borders.has(Borders::LEFT) {
                put(left, y, "│");
            }
            if self.borders.has(Borders::RIGHT) {
                put(right, y, "│");
            }
        }
        for x in left..=right {
            if self.borders.has(Borders::TOP) {
                put(x, top, "─");
            }
            if self.borders.has(Borders::BOTTOM) {
                put(x, bottom, "─");
            }
        }
        for (sides, x, y, symbol) in [
            (Borders(2 | 4), right, bottom, bottom_right),
            (Borders(2 | 1), right, top, top_right),
            (Borders(8 | 4), left, bottom, bottom_left),
            (Borders(8 | 1), left, top, top_left),
        ] {
            if self.borders.0 & sides.0 == sides.0 {
                put(x, y, symbol);
            }
        }
        if let Some(title) = &self.title {
            let l = u16::from(self.borders.has(Borders::LEFT));
            let r = u16::from(self.borders.has(Borders::RIGHT));
            let width = area.width.saturating_sub(l).saturating_sub(r);
            let wanted = u16::try_from(title.width()).unwrap_or(u16::MAX);
            let row = Rect::new(left.saturating_add(l), top, width.min(wanted), 1);
            title.render(row, buf);
        }
    }
}

/// Whether a long line wraps between words, and whether the wrapped rows lose
/// their leading blanks.
#[derive(Debug, Clone, Copy)]
pub struct Wrap {
    pub trim: bool,
}

pub struct Paragraph<'a> {
    text: Text<'a>,
    block: Option<Block<'a>>,
    style: Style,
    wrap: Option<Wrap>,
}

impl<'a> Paragraph<'a> {
    pub fn new(text: impl Into<Text<'a>>) -> Self {
        Self {
            text: text.into(),
            block: None,
            style: Style::default(),
            wrap: None,
        }
    }

    pub fn block(mut self, block: Block<'a>) -> Self {
        self.block = Some(block);
        self
    }

    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    pub fn wrap(mut self, wrap: Wrap) -> Self {
        self.wrap = Some(wrap);
        self
    }
}

fn put_row(row: &[Grapheme], area: Rect, y: u16, buf: &mut Buffer) {
    let mut x = 0;
    for g in row {
        let w = cell_width(g.symbol);
        if w == 0 {
            continue;
        }
        // A wrapped row can end a column too wide (see `wrap`), which lands on
        // whatever is to the right and must not reach outside the buffer.
        if let Some(cell) = buf.cell_mut((area.x.saturating_add(x), area.y + y)) {
            cell.set_symbol(g.symbol).set_style(g.style);
        }
        x = x.saturating_add(w);
    }
}

/// The graphemes of `line` that fit one row, leaving out any too wide for it.
fn cut<'a>(line: &'a Line, width: u16) -> Vec<Grapheme<'a>> {
    let mut used = 0u16;
    let mut row = Vec::new();
    for g in line.graphemes() {
        let w = cell_width(g.symbol);
        if w > width {
            continue;
        }
        if used.saturating_add(w) > width {
            break;
        }
        used += w;
        row.push(g);
    }
    row
}

/// Breaks one line into rows of at most `max` columns, preferably between
/// words. Linear in the length of the line. A row that ends in a double width
/// character right after a break can be one column too wide; kept, so that text
/// lays out as it always has.
fn wrap<'a>(line: &'a Line, max: u16, trim: bool) -> Vec<Vec<Grapheme<'a>>> {
    let max = u32::from(max);
    let mut rows = Vec::new();
    // The row being filled, and the blanks and word not yet committed to it.
    let mut row: Vec<Grapheme> = Vec::new();
    let mut blanks: VecDeque<Grapheme> = VecDeque::new();
    let mut word: Vec<Grapheme> = Vec::new();
    let (mut row_w, mut blank_w, mut word_w) = (0u32, 0u32, 0u32);
    let mut in_word = false;
    for g in line.graphemes() {
        // A no-break space glues; a zero width space separates.
        let blank = g.symbol == "\u{200b}"
            || g.symbol.chars().all(char::is_whitespace) && g.symbol != "\u{a0}";
        let w = u32::from(cell_width(g.symbol));
        if w > max {
            continue;
        }
        let word_done = in_word && blank;
        // A word or run of blanks that alone overflows an empty row.
        let too_long = row.is_empty()
            && if trim {
                word_w + w > max || blank_w + w > max
            } else {
                word_w + blank_w + w > max
            };
        if word_done || too_long {
            if !row.is_empty() || !trim {
                row.extend(blanks.drain(..));
                row_w += blank_w;
            }
            row.append(&mut word);
            row_w += word_w;
            blanks.clear();
            (blank_w, word_w) = (0, 0);
        }
        if row_w >= max || (w > 0 && row_w + blank_w + word_w >= max) {
            let mut room = max.saturating_sub(row_w);
            rows.push(std::mem::take(&mut row));
            row_w = 0;
            // Blanks that would still have fitted vanish with the break.
            while let Some(first) = blanks.front() {
                let w = u32::from(cell_width(first.symbol));
                if w > room {
                    break;
                }
                blank_w -= w;
                room -= w;
                blanks.pop_front();
            }
            if blank && blanks.is_empty() {
                continue;
            }
        }
        if blank {
            blank_w += w;
            blanks.push_back(g);
        } else {
            word_w += w;
            word.push(g);
        }
        in_word = !blank;
    }
    let empty = row.is_empty() && word.is_empty() && !blanks.is_empty() && trim;
    if empty {
        rows.push(Vec::new());
    }
    if !row.is_empty() || !trim {
        row.extend(blanks);
    }
    row.append(&mut word);
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

impl Widget for Paragraph<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        buf.set_style(area, self.style);
        let inner = match self.block {
            Some(block) => {
                let inner = block.inner(area);
                block.render(area, buf);
                inner
            }
            None => area,
        };
        if inner.is_empty() {
            return;
        }
        buf.set_style(inner, self.style);
        let mut y = 0;
        for line in &self.text.lines {
            match self.wrap {
                Some(Wrap { trim }) => {
                    for row in wrap(line, inner.width, trim) {
                        if y == inner.height {
                            return;
                        }
                        put_row(&row, inner, y, buf);
                        y += 1;
                    }
                }
                None => {
                    put_row(&cut(line, inner.width), inner, y, buf);
                    y += 1;
                }
            }
            if y == inner.height {
                return;
            }
        }
    }
}

pub struct ListItem<'a> {
    content: Text<'a>,
}

impl<'a> ListItem<'a> {
    pub fn new(content: impl Into<Text<'a>>) -> Self {
        Self {
            content: content.into(),
        }
    }

    fn height(&self) -> usize {
        self.content.lines.len()
    }
}

/// The selection and scroll position of a list.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ListState {
    offset: usize,
    selected: Option<usize>,
}

impl ListState {
    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn offset_mut(&mut self) -> &mut usize {
        &mut self.offset
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Selecting nothing also scrolls back to the top.
    pub fn select(&mut self, index: Option<usize>) {
        self.selected = index;
        if index.is_none() {
            self.offset = 0;
        }
    }
}

pub struct List<'a> {
    items: Vec<ListItem<'a>>,
    block: Option<Block<'a>>,
    highlight_style: Style,
    highlight_symbol: &'a str,
}

impl<'a> List<'a> {
    pub fn new(items: Vec<ListItem<'a>>) -> Self {
        Self {
            items,
            block: None,
            highlight_style: Style::default(),
            highlight_symbol: "",
        }
    }

    pub fn block(mut self, block: Block<'a>) -> Self {
        self.block = Some(block);
        self
    }

    pub fn highlight_style(mut self, style: Style) -> Self {
        self.highlight_style = style;
        self
    }

    /// Shown before the selected item; the others are indented to match.
    pub fn highlight_symbol(mut self, symbol: &'a str) -> Self {
        self.highlight_symbol = symbol;
        self
    }

    /// The items `first..end` to show in `height` rows: from `offset`, moved
    /// just far enough to show the selection.
    fn window(&self, selected: Option<usize>, offset: usize, height: usize) -> (usize, usize) {
        let offset = offset.min(self.items.len().saturating_sub(1));
        let (mut first, mut end, mut used) = (offset, offset, 0);
        for item in &self.items[offset..] {
            if used + item.height() > height {
                break;
            }
            used += item.height();
            end += 1;
        }
        let target = selected.unwrap_or(offset);
        while target >= end {
            used += self.items[end].height();
            end += 1;
            while used > height {
                used -= self.items[first].height();
                first += 1;
            }
        }
        while target < first {
            first -= 1;
            used += self.items[first].height();
            while used > height {
                end -= 1;
                used -= self.items[end].height();
            }
        }
        (first, end)
    }
}

impl StatefulWidget for List<'_> {
    type State = ListState;

    fn render(mut self, area: Rect, buf: &mut Buffer, state: &mut ListState) {
        let inner = match self.block.take() {
            Some(block) => {
                let inner = block.inner(area);
                block.render(area, buf);
                inner
            }
            None => area,
        };
        if inner.is_empty() {
            return;
        }
        if self.items.is_empty() {
            state.select(None);
            return;
        }
        let last = self.items.len() - 1;
        state.selected = state.selected.map(|s| s.min(last));
        let (first, end) = self.window(state.selected, state.offset, usize::from(inner.height));
        state.offset = first;

        let symbol = Line::from(self.highlight_symbol);
        let symbol_width = symbol.width() as u16;
        let blank = Line::from(" ".repeat(usize::from(symbol_width)));
        let gutter = state.selected.is_some();
        let mut y = inner.top();
        for (i, item) in self.items.iter().enumerate().take(end).skip(first) {
            let row = Rect::new(inner.left(), y, inner.width, item.height() as u16);
            y += row.height;
            let mut content = row;
            if gutter {
                content.x = row.x.saturating_add(symbol_width);
                content.width = row.width.saturating_sub(symbol_width);
            }
            let visible = content.intersection(buf.area);
            for (line, line_y) in item
                .content
                .lines
                .iter()
                .zip(visible.top()..visible.bottom())
            {
                line.render(Rect::new(visible.x, line_y, visible.width, 1), buf);
            }
            let selected = state.selected == Some(i);
            if selected {
                buf.set_style(row, self.highlight_style);
            }
            if gutter {
                for j in 0..item.height() as u16 {
                    let mark = if selected && j == 0 { &symbol } else { &blank };
                    mark.render(
                        Rect::new(row.x, row.y.saturating_add(j), symbol_width, 1),
                        buf,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::style::Color;

    fn screen(buf: &Buffer) -> Vec<String> {
        buf.content
            .chunks(usize::from(buf.area.width))
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect()
    }

    #[test]
    fn block_and_wrapped_paragraph() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 8, 4));
        Paragraph::new("aaa bbb ccc")
            .block(Block::default().borders(Borders::ALL).title("t"))
            .wrap(Wrap { trim: false })
            .render(buf.area, &mut buf);
        assert_eq!(
            screen(&buf),
            ["┌t─────┐", "│aaa   │", "│bbb   │", "└──────┘"]
        );
    }

    #[test]
    fn list_scrolls_to_the_selection() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 2));
        let items = ["a", "b", "c", "d"].map(ListItem::new).into();
        let mut state = ListState::default();
        state.select(Some(9));
        List::new(items)
            .highlight_symbol("> ")
            .highlight_style(Style::default().bg(Color::Rgb(1, 1, 1)))
            .render(buf.area, &mut buf, &mut state);
        assert_eq!(screen(&buf), ["  c ", "> d "]);
        assert_eq!((state.offset(), state.selected()), (2, Some(3)));
        assert_eq!(buf[(3, 1)].bg, Color::Rgb(1, 1, 1));
    }

    /// Hostile text and every small size, to catch any out of range access.
    #[test]
    fn no_size_panics() {
        let text = "\u{301}a\u{3042}\t\u{1b}[2J \u{200b}\u{1F469}\u{200D}\u{1F4BB}\u{FF9E} long_word_here\n";
        for w in 0..9 {
            for h in 0..5 {
                for trim in [false, true] {
                    let area = Rect::new(2, 1, w, h);
                    let mut buf = Buffer::empty(area);
                    let block = Block::default().borders(Borders::ALL).title(text);
                    Paragraph::new(text)
                        .wrap(Wrap { trim })
                        .block(block.clone())
                        .render(area, &mut buf);
                    Paragraph::new(text).render(area, &mut buf);
                    let mut state = ListState::default();
                    state.select(Some(1));
                    let items = vec![ListItem::new(text), ListItem::new("a\nb\nc")];
                    List::new(items)
                        .block(block)
                        .highlight_symbol("\u{3042} ")
                        .render(area, &mut buf, &mut state);
                    assert!(buf.content.iter().all(|c| !c.symbol().contains('\u{1b}')));
                }
            }
        }
    }
}
