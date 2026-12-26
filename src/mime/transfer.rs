//! Content-Transfer-Encoding and the two encodings of RFC 2047 words.

use super::charset::sextet;
use std::borrow::Cow;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Encoding {
    /// 7bit, 8bit, binary, absent or unknown: the body is taken as written.
    #[default]
    None,
    Base64,
    QuotedPrintable,
}

impl Encoding {
    pub(super) fn parse(value: &[u8]) -> Encoding {
        let token = value.split(|&b| b == b'(').next().unwrap_or_default();
        let token = token.trim_ascii();
        if token.eq_ignore_ascii_case(b"base64") {
            Encoding::Base64
        } else if token.eq_ignore_ascii_case(b"quoted-printable") {
            Encoding::QuotedPrintable
        } else {
            Encoding::None
        }
    }

    pub(super) fn decode(self, body: &[u8]) -> Cow<'_, [u8]> {
        match self {
            Encoding::None => Cow::Borrowed(body),
            Encoding::Base64 => {
                let mut out = Vec::with_capacity(body.len() / 4 * 3 + 3);
                base64(body, |b| out.push(b));
                Cow::Owned(out)
            }
            Encoding::QuotedPrintable => Cow::Owned(quoted_printable(body)),
        }
    }

    pub(super) fn decoded_len(self, body: &[u8]) -> usize {
        match self {
            Encoding::Base64 => {
                let mut len = 0;
                base64(body, |_| len += 1);
                len
            }
            _ => self.decode(body).len(),
        }
    }
}

/// Best effort: bytes outside the alphabet are skipped, `=` closes a group.
fn base64(input: &[u8], mut push: impl FnMut(u8)) {
    let (mut word, mut pending) = (0u32, 0);
    let flush = |word: u32, pending: u8, push: &mut dyn FnMut(u8)| match pending {
        2 => push((word >> 4) as u8),
        3 => {
            push((word >> 10) as u8);
            push((word >> 2) as u8);
        }
        _ => {}
    };
    for &byte in input {
        if let Some(value) = sextet(byte) {
            word = (word << 6) | u32::from(value);
            pending += 1;
            if pending == 4 {
                let [_, a, b, c] = word.to_be_bytes();
                push(a);
                push(b);
                push(c);
                (word, pending) = (0, 0);
            }
        } else if byte == b'=' {
            flush(word, pending, &mut push);
            (word, pending) = (0, 0);
        }
    }
    flush(word, pending, &mut push);
}

fn hex_pair(after: &[u8]) -> Option<u8> {
    let &[high, low, ..] = after else {
        return None;
    };
    Some((char::from(high).to_digit(16)? * 16 + char::from(low).to_digit(16)?) as u8)
}

fn is_blank(byte: u8) -> bool {
    byte == b' ' || byte == b'\t'
}

/// RFC 2045 6.7, lenient: a bad escape stays as written, blanks before a line
/// break go, a lone CR is dropped.
fn quoted_printable(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    // Blanks at the end of `out` that were written literally.
    let mut blanks = 0;
    let mut rest = input;
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        match byte {
            b'=' => {
                if let Some(value) = hex_pair(after) {
                    out.push(value);
                    rest = &after[2..];
                } else if let Some(skip) = soft_break(after) {
                    rest = &after[skip..];
                } else {
                    out.push(b'=');
                    if let Some(&next) = after.first().filter(|&&b| b != b'\r') {
                        out.push(next);
                    }
                    rest = after.get(1..).unwrap_or_default();
                }
                blanks = 0;
            }
            b'\r' if after.first() == Some(&b'\n') => {
                out.truncate(out.len() - blanks);
                out.extend_from_slice(b"\r\n");
                rest = &after[1..];
                blanks = 0;
            }
            b'\n' => {
                out.truncate(out.len() - blanks);
                out.push(b'\n');
                blanks = 0;
            }
            b'\r' => {}
            _ => {
                // The whole run of ordinary bytes at once.
                let len = after
                    .iter()
                    .position(|&b| matches!(b, b'=' | b'\r' | b'\n'))
                    .unwrap_or(after.len());
                let start = out.len();
                out.push(byte);
                out.extend_from_slice(&after[..len]);
                rest = &after[len..];
                let written = out.len() - start;
                let trailing = out[start..]
                    .iter()
                    .rev()
                    .take_while(|&&b| is_blank(b))
                    .count();
                blanks = if trailing == written {
                    blanks + trailing
                } else {
                    trailing
                };
            }
        }
    }
    out.truncate(out.len() - blanks);
    out
}

/// How much of `after` (what follows a `=`) a soft line break takes.
fn soft_break(after: &[u8]) -> Option<usize> {
    let blanks = after.iter().take_while(|&&b| is_blank(b)).count();
    match &after[blanks..] {
        [] => Some(blanks),
        [b'\n', ..] => Some(blanks + 1),
        [b'\r', b'\n', ..] => Some(blanks + 2),
        _ => None,
    }
}

/// The payload of a `Q` word; None when an escape is broken.
pub(super) fn q_word(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    let mut rest = input;
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        match byte {
            b'=' => {
                out.push(hex_pair(after)?);
                rest = &after[2..];
            }
            b'_' => out.push(b' '),
            b'\r' => {}
            b'\n' => {
                let blanks = after.iter().take_while(|&&b| is_blank(b)).count();
                rest = &after[blanks..];
            }
            _ => out.push(byte),
        }
    }
    Some(out)
}

/// The payload of a `B` word; None when it holds anything but base64 and space.
pub(super) fn b_word(input: &[u8]) -> Option<Vec<u8>> {
    let space = |b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0B | 0x0C);
    if !input
        .iter()
        .all(|&b| sextet(b).is_some() || b == b'=' || space(b))
    {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() / 4 * 3 + 3);
    base64(input, |b| out.push(b));
    Some(out)
}
