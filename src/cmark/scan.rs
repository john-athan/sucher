//! Recognisers shared by the block and the inline pass: entities, escapes, link
//! destinations and titles, raw HTML.

use super::entities::TABLE;
use std::collections::HashMap;
use std::sync::OnceLock;

fn entity(name: &str) -> Option<&'static str> {
    static MAP: OnceLock<HashMap<&'static str, String>> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        TABLE
            .split_ascii_whitespace()
            .filter_map(|pair| {
                let (name, hex) = pair.split_once(':')?;
                let value = hex
                    .split('+')
                    .filter_map(|h| u32::from_str_radix(h, 16).ok().and_then(char::from_u32))
                    .collect();
                Some((name, value))
            })
            .collect()
    });
    map.get(name).map(String::as_str)
}

/// Decodes the character reference at the start of `s` into `out` and returns
/// its length in bytes.
pub(super) fn reference(s: &str, out: &mut String) -> Option<usize> {
    let b = s.as_bytes();
    if b.first() != Some(&b'&') {
        return None;
    }
    if b.get(1) == Some(&b'#') {
        let hex = matches!(b.get(2), Some(b'x' | b'X'));
        let start = if hex { 3 } else { 2 };
        let radix = if hex { 16 } else { 10 };
        let digits = b[start.min(b.len())..]
            .iter()
            .take(8)
            .take_while(|c| (**c as char).is_digit(radix))
            .count();
        let most = if hex { 6 } else { 7 };
        if digits == 0 || digits > most || b.get(start + digits) != Some(&b';') {
            return None;
        }
        let n = u32::from_str_radix(&s[start..start + digits], radix).ok()?;
        let c = char::from_u32(n).filter(|&c| c != '\0');
        out.push(c.unwrap_or('\u{fffd}'));
        return Some(start + digits + 1);
    }
    let len = b[1..]
        .iter()
        .take(33)
        .take_while(|c| c.is_ascii_alphanumeric())
        .count();
    if b.get(1 + len) != Some(&b';') {
        return None;
    }
    out.push_str(entity(&s[1..1 + len])?);
    Some(len + 2)
}

/// Applies backslash escapes and character references, as destinations need.
pub(super) fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let (mut i, mut done) = (0, 0);
    while i < b.len() {
        if b[i] == b'\\' && b.get(i + 1).is_some_and(u8::is_ascii_punctuation) {
            out.push_str(&s[done..i]);
            done = i + 1;
            i += 2;
        } else if b[i] == b'&' {
            out.push_str(&s[done..i]);
            done = i;
            match reference(&s[i..], &mut out) {
                Some(n) => {
                    i += n;
                    done = i;
                }
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    out.push_str(&s[done..]);
    out
}

pub(super) fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Spaces, tabs and at most one line end.
pub(super) fn skip_space(b: &[u8], mut i: usize) -> usize {
    let mut newline = false;
    while let Some(&c) = b.get(i) {
        if c == b'\n' {
            if newline {
                break;
            }
            newline = true;
        } else if !is_space(c) {
            break;
        }
        i += 1;
    }
    i
}

/// A link destination at `i`: the raw text and the index behind it. `end` is
/// how far the scan looked, which the caller charges to its budget.
pub(super) fn destination<'a>(s: &'a str, i: usize, end: &mut usize) -> Option<(&'a str, usize)> {
    let b = s.as_bytes();
    let mut j = i;
    if b.get(i) == Some(&b'<') {
        j += 1;
        let found = loop {
            match b.get(j) {
                Some(b'>') => break Some((&s[i + 1..j], j + 1)),
                Some(b'\n' | b'<') | None => break None,
                Some(b'\\') if b.get(j + 1).is_some_and(u8::is_ascii_punctuation) => j += 2,
                Some(_) => j += 1,
            }
        };
        *end = j;
        return found;
    }
    let mut depth = 0usize;
    while let Some(&c) = b.get(j) {
        match c {
            b'\\' if b.get(j + 1).is_some_and(u8::is_ascii_punctuation) => j += 1,
            b'(' => {
                depth += 1;
                if depth > 32 {
                    break;
                }
            }
            b')' if depth == 0 => break,
            b')' => depth -= 1,
            c if is_space(c) || c.is_ascii_control() => break,
            _ => {}
        }
        j += 1;
    }
    *end = j;
    (depth == 0).then(|| (&s[i..j], j))
}

/// A quoted or parenthesised link title at `i`; returns the index behind it.
pub(super) fn title(s: &str, i: usize, end: &mut usize) -> Option<usize> {
    let b = s.as_bytes();
    let close = match b.get(i)? {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return None,
    };
    let mut j = i + 1;
    let mut blank = false;
    let found = loop {
        match b.get(j) {
            None => break None,
            Some(&c) if c == close => break Some(j + 1),
            Some(b'(') if close == b')' => break None,
            Some(b'\\') if b.get(j + 1).is_some_and(u8::is_ascii_punctuation) => j += 1,
            // a title may not contain a blank line
            Some(b'\n') if blank => break None,
            Some(b'\n') => blank = true,
            Some(&c) if !is_space(c) => blank = false,
            Some(_) => {}
        }
        j += 1;
    };
    *end = j;
    found
}

/// The key a reference label is stored under: white space collapsed, case
/// folded (upper after lower, so that the German sharp s meets "SS").
pub(super) fn label_key(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for word in label.split_ascii_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out.to_lowercase().to_uppercase()
}

/// `[label]` at the start of `s`: the label and the length including brackets.
pub(super) fn label(s: &str) -> Option<(&str, usize)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'[') {
        return None;
    }
    let mut j = 1;
    let mut chars = 0;
    while chars <= 999 {
        match b.get(j)? {
            b']' => return Some((&s[1..j], j + 1)),
            b'[' => return None,
            b'\\' if b.get(j + 1).is_some_and(u8::is_ascii_punctuation) => j += 1,
            _ => {}
        }
        // count characters, not bytes: continuation bytes are free
        chars += usize::from(b[j] & 0xc0 != 0x80);
        j += 1;
    }
    None
}

/// The length of an open or closing tag at the start of `s`. `end` as above.
pub(super) fn tag(s: &str, end: &mut usize) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 1;
    let found = 'scan: {
        if b.first() != Some(&b'<') {
            break 'scan None;
        }
        let closing = b.get(i) == Some(&b'/');
        i += usize::from(closing);
        if !b.get(i).is_some_and(u8::is_ascii_alphabetic) {
            break 'scan None;
        }
        while b
            .get(i)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'-')
        {
            i += 1;
        }
        loop {
            let after = skip_space(b, i);
            let spaced = after > i;
            i = after;
            match b.get(i) {
                Some(b'>') => break 'scan Some(i + 1),
                Some(b'/') if !closing && b.get(i + 1) == Some(&b'>') => break 'scan Some(i + 2),
                Some(&c)
                    if !closing
                        && spaced
                        && (c.is_ascii_alphabetic() || c == b'_' || c == b':') => {}
                _ => break 'scan None,
            }
            while b
                .get(i)
                .is_some_and(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(c))
            {
                i += 1;
            }
            let eq = skip_space(b, i);
            if b.get(eq) != Some(&b'=') {
                continue;
            }
            i = skip_space(b, eq + 1);
            match b.get(i) {
                Some(&q @ (b'"' | b'\'')) => {
                    i += 1;
                    while b.get(i).is_some_and(|&c| c != q) {
                        i += 1;
                    }
                    if i >= b.len() {
                        break 'scan None;
                    }
                    i += 1;
                }
                _ => {
                    let from = i;
                    while b
                        .get(i)
                        .is_some_and(|&c| !is_space(c) && !b"\"'=<>`".contains(&c))
                    {
                        i += 1;
                    }
                    if i == from {
                        break 'scan None;
                    }
                }
            }
        }
    };
    *end = i;
    found
}

/// `<scheme:...>` or `<user@host>`: the address and the length with brackets.
pub(super) fn autolink(s: &str) -> Option<(&str, usize)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'<') {
        return None;
    }
    let scheme = b[1..]
        .iter()
        .take(33)
        .take_while(|c| c.is_ascii_alphanumeric() || b"+.-".contains(c))
        .count();
    if (2..=32).contains(&scheme) && b[1].is_ascii_alphabetic() && b.get(1 + scheme) == Some(&b':')
    {
        let mut j = scheme + 2;
        while let Some(&c) = b.get(j) {
            match c {
                b'>' => return Some((&s[1..j], j + 1)),
                b'<' => break,
                c if c == b' ' || c.is_ascii_control() => break,
                _ => j += 1,
            }
        }
    }
    let local = b[1..]
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(c))
        .count();
    if local == 0 || b.get(1 + local) != Some(&b'@') {
        return None;
    }
    let mut j = local + 2;
    loop {
        let part = b[j..]
            .iter()
            .take(64)
            .take_while(|c| c.is_ascii_alphanumeric() || **c == b'-')
            .count();
        if part == 0 || part > 63 || b[j] == b'-' || b[j + part - 1] == b'-' {
            return None;
        }
        j += part;
        match b.get(j) {
            Some(b'.') => j += 1,
            Some(b'>') => return Some((&s[1..j], j + 1)),
            _ => return None,
        }
    }
}
