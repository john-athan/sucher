//! The grid of cells a frame is drawn into, and what changed between two of them.

use std::num::NonZeroU16;
use std::ops::{Index, IndexMut};

use super::layout::{Position, Rect};
use super::style::{Color, Modifier, Style};
use super::width;

/// How a cell takes part in the screen update.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum CellDiffOption {
    #[default]
    None,
    /// Never written: something drawn by an escape sequence covers it.
    Skip,
    /// The symbol is an escape sequence that occupies this many columns,
    /// whatever its text would measure.
    ForcedWidth(NonZeroU16),
}

#[derive(Debug, Default, Clone)]
pub struct Cell {
    /// Empty stands for a space, so blank cells own no memory.
    symbol: String,
    pub fg: Color,
    pub bg: Color,
    pub modifier: Modifier,
    pub diff_option: CellDiffOption,
}

impl PartialEq for Cell {
    fn eq(&self, other: &Self) -> bool {
        self.symbol() == other.symbol()
            && self.fg == other.fg
            && self.bg == other.bg
            && self.modifier == other.modifier
            && self.diff_option == other.diff_option
    }
}

impl Cell {
    pub fn symbol(&self) -> &str {
        if self.symbol.is_empty() {
            " "
        } else {
            &self.symbol
        }
    }

    pub fn set_symbol(&mut self, symbol: &str) -> &mut Self {
        self.symbol.clear();
        self.symbol.push_str(symbol);
        self
    }

    /// Adds a zero width grapheme to what the cell already holds.
    pub(super) fn append_symbol(&mut self, symbol: &str) -> &mut Self {
        self.symbol.push_str(symbol);
        self
    }

    pub fn set_char(&mut self, c: char) -> &mut Self {
        self.symbol.clear();
        self.symbol.push(c);
        self
    }

    pub fn set_fg(&mut self, color: Color) -> &mut Self {
        self.fg = color;
        self
    }

    pub fn set_bg(&mut self, color: Color) -> &mut Self {
        self.bg = color;
        self
    }

    pub fn set_style(&mut self, style: Style) -> &mut Self {
        self.fg = style.fg.unwrap_or(self.fg);
        self.bg = style.bg.unwrap_or(self.bg);
        self.modifier = self.modifier | style.add_modifier;
        self
    }

    pub fn set_diff_option(&mut self, option: CellDiffOption) -> &mut Self {
        self.diff_option = option;
        self
    }

    /// Back to a blank. The allocation is kept for the next frame, unless it
    /// held something large like an image.
    pub fn reset(&mut self) {
        let mut symbol = std::mem::take(&mut self.symbol);
        *self = Self::default();
        if symbol.capacity() <= 32 {
            symbol.clear();
            self.symbol = symbol;
        }
    }

    /// Columns the cell covers on screen.
    fn width(&self) -> usize {
        match self.diff_option {
            CellDiffOption::ForcedWidth(w) => usize::from(w.get()),
            _ if self.symbol.is_empty() => 1,
            _ => usize::from(width::cell_width(&self.symbol)),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Buffer {
    pub area: Rect,
    pub content: Vec<Cell>,
}

impl Buffer {
    /// Blank cells covering `area`, addressed in screen coordinates.
    pub fn empty(area: Rect) -> Self {
        let len = usize::from(area.width) * usize::from(area.height);
        Self {
            area,
            content: vec![Cell::default(); len],
        }
    }

    fn index_of(&self, p: Position) -> Option<usize> {
        self.area.contains(p).then(|| {
            usize::from(p.y - self.area.y) * usize::from(self.area.width)
                + usize::from(p.x - self.area.x)
        })
    }

    pub fn cell<P: Into<Position>>(&self, position: P) -> Option<&Cell> {
        self.content.get(self.index_of(position.into())?)
    }

    pub fn cell_mut<P: Into<Position>>(&mut self, position: P) -> Option<&mut Cell> {
        let i = self.index_of(position.into())?;
        self.content.get_mut(i)
    }

    pub fn set_style(&mut self, area: Rect, style: Style) {
        let area = self.area.intersection(area);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                self[(x, y)].set_style(style);
            }
        }
    }

    pub(super) fn resize(&mut self, area: Rect) {
        let len = usize::from(area.width) * usize::from(area.height);
        self.content.resize(len, Cell::default());
        self.area = area;
    }

    pub(super) fn reset(&mut self) {
        self.content.iter_mut().for_each(Cell::reset);
    }

    /// The cells to write, in screen order, to turn a screen showing `self` into
    /// one showing `next`. Both must cover the same area.
    pub(super) fn diff<'a>(&self, next: &'a Self) -> Vec<(u16, u16, &'a Cell)> {
        // Attributes that show on a blank cell.
        let visible =
            |m: Modifier| m.contains(Modifier::REVERSED) || m.contains(Modifier::UNDERLINED);
        let mut out = Vec::new();
        let len = next.content.len().min(self.content.len());
        let columns = usize::from(next.area.width);
        let mut emit = |i: usize| {
            let x = next.area.x + (i % columns) as u16;
            let y = next.area.y + (i / columns) as u16;
            out.push((x, y, &next.content[i]));
        };
        let mut i = 0;
        while i < len {
            let (current, previous) = (&next.content[i], &self.content[i]);
            match current.diff_option {
                CellDiffOption::Skip => i += 1,
                CellDiffOption::ForcedWidth(w) => {
                    if current != previous {
                        emit(i);
                    }
                    i += usize::from(w.get());
                }
                CellDiffOption::None => {
                    let width = current.width();
                    if current == previous {
                        i += width.max(1);
                        continue;
                    }
                    emit(i);
                    let old = previous.width();
                    // Columns behind the symbol that may need writing too, and
                    // whether to write them even if their text did not change.
                    let (end, force) = if width > 1 && current.symbol().contains('\u{FE0F}') {
                        // Some terminals leave the second column of an emoji
                        // presentation sequence untouched.
                        (i + width, false)
                    } else if width <= 1
                        && old > width
                        && (previous.bg != Color::Reset || visible(previous.modifier))
                    {
                        // The old wide symbol's style lingers on its columns.
                        (i + old, true)
                    } else {
                        i += width.max(1);
                        continue;
                    };
                    let mut end = end.min(len);
                    let mut j = i + 1;
                    while j < end {
                        let at = j;
                        j += next.content[at].width().max(1);
                        end = end.max(j).min(len);
                        let cell = &next.content[at];
                        if cell.diff_option != CellDiffOption::Skip
                            && (force || self.content[at].symbol() != cell.symbol())
                        {
                            emit(at);
                        }
                    }
                    i = end;
                }
            }
        }
        out
    }
}

impl<P: Into<Position>> Index<P> for Buffer {
    type Output = Cell;

    /// Panics outside the area, as a slice does; `cell` is the checked form.
    fn index(&self, position: P) -> &Cell {
        let p = position.into();
        self.cell(p).expect("position outside the buffer")
    }
}

impl<P: Into<Position>> IndexMut<P> for Buffer {
    fn index_mut(&mut self, position: P) -> &mut Cell {
        let p = position.into();
        self.cell_mut(p).expect("position outside the buffer")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cells: &[&str]) -> Buffer {
        let mut b = Buffer::empty(Rect::new(0, 0, cells.len() as u16, 1));
        for (cell, s) in b.content.iter_mut().zip(cells) {
            cell.set_symbol(s);
        }
        b
    }

    fn written(a: &Buffer, b: &Buffer) -> Vec<u16> {
        a.diff(b).iter().map(|d| d.0).collect()
    }

    #[test]
    fn diff_skips_hidden_and_marked_cells() {
        let old = row(&["a", "b", "c", "d"]);
        assert_eq!(written(&old, &old), [0u16; 0]);
        let wide = row(&["\u{3042}", " ", "x", "d"]);
        assert_eq!(written(&old, &wide), [0, 2]);
        let mut image = row(&["\u{1b}]1337", "y", "z", "d"]);
        image.content[0].set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::MIN));
        image.content[1].set_diff_option(CellDiffOption::Skip);
        assert_eq!(written(&old, &image), [0, 2]);
    }

    #[test]
    fn diff_clears_the_trail_of_a_styled_wide_symbol() {
        let mut old = row(&["\u{3042}", " "]);
        old.content[0].set_bg(Color::Rgb(1, 2, 3));
        assert_eq!(written(&old, &row(&["a", " "])), [0, 1]);
    }
}
