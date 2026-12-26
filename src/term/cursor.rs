//! Cursor commands.

use std::io;

use super::{Command, sys};

/// Move to (column, row), both counted from zero.
pub struct MoveTo(pub u16, pub u16);

impl Command for MoveTo {
    fn write_ansi(&self, w: &mut dyn io::Write) -> io::Result<()> {
        // u32, so that the last column of a u16 does not overflow.
        write!(
            w,
            "\x1b[{};{}H",
            u32::from(self.1) + 1,
            u32::from(self.0) + 1
        )
    }
}

pub struct Hide;

impl Command for Hide {
    fn write_ansi(&self, w: &mut dyn io::Write) -> io::Result<()> {
        sys::screen_set(sys::CURSOR_HIDDEN, true);
        w.write_all(b"\x1b[?25l")
    }
}

pub struct Show;

impl Command for Show {
    fn write_ansi(&self, w: &mut dyn io::Write) -> io::Result<()> {
        sys::screen_set(sys::CURSOR_HIDDEN, false);
        w.write_all(b"\x1b[?25h")
    }
}
