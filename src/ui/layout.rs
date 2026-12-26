//! Screen rectangles and the splitting of one into rows or columns.

/// A cell on screen.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Position {
    pub x: u16,
    pub y: u16,
}

impl From<(u16, u16)> for Position {
    fn from((x, y): (u16, u16)) -> Self {
        Self { x, y }
    }
}

/// The origin of a rectangle.
impl From<Rect> for Position {
    fn from(r: Rect) -> Self {
        Self { x: r.x, y: r.y }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Size {
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    /// Shrinks the size where needed so that the far edges still fit in `u16`.
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Self {
            x,
            y,
            width: x.saturating_add(width) - x,
            height: y.saturating_add(height) - y,
        }
    }

    pub const fn left(self) -> u16 {
        self.x
    }

    pub const fn right(self) -> u16 {
        self.x.saturating_add(self.width)
    }

    pub const fn top(self) -> u16 {
        self.y
    }

    pub const fn bottom(self) -> u16 {
        self.y.saturating_add(self.height)
    }

    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub const fn contains(self, p: Position) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }

    pub fn intersection(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        Self {
            x,
            y,
            width: self.right().min(other.right()).saturating_sub(x),
            height: self.bottom().min(other.bottom()).saturating_sub(y),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Horizontal,
    #[default]
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Constraint {
    Length(u16),
    /// At least this much, plus whatever nothing else asked for.
    Min(u16),
    /// Percent of the whole area.
    Percentage(u16),
}

#[derive(Debug, Default, Clone)]
pub struct Layout {
    direction: Direction,
    constraints: Vec<Constraint>,
}

impl Layout {
    pub fn direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }

    pub fn constraints(mut self, constraints: impl IntoIterator<Item = Constraint>) -> Self {
        self.constraints = constraints.into_iter().collect();
        self
    }

    /// One rectangle per constraint, adjoining, from the start of `area`. When
    /// space runs short the minimums are served first, then lengths, then
    /// percentages. The first `Min` takes any surplus: there is no need here to
    /// share it between several.
    pub fn split(&self, area: Rect) -> Vec<Rect> {
        let (start, total) = match self.direction {
            Direction::Horizontal => (area.x, area.right() - area.x),
            Direction::Vertical => (area.y, area.bottom() - area.y),
        };
        // Hundredths of a cell keep percentages exact until the final rounding.
        let mut left = u64::from(total) * 100;
        let mut sizes = vec![0u64; self.constraints.len()];
        for pass in 0..3 {
            // The later of two equal claims wins, as the solver this replaced did.
            for (size, &constraint) in sizes.iter_mut().zip(&self.constraints).rev() {
                let want = match (pass, constraint) {
                    (0, Constraint::Min(n)) | (1, Constraint::Length(n)) => u64::from(n) * 100,
                    (2, Constraint::Percentage(p)) => u64::from(total) * u64::from(p),
                    _ => continue,
                };
                *size = want.min(left);
                left -= *size;
            }
        }
        if let Some(i) = self
            .constraints
            .iter()
            .position(|c| matches!(c, Constraint::Min(_)))
        {
            sizes[i] += left;
        }
        let round = |v: u64| ((v + 50) / 100) as u16;
        let mut at = u64::from(start) * 100;
        sizes
            .into_iter()
            .map(|size| {
                let from = round(at);
                at += size;
                let len = round(at) - from;
                match self.direction {
                    Direction::Horizontal => Rect::new(from, area.y, len, area.height),
                    Direction::Vertical => Rect::new(area.x, from, area.width, len),
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widths(c: &[Constraint], width: u16) -> Vec<u16> {
        let layout = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(c.iter().copied());
        let rects = layout.split(Rect::new(0, 0, width, 1));
        rects.iter().map(|r| r.width).collect()
    }

    #[test]
    fn split() {
        use Constraint::{Length, Min, Percentage};
        assert_eq!(widths(&[Length(32), Min(0)], 80), [32, 48]);
        assert_eq!(widths(&[Length(32), Min(0)], 20), [20, 0]);
        assert_eq!(widths(&[Min(0), Length(1)], 0), [0, 0]);
        assert_eq!(widths(&[Length(1), Min(0), Length(1)], 1), [0, 0, 1]);
        assert_eq!(
            widths(&[Percentage(20), Percentage(34), Percentage(46)], 101),
            [20, 35, 46]
        );
    }
}
