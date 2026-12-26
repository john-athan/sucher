//! Raw mode, the screen, and putting both back.

use std::io;

use super::{Command, sys};

pub fn is_raw() -> bool {
    sys::is_raw()
}

/// Pass input through byte by byte, without echo or signals. Calling it twice is
/// harmless; the mode from before the first call is the one restored.
pub fn enable_raw_mode() -> io::Result<()> {
    sys::enable_raw_mode()
}

pub fn disable_raw_mode() -> io::Result<()> {
    sys::disable_raw_mode()
}

/// Cells, and pixels where the terminal reports them (else zero).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSize {
    pub rows: u16,
    pub columns: u16,
    pub width: u16,
    pub height: u16,
}

pub fn window_size() -> io::Result<WindowSize> {
    sys::window_size()
}

/// (columns, rows).
pub fn size() -> io::Result<(u16, u16)> {
    window_size().map(|s| (s.columns, s.rows))
}

pub struct EnterAlternateScreen;

impl Command for EnterAlternateScreen {
    fn write_ansi(&self, w: &mut dyn io::Write) -> io::Result<()> {
        sys::screen_set(sys::ALTERNATE, true);
        w.write_all(b"\x1b[?1049h")
    }
}

pub struct LeaveAlternateScreen;

impl Command for LeaveAlternateScreen {
    fn write_ansi(&self, w: &mut dyn io::Write) -> io::Result<()> {
        sys::screen_set(sys::ALTERNATE, false);
        w.write_all(b"\x1b[?1049l")
    }
}
