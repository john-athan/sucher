//! RFC 5322 dates, read as leniently as the parser this replaces: any word
//! order it accepted, comments, obsolete zone names. The result is shown as
//! written (with its own offset), never converted.

/// Widths of day, month, year, hour, minute, second and zone.
const WIDTHS: [u32; 7] = [2, 2, 4, 2, 2, 2, 4];
const MONTH: usize = 1;
const ZONE: usize = 6;

struct Scanner {
    slot: usize,
    parts: [u32; 7],
    widths: [u32; 7],
    letters: [u8; 3],
    letter_count: usize,
    west: bool,
    new_token: bool,
    seen_digit: bool,
}

impl Scanner {
    fn new() -> Scanner {
        Scanner {
            slot: 0,
            parts: [0; 7],
            widths: WIDTHS,
            letters: [0; 3],
            letter_count: 0,
            west: false,
            new_token: true,
            seen_digit: false,
        }
    }

    fn token_open(&self) -> bool {
        !self.new_token && self.seen_digit
    }

    fn digit(&mut self, digit: u8) {
        if let Some(&width) = self.widths.get(self.slot)
            && width > 0
        {
            self.widths[self.slot] = width - 1;
            self.parts[self.slot] += u32::from(digit) * 10u32.pow(width - 1);
            self.seen_digit = true;
        }
        self.new_token = false;
    }

    fn close(&mut self) {
        if let Some(&width) = self.widths.get(self.slot)
            && width > 0
        {
            self.parts[self.slot] /= 10u32.pow(width);
        }
        self.slot += 1;
        self.new_token = true;
    }
}

/// The month named by the second and third letter alone, through the same
/// hash the replaced parser used: it also takes "xan" for January and, where
/// pairs collide, "Sat" for May.
fn month_number(letters: [u8; 3]) -> u32 {
    const HASH: [u8; 26] = [
        0, 14, 4, 31, 10, 31, 14, 31, 31, 31, 31, 4, 31, 10, 15, 15, 31, 5, 31, 0, 5, 15, 31, 31,
        0, 31,
    ];
    const MONTHS: [u8; 31] = [
        5, 0, 0, 0, 10, 3, 0, 0, 0, 7, 1, 0, 0, 0, 12, 6, 0, 0, 0, 8, 4, 0, 0, 0, 2, 9, 0, 0, 0, 0,
        11,
    ];
    let hash = |letter: u8| {
        let index = letter.to_ascii_lowercase().wrapping_sub(b'a');
        usize::from(HASH.get(usize::from(index)).copied().unwrap_or(31))
    };
    let sum = hash(letters[1]) + hash(letters[2]);
    u32::from(MONTHS.get(sum).copied().unwrap_or(0))
}

/// Obsolete zone names, in hours.
fn zone_hours(name: [u8; 3]) -> i32 {
    match &name {
        b"EDT" => -4,
        b"EST" | b"CDT" => -5,
        b"CST" | b"MDT" => -6,
        b"MST" | b"PDT" => -7,
        b"PST" => -8,
        _ => 0,
    }
}

/// Skips a comment whose `(` was consumed; None when it never closes.
fn skip_comment(mut rest: &[u8]) -> Option<&[u8]> {
    let mut depth = 1usize;
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        match byte {
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(rest);
                }
            }
            b'(' => depth += 1,
            b'\\' if rest.first() == Some(&b')') => rest = &rest[1..],
            b'\n' => match rest {
                [b' ' | b'\t', more @ ..] => rest = more,
                _ => return None,
            },
            _ => {}
        }
    }
    None
}

/// `2021-11-20T14:22:01-08:00` (`Z` for no offset) from a header value.
pub(super) fn rfc3339(value: &[u8]) -> Option<String> {
    let mut s = Scanner::new();
    let mut in_comment = false;
    let mut rest = value;
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' => {
                s.new_token = false;
                if s.slot == MONTH {
                    if let Some(letter) = s.letters.get_mut(s.letter_count) {
                        *letter = byte;
                    }
                    s.letter_count += 1;
                } else if s.slot == ZONE {
                    let name = [
                        byte,
                        rest.first().copied().unwrap_or(0),
                        rest.get(1).copied().unwrap_or(0),
                    ];
                    rest = rest.get(2..).unwrap_or_default();
                    let hours = zone_hours(name);
                    s.west = hours < 0;
                    s.parts[ZONE] = 100 * hours.unsigned_abs();
                    s.widths[ZONE] = 0;
                    s.close();
                } else {
                    let word = rest.iter().take_while(|b| b.is_ascii_alphabetic()).count();
                    rest = &rest[word..];
                }
            }
            b'0'..=b'9' => s.digit(byte - b'0'),
            b' ' | b'\t' => {
                if s.token_open() {
                    s.close();
                }
            }
            b':' => {
                if s.token_open() && matches!(s.slot, 3 | 4) {
                    s.close();
                }
            }
            b'\n' => match rest {
                [b' ' | b'\t', more @ ..] => {
                    rest = more;
                    if s.token_open() {
                        s.close();
                    }
                }
                _ => break,
            },
            b'(' => {
                s.new_token = true;
                match skip_comment(rest) {
                    Some(more) => rest = more,
                    None => {
                        in_comment = true;
                        break;
                    }
                }
            }
            b'+' => s.slot = ZONE,
            b'-' => {
                s.west = true;
                s.slot = ZONE;
            }
            b';' => s = Scanner::new(),
            _ => {}
        }
    }

    if s.slot < ZONE {
        return None;
    }
    let [day, mut month, year, hour, minute, second, mut zone] = s.parts;
    if s.letter_count == 3 {
        month = month_number(s.letters);
    } else {
        month &= 0xFF;
    }
    if !(1..=12).contains(&month) {
        return None;
    }
    // `+1` with nothing after it: one digit is hours, not thousands.
    if s.slot == ZONE && s.widths[ZONE] == 3 && !in_comment {
        let mut tail = value;
        while let [head @ .., b'\r' | b'\n'] = tail {
            tail = head;
        }
        if matches!(tail, [.., b'+' | b'-', b'0'..=b'9']) {
            zone /= 10;
        }
    }
    let year = match year {
        0..=49 => year + 2000,
        50..=99 => year + 1900,
        _ => year,
    };
    let (day, hour) = (day & 0xFF, hour & 0xFF);
    let (minute, second) = (minute & 0xFF, second & 0xFF);
    let (zone_hour, zone_minute) = ((zone / 100) % 24, (zone % 100) % 60);
    let local = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}");
    Some(if zone_hour == 0 && zone_minute == 0 {
        local + "Z"
    } else {
        let sign = if s.west { '-' } else { '+' };
        format!("{local}{sign}{zone_hour:02}:{zone_minute:02}")
    })
}
