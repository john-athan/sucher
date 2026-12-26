//! The terminal, spoken directly: raw mode, the input parser and the few escape
//! sequences sucher writes. Names follow crossterm's, so a call site reads the
//! same and only its path changes.

// Windows keeps crossterm: its console input is a different API altogether.
#[cfg(windows)]
pub use ::crossterm::{cursor, event, execute, queue, terminal};

#[cfg(not(windows))]
pub mod cursor;
#[cfg(not(windows))]
pub mod event;
#[cfg(not(windows))]
mod parse;
#[cfg(not(windows))]
mod sys;
#[cfg(not(windows))]
pub mod terminal;

#[cfg(not(windows))]
use std::io;

/// Something that is written to the terminal as bytes.
#[cfg(not(windows))]
pub trait Command {
    fn write_ansi(&self, w: &mut dyn io::Write) -> io::Result<()>;
}

/// Write commands without flushing. Stops at the first error.
#[cfg(not(windows))]
macro_rules! queue {
    ($writer:expr, $($command:expr),+ $(,)?) => {{
        let w: &mut dyn ::std::io::Write = &mut $writer;
        ::std::io::Result::Ok(())
            $(.and_then(|()| $crate::term::Command::write_ansi(&$command, &mut *w)))+
    }};
}

/// Write commands and flush, so they take effect now.
#[cfg(not(windows))]
macro_rules! execute {
    ($writer:expr, $($command:expr),+ $(,)?) => {{
        let w: &mut dyn ::std::io::Write = &mut $writer;
        $crate::term::queue!(*w, $($command),+).and_then(|()| w.flush())
    }};
}

#[cfg(not(windows))]
pub(crate) use execute;
#[cfg(not(windows))]
pub(crate) use queue;
