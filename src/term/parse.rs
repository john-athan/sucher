//! Bytes from the terminal to events.
//!
//! The terminal is not to be trusted: a paste, a late reply to a query or a
//! file written to the tty all arrive here. So the buffer is bounded, nothing
//! recurses, and a reply never turns into key presses, which in the file
//! browser would be file operations.

use super::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use super::event::{MouseButton, MouseEvent, MouseEventKind};

const ESC: u8 = 0x1b;

/// The longest control sequence kept. Longer ones are skipped unread.
const MAX_CSI: usize = 256;

/// The longest reply string skipped before input is taken as keys again.
const MAX_REPLY: usize = 1 << 20;

const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Parsed {
    Event(Event),
    /// The reply to `ESC[6n`, as (column, row).
    Cursor(u16, u16),
}

/// Input that is consumed without being kept.
#[derive(Debug, Clone, Copy, Default)]
enum Skip {
    #[default]
    Nothing,
    /// An overlong control sequence, up to its final byte.
    Csi,
    /// An OSC, DCS or APC reply, up to BEL or `ESC \`.
    Reply { seen: usize, escape: bool },
    /// Pasted text. sucher does not ask for bracketed paste and has no use for
    /// it, but a shell that left the mode on must not have the clipboard typed
    /// into the browser.
    Paste { matched: usize },
}

#[derive(Default)]
pub(super) struct Parser {
    buffer: Vec<u8>,
    skip: Skip,
}

/// What the buffered bytes amount to.
enum Step {
    /// The sequence is not complete.
    Need,
    Done(Option<Parsed>),
    /// Done, but the last byte belongs to what comes next.
    DoneBefore(Option<Parsed>),
    Skip(Skip),
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Parsed {
    Parsed::Event(Event::Key(KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
    }))
}

fn plain(code: KeyCode) -> Step {
    Step::Done(Some(key(code, KeyModifiers::NONE)))
}

impl Parser {
    /// Take one read. `more` says that further bytes are already waiting.
    pub(super) fn feed(
        &mut self,
        bytes: &[u8],
        more: bool,
        raw: bool,
        out: &mut impl FnMut(Parsed),
    ) {
        for (i, &byte) in bytes.iter().enumerate() {
            self.push(byte, more || i + 1 < bytes.len(), raw, out);
        }
    }

    /// Give up on a reply or overlong sequence whose end never came.
    pub(super) fn abandon_reply(&mut self) {
        if matches!(self.skip, Skip::Csi | Skip::Reply { .. }) {
            self.skip = Skip::Nothing;
        }
    }

    fn push(&mut self, byte: u8, more: bool, raw: bool, out: &mut impl FnMut(Parsed)) {
        match self.skip {
            Skip::Nothing => {}
            Skip::Csi => {
                if matches!(byte, 0x40..=0x7e) {
                    self.skip = Skip::Nothing;
                    return;
                }
                if byte != ESC {
                    return;
                }
                self.skip = Skip::Nothing;
            }
            Skip::Reply { seen, escape } => {
                if escape && byte != b'\\' {
                    // Not a terminator, so the reply was cut off and this ESC
                    // begins something new.
                    self.skip = Skip::Nothing;
                    self.push(ESC, true, raw, out);
                    // Cannot come back here: the reply is over.
                    self.push(byte, more, raw, out);
                    return;
                }
                // BEL, CAN and SUB end it too.
                let end = escape || matches!(byte, 0x07 | 0x18 | 0x1a) || seen >= MAX_REPLY;
                self.skip = if end {
                    Skip::Nothing
                } else {
                    Skip::Reply {
                        seen: seen + 1,
                        escape: byte == ESC,
                    }
                };
                return;
            }
            Skip::Paste { matched } => {
                let matched = if byte == PASTE_END[matched] {
                    matched + 1
                } else {
                    usize::from(byte == ESC)
                };
                self.skip = if matched == PASTE_END.len() {
                    Skip::Nothing
                } else {
                    Skip::Paste { matched }
                };
                return;
            }
        }
        self.buffer.push(byte);
        match step(&self.buffer, more, raw) {
            Step::Need => {}
            Step::Done(parsed) => {
                self.buffer.clear();
                parsed.into_iter().for_each(out);
            }
            Step::DoneBefore(parsed) => {
                self.buffer.clear();
                parsed.into_iter().for_each(&mut *out);
                // Terminates: a buffer of one byte never asks for this.
                self.push(byte, more, raw, out);
            }
            Step::Skip(skip) => {
                self.buffer.clear();
                self.skip = skip;
            }
        }
    }
}

fn step(buffer: &[u8], more: bool, raw: bool) -> Step {
    match buffer {
        [] => Step::Need,
        // A lone ESC is the Esc key unless more is already on its way.
        [ESC] if more => Step::Need,
        [ESC] | [ESC, ESC] => plain(KeyCode::Esc),
        [ESC, b'O'] => Step::Need,
        [ESC, b'O', last, ..] => ss3(*last),
        [ESC, b'['] => Step::Need,
        [ESC, b'[', ..] => csi(buffer),
        // Also Alt+], Alt+P and Alt+_. A reply is told apart by what follows at
        // once: OSC by its number, DCS by its parameters, APC by the G of the
        // kitty graphics protocol.
        [ESC, b']' | b'P' | b'_'] if more => Step::Need,
        [ESC, b']', b'0'..=b'9'] | [ESC, b'_', b'G'] => Step::Skip(Skip::Reply {
            seen: 0,
            escape: false,
        }),
        [ESC, b'P', b'0'..=b'9' | b'>' | b'!' | b'$' | b'+' | b'|'] => Step::Skip(Skip::Reply {
            seen: 0,
            escape: false,
        }),
        [ESC, intro @ (b']' | b'P' | b'_'), _] => match ground(&[*intro], raw) {
            Step::Done(parsed) => Step::DoneBefore(parsed.map(alt)),
            other => other,
        },
        [ESC, rest @ ..] => match ground(rest, raw) {
            Step::Done(Some(parsed)) => Step::Done(Some(alt(parsed))),
            other => other,
        },
        _ => ground(buffer, raw),
    }
}

/// The same key with Alt held: that is what ESC before a key means.
fn alt(parsed: Parsed) -> Parsed {
    match parsed {
        Parsed::Event(Event::Key(mut event)) => {
            event.modifiers |= KeyModifiers::ALT;
            Parsed::Event(Event::Key(event))
        }
        other => other,
    }
}

/// A key that is not an escape sequence: a control byte or one UTF-8 character.
fn ground(bytes: &[u8], raw: bool) -> Step {
    let control = |c: u8| Step::Done(Some(key(KeyCode::Char(c as char), KeyModifiers::CONTROL)));
    match bytes[0] {
        b'\r' => plain(KeyCode::Enter),
        // In raw mode Enter is \r, which leaves \n to mean Ctrl+J.
        b'\n' if !raw => plain(KeyCode::Enter),
        b'\t' => plain(KeyCode::Tab),
        0x7f => plain(KeyCode::Backspace),
        c @ 0x01..=0x1a => control(c - 0x01 + b'a'),
        c @ 0x1c..=0x1f => control(c - 0x1c + b'4'),
        0 => control(b' '),
        _ => match std::str::from_utf8(bytes) {
            Ok(text) => match text.chars().next() {
                Some(c) => {
                    let modifiers = if c.is_uppercase() {
                        KeyModifiers::SHIFT
                    } else {
                        KeyModifiers::NONE
                    };
                    Step::Done(Some(key(KeyCode::Char(c), modifiers)))
                }
                None => Step::Done(None),
            },
            Err(e) if e.error_len().is_none() => Step::Need,
            Err(_) if bytes.len() > 1 && bytes.last() == Some(&ESC) => Step::DoneBefore(None),
            Err(_) => Step::Done(None),
        },
    }
}

/// `ESC O x`: arrows in application mode and F1 to F4.
fn ss3(last: u8) -> Step {
    match last {
        b'A' => plain(KeyCode::Up),
        b'B' => plain(KeyCode::Down),
        b'C' => plain(KeyCode::Right),
        b'D' => plain(KeyCode::Left),
        b'H' => plain(KeyCode::Home),
        b'F' => plain(KeyCode::End),
        b'P'..=b'S' => plain(KeyCode::F(1 + last - b'P')),
        ESC => Step::DoneBefore(None),
        _ => Step::Done(None),
    }
}

/// `ESC [ parameters final`.
fn csi(buffer: &[u8]) -> Step {
    match buffer[2..] {
        [] => Step::Need,
        // The Linux console's F1 to F5: ESC [ [ A.
        [b'['] => Step::Need,
        [b'[', c @ b'A'..=b'E', ..] => plain(KeyCode::F(1 + c - b'A')),
        [b'[', c, ..] => bad(c),
        // X10 mouse: three bytes of any value follow.
        [b'M', button, column, row] => Step::Done(x10_mouse(button, column, row)),
        [b'M', ..] => Step::Need,
        [ref parameters @ .., last] => match last {
            0x40..=0x7e if parameters.is_empty() => Step::Done(bare(last)),
            0x40..=0x7e => sequence(parameters, last),
            0x20..=0x3f if buffer.len() > MAX_CSI => Step::Skip(Skip::Csi),
            0x20..=0x3f => Step::Need,
            _ => bad(last),
        },
    }
}

/// A byte no control sequence contains. An ESC there starts the next one.
fn bad(byte: u8) -> Step {
    if byte == ESC {
        Step::DoneBefore(None)
    } else {
        Step::Done(None)
    }
}

/// A control sequence without parameters.
fn bare(last: u8) -> Option<Parsed> {
    let code = match last {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        b'Z' => return Some(key(KeyCode::BackTab, KeyModifiers::SHIFT)),
        // F3 has no bare form: CSI R is the cursor position report.
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'S' => KeyCode::F(4),
        // Focus changes among them, which sucher does not use.
        _ => return None,
    };
    Some(key(code, KeyModifiers::NONE))
}

/// A complete control sequence with parameters.
fn sequence(parameters: &[u8], last: u8) -> Step {
    let Ok(text) = std::str::from_utf8(parameters) else {
        return Step::Done(None);
    };
    Step::Done(match parameters[0] {
        b'<' if matches!(last, b'M' | b'm') => sgr_mouse(&text[1..], last == b'm'),
        // `?`, `>` and `=` mark replies to queries, never keys.
        b';' => modified_key(text, last),
        b'0'..=b'9' => match last {
            b'~' if text == "200" => return Step::Skip(Skip::Paste { matched: 0 }),
            b'~' => special_key(text),
            b'u' => unicode_key(text),
            b'M' => rxvt_mouse(text),
            b'R' => cursor_report(text),
            _ => modified_key(text, last),
        },
        _ => None,
    })
}

/// `modifiers[:event type]`
fn modifier_and_kind(part: Option<&str>) -> Option<(u8, KeyEventKind)> {
    let mut parts = part?.split(':');
    let modifiers = parts.next()?.parse().ok()?;
    let kind = match parts.next().and_then(|k| k.parse::<u8>().ok()) {
        Some(2) => KeyEventKind::Repeat,
        Some(3) => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    };
    Some((modifiers, kind))
}

/// `ESC [ 1 ; modifiers A`, and the older `ESC [ modifier A`.
fn modified_key(text: &str, last: u8) -> Option<Parsed> {
    let (modifiers, kind) = match modifier_and_kind(text.split(';').nth(1)) {
        Some(found) => found,
        None => {
            let digit = char::from(*text.as_bytes().last()?).to_digit(10)?;
            (digit as u8, KeyEventKind::Press)
        }
    };
    let code = match last {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'F' => KeyCode::End,
        b'H' => KeyCode::Home,
        b'P'..=b'S' => KeyCode::F(1 + last - b'P'),
        _ => return None,
    };
    Some(Parsed::Event(Event::Key(KeyEvent {
        code,
        modifiers: KeyModifiers::from_parameter(modifiers),
        kind,
    })))
}

/// `ESC [ number ; modifiers ~`
fn special_key(text: &str) -> Option<Parsed> {
    let mut parts = text.split(';');
    let number: u8 = parts.next()?.parse().ok()?;
    let (modifiers, kind) = modifier_and_kind(parts.next()).unwrap_or((1, KeyEventKind::Press));
    let code = match number {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        11..=15 => KeyCode::F(number - 10),
        17..=21 => KeyCode::F(number - 11),
        23..=26 => KeyCode::F(number - 12),
        28..=29 => KeyCode::F(number - 15),
        31..=34 => KeyCode::F(number - 17),
        _ => return None,
    };
    Some(Parsed::Event(Event::Key(KeyEvent {
        code,
        modifiers: KeyModifiers::from_parameter(modifiers),
        kind,
    })))
}

/// `ESC [ codepoint[:shifted] ; modifiers u`, as sent by tmux's extended keys
/// and the kitty protocol.
fn unicode_key(text: &str) -> Option<Parsed> {
    let mut parts = text.split(';');
    let mut codepoints = parts.next()?.split(':');
    let codepoint: u32 = codepoints.next()?.parse().ok()?;
    let (parameter, kind) = modifier_and_kind(parts.next()).unwrap_or((1, KeyEventKind::Press));
    let mut modifiers = KeyModifiers::from_parameter(parameter);
    let mut code = match codepoint {
        // The private use area the kitty protocol gives to the keypad, the
        // function keys above F12, and keys sucher has no name for (locks,
        // media, the modifiers themselves).
        57399..=57408 => KeyCode::Char(char::from(b'0' + (codepoint - 57399) as u8)),
        57409..=57416 => [
            KeyCode::Char('.'),
            KeyCode::Char('/'),
            KeyCode::Char('*'),
            KeyCode::Char('-'),
            KeyCode::Char('+'),
            KeyCode::Enter,
            KeyCode::Char('='),
            KeyCode::Char(','),
        ][(codepoint - 57409) as usize],
        57417..=57426 => [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Insert,
            KeyCode::Delete,
        ][(codepoint - 57417) as usize],
        57376..=57398 => KeyCode::F(13 + (codepoint - 57376) as u8),
        57358..=57363 | 57427..=57454 => return None,
        _ => match char::from_u32(codepoint)? {
            '\x1b' => KeyCode::Esc,
            '\r' => KeyCode::Enter,
            '\t' if modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
            '\t' => KeyCode::Tab,
            '\x7f' => KeyCode::Backspace,
            c => KeyCode::Char(c),
        },
    };
    // With the shifted character given, it already says what Shift did.
    if modifiers.contains(KeyModifiers::SHIFT)
        && let Some(shifted) = codepoints
            .next()
            .and_then(|c| c.parse().ok())
            .and_then(char::from_u32)
    {
        code = KeyCode::Char(shifted);
        modifiers = KeyModifiers::from_parameter(((parameter - 1) & !1) + 1);
    }
    Some(Parsed::Event(Event::Key(KeyEvent {
        code,
        modifiers,
        kind,
    })))
}

/// `ESC [ row ; column R`
fn cursor_report(text: &str) -> Option<Parsed> {
    let mut parts = text.split(';');
    let row: u16 = parts.next()?.parse().ok()?;
    let column: u16 = parts.next()?.parse().ok()?;
    Some(Parsed::Cursor(
        column.saturating_sub(1),
        row.saturating_sub(1),
    ))
}

/// The button byte of every mouse encoding: two bits of button, shift, alt,
/// control, motion, then two more button bits.
fn mouse(button: u8, column: u16, row: u16, release: bool) -> Option<Parsed> {
    use MouseButton::{Left, Middle, Right};
    use MouseEventKind::{Down, Drag, Moved, ScrollDown, ScrollLeft, ScrollRight, ScrollUp, Up};
    let number = (button & 0x03) | ((button & 0xc0) >> 4);
    let moving = button & 0x20 != 0;
    let mut kind = match (number, moving) {
        (0, false) => Down(Left),
        (1, false) => Down(Middle),
        (2, false) => Down(Right),
        (0, true) => Drag(Left),
        (1, true) => Drag(Middle),
        (2, true) => Drag(Right),
        (3, false) => Up(Left),
        (3..=5, true) => Moved,
        (4, false) => ScrollUp,
        (5, false) => ScrollDown,
        (6, false) => ScrollLeft,
        (7, false) => ScrollRight,
        _ => return None,
    };
    if release && let Down(b) = kind {
        kind = Up(b);
    }
    let mut modifiers = KeyModifiers::NONE;
    for (bit, modifier) in [
        (0x04, KeyModifiers::SHIFT),
        (0x08, KeyModifiers::ALT),
        (0x10, KeyModifiers::CONTROL),
    ] {
        if button & bit != 0 {
            modifiers |= modifier;
        }
    }
    Some(Parsed::Event(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    })))
}

/// Coordinates are sent counted from one.
fn coordinates<'a>(parts: &mut impl Iterator<Item = &'a str>) -> Option<(u16, u16)> {
    let column: u16 = parts.next()?.parse().ok()?;
    let row: u16 = parts.next()?.parse().ok()?;
    Some((column.saturating_sub(1), row.saturating_sub(1)))
}

fn sgr_mouse(text: &str, release: bool) -> Option<Parsed> {
    let mut parts = text.split(';');
    let button = parts.next()?.parse().ok()?;
    let (column, row) = coordinates(&mut parts)?;
    mouse(button, column, row, release)
}

fn rxvt_mouse(text: &str) -> Option<Parsed> {
    let mut parts = text.split(';');
    let button = parts.next()?.parse::<u8>().ok()?.checked_sub(32)?;
    let (column, row) = coordinates(&mut parts)?;
    mouse(button, column, row, false)
}

fn x10_mouse(button: u8, column: u8, row: u8) -> Option<Parsed> {
    let at = |b: u8| u16::from(b.saturating_sub(33));
    mouse(button.checked_sub(32)?, at(column), at(row), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(reads: &[&[u8]]) -> Vec<Parsed> {
        let mut parser = Parser::default();
        let mut out = Vec::new();
        for read in reads {
            parser.feed(read, false, true, &mut |p| out.push(p));
            assert!(parser.buffer.len() <= MAX_CSI + 1);
        }
        out
    }

    fn codes(bytes: &[u8]) -> Vec<(KeyCode, KeyModifiers)> {
        parse(&[bytes])
            .into_iter()
            .map(|p| match p {
                Parsed::Event(Event::Key(k)) => (k.code, k.modifiers),
                other => panic!("not a key: {other:?}"),
            })
            .collect()
    }

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;

    #[test]
    fn legacy_keys() {
        use KeyCode::*;
        assert_eq!(codes(b"q"), [(Char('q'), NONE)]);
        assert_eq!(codes(b"G"), [(Char('G'), SHIFT)]);
        assert_eq!(codes("\u{e9}".as_bytes()), [(Char('\u{e9}'), NONE)]);
        assert_eq!(
            codes(b"\x01\r\t\x7f"),
            [
                (Char('a'), CTRL),
                (Enter, NONE),
                (Tab, NONE),
                (Backspace, NONE)
            ]
        );
        assert_eq!(
            codes(b"\x1b[A\x1bOB\x1b[Z"),
            [(Up, NONE), (Down, NONE), (BackTab, SHIFT)]
        );
        assert_eq!(
            codes(b"\x1b[5~\x1b[3;5~\x1b[1;2C"),
            [(PageUp, NONE), (Delete, CTRL), (Right, SHIFT)]
        );
        assert_eq!(
            codes(b"\x1bx\x1b\x01\x1b]"),
            [(Char('x'), ALT), (Char('a'), ALT | CTRL), (Char(']'), ALT)]
        );
        assert_eq!(
            codes(b"\x1b[97;5u\x1b[57414u"),
            [(Char('a'), CTRL), (Enter, NONE)]
        );
    }

    #[test]
    fn esc_alone_and_split() {
        assert_eq!(codes(b"\x1b"), [(KeyCode::Esc, NONE)]);
        assert_eq!(codes(b"\x1b\x1b"), [(KeyCode::Esc, NONE)]);
        // A sequence split across two reads is still one key.
        let split = parse(&[b"\x1b[1;", b"5A"]);
        assert_eq!(split, [key(KeyCode::Up, CTRL)]);
        assert_eq!(
            parse(&[b"\xc3", b"\xa9"]),
            [key(KeyCode::Char('\u{e9}'), NONE)]
        );
    }

    #[test]
    fn mouse_encodings() {
        let at = |kind, column, row| {
            Parsed::Event(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: NONE,
            }))
        };
        use MouseButton::Left;
        assert_eq!(
            parse(&[b"\x1b[<0;10;3M\x1b[<0;10;3m\x1b[<65;1;1M\x1b[32;5;6M\x1b[M !!"]),
            [
                at(MouseEventKind::Down(Left), 9, 2),
                at(MouseEventKind::Up(Left), 9, 2),
                at(MouseEventKind::ScrollDown, 0, 0),
                at(MouseEventKind::Down(Left), 4, 5),
                at(MouseEventKind::Down(Left), 0, 0),
            ]
        );
        // Coordinates below one must not wrap or panic.
        parse(&[b"\x1b[<0;0;0M\x1b[M \0\0"]);
    }

    #[test]
    fn replies_are_not_keys() {
        let replies: &[&[u8]] = &[
            b"\x1b]11;rgb:1a1a/1b1b/2626\x07",
            b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\",
            b"\x1b_Gi=31;OK\x1b\\",
            b"\x1bP>|WezTerm 2024\x1b\\",
            b"\x1bP1+r544e=787465726d\x1b\\",
            b"\x1b[?62;4;22c",
            b"\x1b[>1;4000;19c",
            b"\x1b[?2026;2$y",
            b"\x1b[?1u",
            b"\x1b[6;16;8t",
            b"\x1b[0n",
            b"\x1b[I",
            b"\x1b[O",
            b"\x1b[200~rm -rf\r\x1b[31m\x1b[201~",
        ];
        for reply in replies {
            assert_eq!(parse(&[reply]), [], "{reply:?}");
            // And whatever follows is read normally.
            let mut followed = reply.to_vec();
            followed.push(b'q');
            assert_eq!(codes(&followed), [(KeyCode::Char('q'), NONE)], "{reply:?}");
            // Split anywhere past the introducer, the same holds.
            for cut in 3..reply.len() {
                assert_eq!(
                    parse(&[&reply[..cut], &reply[cut..]]),
                    [],
                    "{reply:?} at {cut}"
                );
            }
        }
        assert_eq!(parse(&[b"\x1b[12;40R"]), [Parsed::Cursor(39, 11)]);
    }

    #[test]
    fn a_cut_off_reply_does_not_eat_the_next_sequence() {
        assert_eq!(parse(&[b"\x1b]11;rgb:\x1b[A"]), [key(KeyCode::Up, NONE)]);
        let mut parser = Parser::default();
        let mut out = Vec::new();
        parser.feed(b"\x1b]11;rgb", false, true, &mut |p| out.push(p));
        parser.abandon_reply();
        parser.feed(b"q", false, true, &mut |p| out.push(p));
        assert_eq!(out, [key(KeyCode::Char('q'), NONE)]);
    }

    /// xorshift, so that a failure repeats.
    fn random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    fn noise_neither_panics_nor_grows() {
        let pieces: &[&[u8]] = &[
            b"\x1b", b"[", b"]", b"P", b"_", b"O", b";", b":", b"?", b"<", b"0", b"1", b"9",
            b"200~", b"M", b"m", b"u", b"~", b"R", b"\x07", b"\\", b"\x00", b"\xff", b"\xc3",
            b"\x80", b"G", b"65535", b"57414",
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..20_000 {
            let mut input = Vec::new();
            for _ in 0..random(&mut state) % 40 {
                if random(&mut state).is_multiple_of(8) {
                    input.push(random(&mut state) as u8);
                } else {
                    let i = random(&mut state) as usize % pieces.len();
                    input.extend_from_slice(pieces[i]);
                }
            }
            let cut = random(&mut state) as usize % (input.len() + 1);
            parse(&[&input[..cut], &input[cut..]]);
        }
        // Endless sequences.
        for start in [&b"\x1b["[..], b"\x1b]0", b"\x1b[200~", b"\x1b_G"] {
            let mut input = start.to_vec();
            input.resize(3 * MAX_REPLY, b'1');
            parse(&[&input]);
        }
    }
}
