// Which protocol and which cell size. The terminal's own answers count most,
// environment variables only fill in, since they go stale inside tmux.

use super::{Picker, Protocol, tty};
use std::env;
use std::io;
use std::process::{Command, Stdio};
use std::time::Duration;

/// A terminal that never answers must not hang the start.
const TIMEOUT: Duration = Duration::from_millis(2000);
/// Without any answer: half blocks, which only need a plausible 1:2 cell.
const DEFAULT_FONT: (u16, u16) = (10, 20);
/// A cell larger than this is a garbled reply, and would size huge canvases.
const MAX_CELL: u16 = 256;
/// Real replies are a few dozen bytes; anything longer is dropped.
const MAX_REPLY: usize = 256;

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

fn set(env: Env, name: &str) -> bool {
    env(name).is_some_and(|value| !value.is_empty())
}

fn in_tmux(env: Env) -> bool {
    env("TERM").is_some_and(|term| term.starts_with("tmux"))
        || env("TERM_PROGRAM").is_some_and(|program| program == "tmux")
}

/// Terminals that take the iTerm2 image sequence but do not say so.
fn iterm2_hint(env: Env) -> bool {
    const PROGRAMS: [&str; 9] = [
        "iTerm",
        "WezTerm",
        "mintty",
        "vscode",
        "Tabby",
        "Hyper",
        "rio",
        "Bobcat",
        "WarpTerminal",
    ];
    env("TERM_PROGRAM").is_some_and(|value| PROGRAMS.iter().any(|p| value.contains(p)))
        || env("LC_TERMINAL").is_some_and(|value| value.contains("iTerm"))
}

/// The questions, ending in a status request that every terminal answers, so
/// that the reader knows when to stop.
fn query(env: Env, tmux: bool) -> String {
    let (start, escape, end) = super::encode::wrapping(tmux);
    // WezTerm and Konsole answer yes to kitty or sixel but draw them badly or
    // not at all, so they are not asked.
    let ask_graphics = !set(env, "WEZTERM_EXECUTABLE") && !set(env, "KONSOLE_VERSION");
    let mut query = start.to_string();
    if ask_graphics {
        // A one pixel kitty query and the device attributes (4 means sixel).
        query += &format!("{escape}_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA{escape}\\{escape}[c");
    }
    // Cell size in pixels, then device status.
    query += &format!("{escape}[16t{escape}[5n{end}");
    query
}

#[derive(Default, Debug, PartialEq)]
struct Replies {
    kitty: bool,
    sixel: bool,
    cell: Option<(u16, u16)>,
}

#[derive(Default)]
struct Parser {
    data: Vec<u8>,
    state: State,
    replies: Replies,
}

#[derive(Default, PartialEq)]
enum State {
    #[default]
    Start,
    Csi,
    Osc,
    Kitty,
}

impl Parser {
    /// Takes one byte; true once the status reply arrived.
    fn push(&mut self, byte: u8) -> bool {
        match self.state {
            State::Start => {
                if byte == 0x1b {
                    self.restart();
                    return false;
                }
                if self.data == b"_Gi=31" && byte == b';' {
                    self.state = State::Kitty;
                } else if self.data == b"[" {
                    self.state = State::Csi;
                } else if self.data == b"]" {
                    self.state = State::Osc;
                }
                self.data.push(byte);
            }
            State::Csi => {
                if self.data == b"[0" && byte == b'n' {
                    self.restart();
                    return true;
                }
                match byte {
                    b'c' if self.data.starts_with(b"[?") => {
                        self.replies.sixel |=
                            self.data[2..].split(|&b| b == b';').any(|c| c == b"4");
                        self.restart();
                    }
                    b't' => {
                        if let Some(cell) = cell_size(&self.data) {
                            self.replies.cell = Some(cell);
                        }
                        self.restart();
                    }
                    b'R' | 0x1b => self.restart(),
                    _ => self.data.push(byte),
                }
            }
            // Nothing asks for one; it is only skipped.
            State::Osc => {
                self.data.push(byte);
                if byte == 7 || self.data.ends_with(b"\x1b\\") {
                    self.restart();
                }
            }
            State::Kitty => {
                if byte == b'\\' {
                    self.replies.kitty |= self.data == b"_Gi=31;OK\x1b";
                    self.restart();
                } else {
                    self.data.push(byte);
                }
            }
        }
        if self.data.len() > MAX_REPLY {
            self.restart();
        }
        false
    }

    fn restart(&mut self) {
        self.data.clear();
        self.state = State::Start;
    }
}

/// `[6;height;width` as width and height.
fn cell_size(data: &[u8]) -> Option<(u16, u16)> {
    let mut fields = std::str::from_utf8(data).ok()?.split(';');
    let (_, height, width) = (fields.next()?, fields.next()?, fields.next()?);
    if fields.next().is_some() {
        return None;
    }
    let cell = (width.parse().ok()?, height.parse().ok()?);
    let sane = |v: u16| (1..=MAX_CELL).contains(&v);
    (sane(cell.0) && sane(cell.1)).then_some(cell)
}

/// `replies` is `None` when the terminal stayed silent.
fn decide(env: Env, tmux: bool, replies: Option<Replies>, fallback: Option<(u16, u16)>) -> Picker {
    let font = replies.as_ref().and_then(|r| r.cell);
    let (Some(replies), Some(font)) = (replies, font) else {
        // Pixel protocols need the exact cell size; half blocks do not.
        let font = fallback.unwrap_or(DEFAULT_FONT);
        return Picker::new(Protocol::Halfblocks, font, tmux);
    };
    // Inside tmux the outer terminal is guessed from what it left behind.
    let outer_iterm2 = tmux && (set(env, "ITERM_SESSION_ID") || set(env, "WEZTERM_EXECUTABLE"));
    let protocol = if replies.kitty {
        Protocol::Kitty
    } else if replies.sixel {
        Protocol::Sixel
    } else if outer_iterm2 || iterm2_hint(env) {
        Protocol::Iterm2
    } else {
        Protocol::Halfblocks
    };
    Picker::new(protocol, font, tmux)
}

pub(super) fn from_query_stdio() -> io::Result<Picker> {
    let env: Env = &|name| env::var(name).ok();
    let tmux = in_tmux(env);
    if tmux {
        // Without passthrough tmux swallows every graphics sequence.
        let _ = Command::new("tmux")
            .args(["set", "-p", "allow-passthrough", "on"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let mut parser = Parser::default();
    let answered = tty::ask(query(env, tmux).as_bytes(), TIMEOUT, |byte| {
        parser.push(byte)
    })?;
    let replies = answered.then_some(parser.replies);
    Ok(decide(env, tmux, replies, tty::cell_size()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &[u8]) -> (bool, Replies) {
        let mut parser = Parser::default();
        let done = input.iter().any(|&b| parser.push(b));
        (done, parser.replies)
    }

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        }
    }

    const KITTY: &[u8] = b"\x1b_Gi=31;OK\x1b\\\x1b[?64;4c\x1b[6;18;9t\x1b[0n";

    #[test]
    fn reads_a_full_reply() {
        let expect = Replies {
            kitty: true,
            sixel: true,
            cell: Some((9, 18)),
        };
        assert_eq!(parse(KITTY), (true, expect));
    }

    #[test]
    fn ignores_garbage_refusals_and_silly_sizes() {
        let (done, replies) = parse(b"\x1bhonk\x1b[42\x1b\\\x1b_Gi=31;EINVAL\x1b\\\x1b[6;0;9t");
        assert!(!done);
        assert_eq!(replies, Replies::default());
        assert_eq!(parse(b"\x1b[6;60000;60000t").1.cell, None);
        assert!(!parse(b"\x1b[?14;24c").1.sixel);
        let (done, replies) = parse(b"\x1b]11;rgb:0/0/0\x07\x1b[?62;4;28c\x1b[0n");
        assert!(done && replies.sixel);
    }

    #[test]
    fn query_leaves_out_what_wezterm_lies_about() {
        let plain = query(&env_of(&[]), false);
        assert_eq!(
            plain,
            "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c\x1b[16t\x1b[5n"
        );
        let wez = query(&env_of(&[("WEZTERM_EXECUTABLE", "/w")]), false);
        assert_eq!(wez, "\x1b[16t\x1b[5n");
        let tmux = query(&env_of(&[("KONSOLE_VERSION", "1")]), true);
        assert_eq!(tmux, "\x1bPtmux;\x1b\x1b[16t\x1b\x1b[5n\x1b\\");
    }

    #[test]
    fn answers_beat_hints_and_silence_means_half_blocks() {
        let iterm = env_of(&[("TERM_PROGRAM", "iTerm.app")]);
        let of = |replies: Option<Replies>, env: Env, tmux| decide(env, tmux, replies, None);
        let cell = |kitty, sixel| {
            Some(Replies {
                kitty,
                sixel,
                cell: Some((9, 18)),
            })
        };
        assert_eq!(
            of(cell(true, true), &iterm, false).protocol,
            Protocol::Kitty
        );
        assert_eq!(
            of(cell(false, true), &iterm, false).protocol,
            Protocol::Sixel
        );
        assert_eq!(
            of(cell(false, false), &iterm, false).protocol,
            Protocol::Iterm2
        );
        let session = env_of(&[("ITERM_SESSION_ID", "w0")]);
        assert_eq!(
            of(cell(false, false), &session, true).protocol,
            Protocol::Iterm2
        );
        assert_eq!(
            of(cell(false, false), &session, false).protocol,
            Protocol::Halfblocks
        );
        let silent = decide(&iterm, false, None, Some((7, 15)));
        assert_eq!(silent, Picker::new(Protocol::Halfblocks, (7, 15), false));
        let no_cell = of(Some(Replies::default()), &iterm, false);
        assert_eq!(
            no_cell,
            Picker::new(Protocol::Halfblocks, DEFAULT_FONT, false)
        );
    }

    #[test]
    fn mutated_replies_never_panic_or_grow() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..20_000 {
            let mut input = KITTY.repeat(1 + next(3));
            for _ in 0..1 + next(8) {
                let at = next(input.len());
                match next(3) {
                    0 => input[at] ^= 1 << next(8),
                    1 => input.insert(at, b"\x1b[]_;?tcRn0\\\x07"[next(13)]),
                    _ => input.truncate(at + 1),
                }
            }
            let mut parser = Parser::default();
            for &byte in &input {
                parser.push(byte);
                assert!(parser.data.len() <= MAX_REPLY);
            }
        }
        let mut parser = Parser::default();
        for byte in b"\x1b["
            .iter()
            .copied()
            .chain(std::iter::repeat_n(b'1', 100_000))
        {
            parser.push(byte);
        }
        assert!(parser.data.len() <= MAX_REPLY);
    }
}
