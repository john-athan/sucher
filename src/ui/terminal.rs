// The screen: draws a frame off screen, then writes only what changed.

use std::io::{self, Stdout, Write};
use std::sync::{Once, OnceLock};

use super::buffer::{Buffer, Cell};
use super::layout::{Rect, Size};
use super::style::{Color, Modifier};
use super::widgets::{StatefulWidget, Widget};
use crate::term::cursor::{Hide, MoveTo, Show};
use crate::term::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode, size,
};
use crate::term::{execute, queue};

/// The canvas of one draw call.
pub struct Frame<'a> {
    buffer: &'a mut Buffer,
}

impl Frame<'_> {
    pub fn area(&self) -> Rect {
        self.buffer.area
    }

    pub fn buffer_mut(&mut self) -> &mut Buffer {
        self.buffer
    }

    pub fn render_widget(&mut self, widget: impl Widget, area: Rect) {
        widget.render(area, self.buffer);
    }

    pub fn render_stateful_widget<W: StatefulWidget>(
        &mut self,
        widget: W,
        area: Rect,
        state: &mut W::State,
    ) {
        widget.render(area, self.buffer, state);
    }
}

pub struct Terminal<W: Write = Stdout> {
    out: W,
    size_of: fn() -> io::Result<(u16, u16)>,
    /// What is on screen and what is being drawn; `current` picks the latter.
    buffers: [Buffer; 2],
    current: usize,
    hidden_cursor: bool,
}

pub type DefaultTerminal = Terminal<Stdout>;

/// NO_COLOR is read once, as crossterm does, and leaves the colour escapes
/// without parameters.
fn no_color() -> bool {
    static NO_COLOR: OnceLock<bool> = OnceLock::new();
    *NO_COLOR.get_or_init(|| std::env::var("NO_COLOR").is_ok_and(|v| !v.is_empty()))
}

/// SGR parameters of a colour; `layer` is 3 for text and 4 for background.
fn color(out: &mut impl Write, layer: u8, color: Color, plain: bool) -> io::Result<()> {
    match color {
        _ if plain => Ok(()),
        Color::Reset => write!(out, "{layer}9"),
        Color::Rgb(r, g, b) => write!(out, "{layer}8;2;{r};{g};{b}"),
    }
}

fn set_modifiers(out: &mut impl Write, from: Modifier, to: Modifier) -> io::Result<()> {
    // Removals first, in the order the codes are sent.
    for (bit, off) in [
        (Modifier::REVERSED, 27),
        (Modifier::BOLD, 22),
        (Modifier::ITALIC, 23),
        (Modifier::UNDERLINED, 24),
    ] {
        if from.contains(bit) && !to.contains(bit) {
            write!(out, "\x1b[{off}m")?;
        }
    }
    for (bit, on) in [
        (Modifier::REVERSED, 7),
        (Modifier::BOLD, 1),
        (Modifier::ITALIC, 3),
        (Modifier::UNDERLINED, 4),
    ] {
        if to.contains(bit) && !from.contains(bit) {
            write!(out, "\x1b[{on}m")?;
        }
    }
    Ok(())
}

/// Writes changed cells, moving the cursor and switching style only where
/// needed, and leaves the terminal in its default style.
fn write_cells(out: &mut impl Write, cells: &[(u16, u16, &Cell)], plain: bool) -> io::Result<()> {
    let (mut fg, mut bg) = (Color::Reset, Color::Reset);
    let mut modifier = Modifier::default();
    let mut last: Option<(u16, u16)> = None;
    for &(x, y, cell) in cells {
        if !last.is_some_and(|(lx, ly)| x == lx.wrapping_add(1) && y == ly) {
            queue!(*out, MoveTo(x, y))?;
        }
        last = Some((x, y));
        if cell.modifier != modifier {
            set_modifiers(out, modifier, cell.modifier)?;
            modifier = cell.modifier;
        }
        if cell.fg != fg || cell.bg != bg {
            (fg, bg) = (cell.fg, cell.bg);
            out.write_all(b"\x1b[")?;
            color(out, 3, fg, plain)?;
            out.write_all(b";")?;
            color(out, 4, bg, plain)?;
            out.write_all(b"m")?;
        }
        out.write_all(cell.symbol().as_bytes())?;
    }
    for layer in [3, 4, 5] {
        out.write_all(b"\x1b[")?;
        color(out, layer, Color::Reset, plain)?;
        out.write_all(b"m")?;
    }
    out.write_all(b"\x1b[0m")
}

impl<W: Write> Terminal<W> {
    fn new(out: W, size_of: fn() -> io::Result<(u16, u16)>) -> io::Result<Self> {
        let (width, height) = size_of()?;
        let area = Rect::new(0, 0, width, height);
        Ok(Self {
            out,
            size_of,
            buffers: [Buffer::empty(area), Buffer::empty(area)],
            current: 0,
            hidden_cursor: false,
        })
    }

    pub fn size(&self) -> io::Result<Size> {
        let (width, height) = (self.size_of)()?;
        Ok(Size { width, height })
    }

    /// Follows a resized window: both buffers take the new size and the screen
    /// is cleared, so the next diff repaints everything.
    fn autoresize(&mut self) -> io::Result<()> {
        let Size { width, height } = self.size()?;
        let area = Rect::new(0, 0, width, height);
        let old = self.buffers[self.current].area;
        if area == old {
            return Ok(());
        }
        // Shrinking sideways wraps lines, which needs a clear of its own.
        if area.width < old.width {
            self.out.write_all(b"\x1b[2J")?;
        }
        self.out.write_all(b"\x1b[2J")?;
        self.out.flush()?;
        for buffer in &mut self.buffers {
            buffer.resize(area);
            buffer.reset();
        }
        Ok(())
    }

    /// Lets `render` fill a blank frame, then updates the screen to show it.
    pub fn draw(&mut self, render: impl FnOnce(&mut Frame)) -> io::Result<()> {
        self.autoresize()?;
        render(&mut Frame {
            buffer: &mut self.buffers[self.current],
        });
        let shown = &self.buffers[1 - self.current];
        let cells = shown.diff(&self.buffers[self.current]);
        write_cells(&mut self.out, &cells, no_color())?;
        execute!(self.out, Hide)?;
        self.hidden_cursor = true;
        self.current = 1 - self.current;
        self.buffers[self.current].reset();
        self.out.flush()
    }
}

impl<W: Write> Drop for Terminal<W> {
    fn drop(&mut self) {
        if self.hidden_cursor
            && let Err(e) = execute!(self.out, Show)
        {
            // Not eprintln!, which panics when the terminal is gone.
            let _ = writeln!(io::stderr(), "Failed to show the cursor: {e}");
        }
    }
}

/// Raw mode and the alternate screen, restored again should anything panic.
/// Panics if the terminal cannot be set up.
pub fn init() -> DefaultTerminal {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            previous(info);
        }));
    });
    let setup = || -> io::Result<DefaultTerminal> {
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Terminal::new(io::stdout(), size)
    };
    setup().expect("failed to initialize terminal")
}

pub fn restore() {
    // Raw mode first: it has more side effects than the alternate screen.
    let undo = || -> io::Result<()> {
        disable_raw_mode()?;
        execute!(io::stdout(), LeaveAlternateScreen)
    };
    if let Err(e) = undo() {
        // Not eprintln!, which panics when the terminal is gone.
        let _ = writeln!(io::stderr(), "Failed to restore terminal: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::widgets::Paragraph;

    #[test]
    fn only_changes_are_written() {
        let mut out = Vec::new();
        let mut terminal = Terminal::new(&mut out, || Ok((5, 1))).unwrap();
        for text in ["abc", "abd"] {
            terminal
                .draw(|f| f.render_widget(Paragraph::new(text), f.area()))
                .unwrap();
        }
        drop(terminal);
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("\x1b[1;1Habc"));
        assert!(out.contains("\x1b[1;3Hd"));
    }
}
