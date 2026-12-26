//! Keys, mouse and resizes.

use std::collections::VecDeque;
use std::io;
use std::ops::{BitOr, BitOrAssign};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::parse::{Parsed, Parser};
use super::{Command, sys};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Key(KeyEvent),
    Mouse(MouseEvent),
    /// The new size in (columns, rows).
    Resize(u16, u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
    pub kind: KeyEventKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Backspace,
    Enter,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Tab,
    BackTab,
    Delete,
    Insert,
    F(u8),
    Char(char),
    Esc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEventKind {
    Press,
    Repeat,
    Release,
}

/// A set of held modifier keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyModifiers(u8);

impl KeyModifiers {
    // The bit order of the xterm and kitty modifier parameter.
    pub const NONE: Self = Self(0);
    pub const SHIFT: Self = Self(1);
    pub const ALT: Self = Self(2);
    pub const CONTROL: Self = Self(4);

    /// From a modifier parameter, which is one more than the bits it carries:
    /// shift, alt, control, super, hyper, meta.
    pub(super) fn from_parameter(parameter: u8) -> Self {
        Self(parameter.saturating_sub(1) & 0x3f)
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

impl BitOr for KeyModifiers {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for KeyModifiers {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseEventKind,
    pub column: u16,
    pub row: u16,
    pub modifiers: KeyModifiers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEventKind {
    Down(MouseButton),
    Up(MouseButton),
    Drag(MouseButton),
    Moved,
    ScrollDown,
    ScrollUp,
    ScrollLeft,
    ScrollRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Report presses, drags, motion and the wheel, in SGR coordinates where the
/// terminal knows them (rxvt's where it does not).
pub struct EnableMouseCapture;

impl Command for EnableMouseCapture {
    fn write_ansi(&self, w: &mut dyn io::Write) -> io::Result<()> {
        sys::screen_set(sys::MOUSE, true);
        w.write_all(b"\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1015h\x1b[?1006h")
    }
}

pub struct DisableMouseCapture;

impl Command for DisableMouseCapture {
    fn write_ansi(&self, w: &mut dyn io::Write) -> io::Result<()> {
        sys::screen_set(sys::MOUSE, false);
        w.write_all(sys::MOUSE_OFF)
    }
}

/// One read's worth. A larger burst is taken in several.
const CHUNK: usize = 1024;

/// How long an unterminated query reply may swallow input. A terminal sends a
/// reply in one go, so silence means the terminator is not coming.
const REPLY_GRACE: Duration = Duration::from_secs(1);

/// How long a read that ends where a sequence may begin waits for the rest.
/// Too short to notice on the Esc key.
const ESC_GRACE: Duration = Duration::from_millis(10);

struct Reader {
    source: sys::Source,
    parser: Parser,
    queue: VecDeque<Event>,
    cursor: Option<(u16, u16)>,
    last_input: Instant,
}

impl Reader {
    /// Wait once for input or a resize and queue what it means.
    fn fill(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        let mut chunk = [0u8; CHUNK];
        match self.source.wait(timeout, &mut chunk)? {
            sys::Woke::Nothing => {}
            sys::Woke::Resize => {
                let (columns, rows) = super::terminal::size()?;
                self.queue.push_back(Event::Resize(columns, rows));
            }
            sys::Woke::Input(n) => {
                if self.last_input.elapsed() > REPLY_GRACE {
                    self.parser.abandon_reply();
                }
                self.last_input = Instant::now();
                // Unless more is waiting, an ESC at the end is the Esc key. The
                // kernel hands a long burst over in pieces, and a sequence cut
                // there must not turn into key presses.
                let cut = matches!(chunk[..n], [.., 0x1b] | [.., 0x1b, b']' | b'P' | b'_']);
                let more = n == CHUNK || (cut && self.source.input_within(ESC_GRACE)?);
                let (queue, cursor) = (&mut self.queue, &mut self.cursor);
                self.parser.feed(
                    &chunk[..n],
                    more,
                    sys::is_raw(),
                    &mut |parsed| match parsed {
                        Parsed::Event(event) => queue.push_back(event),
                        Parsed::Cursor(column, row) => *cursor = Some((column, row)),
                    },
                );
            }
        }
        Ok(())
    }

    /// Wait until `done` holds or `timeout` has passed. `None` waits for good.
    fn wait_until(
        &mut self,
        timeout: Option<Duration>,
        done: impl Fn(&Self) -> bool,
    ) -> io::Result<bool> {
        let start = Instant::now();
        loop {
            if done(self) {
                return Ok(true);
            }
            self.fill(timeout.map(|t| t.saturating_sub(start.elapsed())))?;
            if done(self) {
                return Ok(true);
            }
            if timeout.is_some_and(|t| start.elapsed() >= t) {
                return Ok(false);
            }
        }
    }
}

/// The one reader: two would each get half of a sequence.
static READER: Mutex<Option<Reader>> = Mutex::new(None);

fn with_reader<T>(f: impl FnOnce(&mut Reader) -> io::Result<T>) -> io::Result<T> {
    let mut slot: MutexGuard<'_, Option<Reader>> =
        READER.lock().unwrap_or_else(PoisonError::into_inner);
    let reader = match &mut *slot {
        Some(reader) => reader,
        None => slot.insert(Reader {
            source: sys::Source::open()?,
            parser: Parser::default(),
            queue: VecDeque::new(),
            cursor: None,
            last_input: Instant::now(),
        }),
    };
    f(reader)
}

/// Whether [`read`] would return without waiting longer than `timeout`.
pub fn poll(timeout: Duration) -> io::Result<bool> {
    with_reader(|r| r.wait_until(Some(timeout), |r| !r.queue.is_empty()))
}

/// The next event, waiting for one if need be.
pub fn read() -> io::Result<Event> {
    with_reader(|r| {
        loop {
            if let Some(event) = r.queue.pop_front() {
                return Ok(event);
            }
            r.wait_until(None, |r| !r.queue.is_empty())?;
        }
    })
}
