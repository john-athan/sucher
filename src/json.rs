// A JSON reader for notebooks, the one JSON format sucher opens structurally.
// It accepts exactly what RFC 8259 allows and words its errors and positions the
// way the previous parser did, because that text reaches the user ("not a
// notebook (invalid JSON): ..."). Notebooks come from strangers, so nesting is
// capped: the parser recurses, and dropping a value recurses too.

use std::collections::BTreeMap;
use std::fmt;

/// Arrays and objects may nest one level less than this.
const MAX_DEPTH: u32 = 128;

/// A parsed JSON value. Booleans and numbers are validated but not kept: nothing
/// in a notebook's rendering reads one, and dropping them keeps values small.
#[derive(Debug, PartialEq)]
pub enum Value {
    Null,
    Bool,
    Number,
    String(String),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

impl Value {
    /// The member `key` of an object; `None` for anything else.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(map) => map.get(key),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
}

/// Why a document was refused, with the 1-based line and the byte column.
#[derive(Debug)]
pub struct Error {
    what: &'static str,
    line: usize,
    column: usize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at line {} column {}",
            self.what, self.line, self.column
        )
    }
}

/// Parse one JSON document: a value with nothing but whitespace around it. A
/// repeated object key keeps its last value.
pub fn from_str(text: &str) -> Result<Value, Error> {
    let mut p = Parser {
        text,
        at: 0,
        depth: 0,
    };
    let value = p.value()?;
    match p.skip_whitespace() {
        Some(_) => Err(p.at_next("trailing characters")),
        None => Ok(value),
    }
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
    depth: u32,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn take(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.at += 1;
        Some(byte)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        self.at += usize::from(found);
        found
    }

    fn skip_whitespace(&mut self) -> Option<u8> {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\t' | b'\r')) {
            self.at += 1;
        }
        self.peek()
    }

    /// An error that points at the byte consumed last.
    fn here(&self, what: &'static str) -> Error {
        self.error_at(what, self.at)
    }

    /// An error that points at the byte not yet consumed.
    fn at_next(&self, what: &'static str) -> Error {
        self.error_at(what, (self.at + 1).min(self.text.len()))
    }

    // Counted only when something failed, so parsing never tracks positions.
    fn error_at(&self, what: &'static str, end: usize) -> Error {
        let before = &self.text.as_bytes()[..end];
        let line_start = before
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        Error {
            what,
            line: 1 + before.iter().filter(|&&b| b == b'\n').count(),
            column: end - line_start,
        }
    }

    fn value(&mut self) -> Result<Value, Error> {
        let Some(first) = self.skip_whitespace() else {
            return Err(self.at_next("EOF while parsing a value"));
        };
        match first {
            b'n' => self.word("null", Value::Null),
            b't' => self.word("true", Value::Bool),
            b'f' => self.word("false", Value::Bool),
            b'-' | b'0'..=b'9' => self.number(),
            b'"' => {
                self.at += 1;
                self.string().map(Value::String)
            }
            b'[' | b'{' => {
                self.depth += 1;
                if self.depth == MAX_DEPTH {
                    return Err(self.at_next("recursion limit exceeded"));
                }
                self.at += 1;
                let value = if first == b'[' {
                    self.array()
                } else {
                    self.object()
                };
                self.depth -= 1;
                value
            }
            _ => Err(self.at_next("expected value")),
        }
    }

    fn word(&mut self, word: &str, value: Value) -> Result<Value, Error> {
        for expected in word.bytes() {
            match self.take() {
                None => return Err(self.here("EOF while parsing a value")),
                Some(b) if b != expected => return Err(self.here("expected ident")),
                Some(_) => {}
            }
        }
        Ok(value)
    }

    /// The array after its `[`.
    fn array(&mut self) -> Result<Value, Error> {
        const EOF: &str = "EOF while parsing a list";
        let mut items = Vec::new();
        loop {
            match self.skip_whitespace() {
                None => return Err(self.at_next(EOF)),
                Some(b']') => {
                    self.at += 1;
                    return Ok(Value::Array(items));
                }
                Some(_) if items.is_empty() => {}
                Some(b',') => {
                    self.at += 1;
                    match self.skip_whitespace() {
                        Some(b']') => return Err(self.at_next("trailing comma")),
                        None => return Err(self.at_next("EOF while parsing a value")),
                        Some(_) => {}
                    }
                }
                Some(_) => return Err(self.at_next("expected `,` or `]`")),
            }
            items.push(self.value()?);
        }
    }

    /// The object after its `{`.
    fn object(&mut self) -> Result<Value, Error> {
        const EOF: &str = "EOF while parsing an object";
        const KEY: &str = "key must be a string";
        let mut map = BTreeMap::new();
        let mut first = true;
        loop {
            match self.skip_whitespace() {
                None => return Err(self.at_next(EOF)),
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Value::Object(map));
                }
                Some(b'"') if first => {}
                Some(_) if first => return Err(self.at_next(KEY)),
                Some(b',') => {
                    self.at += 1;
                    match self.skip_whitespace() {
                        Some(b'"') => {}
                        Some(b'}') => return Err(self.at_next("trailing comma")),
                        Some(_) => return Err(self.at_next(KEY)),
                        None => return Err(self.at_next("EOF while parsing a value")),
                    }
                }
                Some(_) => return Err(self.at_next("expected `,` or `}`")),
            }
            first = false;
            self.at += 1; // the opening quote
            let key = self.string()?;
            match self.skip_whitespace() {
                Some(b':') => self.at += 1,
                Some(_) => return Err(self.at_next("expected `:`")),
                None => return Err(self.at_next(EOF)),
            }
            let value = self.value()?;
            map.insert(key, value);
        }
    }

    /// The string after its opening quote.
    fn string(&mut self) -> Result<String, Error> {
        let mut out = String::new();
        loop {
            // Copy the plain run in one piece: image data is megabytes of it.
            let rest = &self.text.as_bytes()[self.at..];
            let run = rest
                .iter()
                .position(|&b| b == b'"' || b == b'\\' || b < 0x20)
                .unwrap_or(rest.len());
            // Both ends sit next to an ASCII byte or the end of the text.
            out.push_str(&self.text[self.at..self.at + run]);
            self.at += run;
            match self.take() {
                None => return Err(self.here("EOF while parsing a string")),
                Some(b'"') => return Ok(out),
                Some(b'\\') => self.escape(&mut out)?,
                Some(_) => {
                    return Err(self
                        .here("control character (\\u0000-\\u001F) found while parsing a string"));
                }
            }
        }
    }

    /// The escape sequence after its backslash.
    fn escape(&mut self, out: &mut String) -> Result<(), Error> {
        let c = match self.take() {
            None => return Err(self.here("EOF while parsing a string")),
            Some(b'"') => '"',
            Some(b'\\') => '\\',
            Some(b'/') => '/',
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'u') => self.unicode_escape()?,
            Some(_) => return Err(self.here("invalid escape")),
        };
        out.push(c);
        Ok(())
    }

    /// The character after `\u`, joining a UTF-16 surrogate pair.
    fn unicode_escape(&mut self) -> Result<char, Error> {
        const LONE: &str = "lone leading surrogate in hex escape";
        const SHORT: &str = "unexpected end of hex escape";
        let high = self.hex4()?;
        let code = match high {
            0xDC00..=0xDFFF => return Err(self.here(LONE)),
            0xD800..=0xDBFF => {
                for expected in *b"\\u" {
                    match self.take() {
                        None => return Err(self.here("EOF while parsing a string")),
                        Some(b) if b != expected => return Err(self.here(SHORT)),
                        Some(_) => {}
                    }
                }
                let low = self.hex4()?;
                if !(0xDC00..=0xDFFF).contains(&low) {
                    return Err(self.here(LONE));
                }
                0x1_0000 + ((high - 0xD800) << 10) + (low - 0xDC00)
            }
            other => other,
        };
        // Surrogates are handled above, so every remaining code is a char.
        Ok(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER))
    }

    fn hex4(&mut self) -> Result<u32, Error> {
        let Some(digits) = self.text.as_bytes().get(self.at..self.at + 4) else {
            self.at = self.text.len();
            return Err(self.here("EOF while parsing a string"));
        };
        let code = digits
            .iter()
            .try_fold(0, |code, &b| Some(code * 16 + char::from(b).to_digit(16)?));
        self.at += 4;
        code.ok_or_else(|| self.here("invalid escape"))
    }

    fn digit(&self) -> Option<u64> {
        self.peek()
            .filter(u8::is_ascii_digit)
            .map(|b| u64::from(b - b'0'))
    }

    /// Check a number's grammar and that it fits a double. Only the digits that
    /// fit a `u64` count towards the size; later ones only move the exponent.
    fn number(&mut self) -> Result<Value, Error> {
        const BAD: &str = "invalid number";
        self.eat(b'-');
        let mut significand: u64 = 0;
        let mut exponent: i64 = 0;
        let mut full = false;
        match self.take() {
            None => return Err(self.here("EOF while parsing a value")),
            Some(b'0') => {
                if self.digit().is_some() {
                    return Err(self.at_next(BAD));
                }
            }
            Some(first @ b'1'..=b'9') => {
                significand = u64::from(first - b'0');
                while let Some(d) = self.digit() {
                    self.at += 1;
                    match significand.checked_mul(10).and_then(|s| s.checked_add(d)) {
                        Some(s) if !full => significand = s,
                        _ => {
                            full = true;
                            exponent += 1;
                        }
                    }
                }
            }
            Some(_) => return Err(self.here(BAD)),
        }
        if self.eat(b'.') {
            let start = self.at;
            while let Some(d) = self.digit() {
                self.at += 1;
                match significand.checked_mul(10).and_then(|s| s.checked_add(d)) {
                    Some(s) if !full => {
                        significand = s;
                        exponent -= 1;
                    }
                    _ => full = true,
                }
            }
            if self.at == start {
                return Err(self.at_next(match self.peek() {
                    Some(_) => BAD,
                    None => "EOF while parsing a value",
                }));
            }
        }
        if self.eat(b'e') || self.eat(b'E') {
            let negative = !self.eat(b'+') && self.eat(b'-');
            let mut written: i32 = match self.take() {
                None => return Err(self.here("EOF while parsing a value")),
                Some(d @ b'0'..=b'9') => i32::from(d - b'0'),
                Some(_) => return Err(self.here(BAD)),
            };
            while let Some(d) = self.digit() {
                self.at += 1;
                match written
                    .checked_mul(10)
                    .and_then(|w| w.checked_add(d as i32))
                {
                    Some(w) => written = w,
                    None => {
                        // An absurd exponent: too large unless the number is
                        // zero or the exponent shrinks it.
                        if significand != 0 && !negative {
                            return Err(self.here("number out of range"));
                        }
                        while self.digit().is_some() {
                            self.at += 1;
                        }
                        return Ok(Value::Number);
                    }
                }
            }
            let written = i64::from(written);
            exponent += if negative { -written } else { written };
        }
        if significand != 0 && exponent > 0 {
            let scale = format!("1e{}", exponent.min(400)).parse::<f64>();
            if scale.is_ok_and(|scale| (significand as f64 * scale).is_infinite()) {
                return Err(self.here("number out of range"));
            }
        }
        Ok(Value::Number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(text: &str) -> String {
        from_str(text).unwrap_err().to_string()
    }

    #[test]
    fn reads_the_shapes_a_notebook_uses() {
        let v = from_str(r#" {"cells":[{"source":["a\n","b"],"n":-1.5e3,"x":null}]} "#).unwrap();
        let cell = &v.get("cells").and_then(Value::as_array).unwrap()[0];
        let source = cell.get("source").and_then(Value::as_array).unwrap();
        assert_eq!(source[0].as_str(), Some("a\n"));
        assert_eq!(cell.get("n"), Some(&Value::Number));
        assert_eq!(cell.get("x"), Some(&Value::Null));
        assert_eq!(cell.get("missing"), None);
        assert_eq!(Value::Null.get("cells"), None);
    }

    #[test]
    fn decodes_escapes_and_surrogate_pairs() {
        let v = from_str(r#""\"\\\/\b\f\n\r\t\u00e9\ud83d\ude00""#).unwrap();
        assert_eq!(v.as_str(), Some("\"\\/\u{8}\u{c}\n\r\t\u{e9}\u{1f600}"));
    }

    #[test]
    fn a_repeated_key_keeps_the_last_value() {
        let v = from_str(r#"{"a":"1","a":"2"}"#).unwrap();
        assert_eq!(v.get("a").and_then(Value::as_str), Some("2"));
    }

    #[test]
    fn errors_name_line_and_column() {
        assert_eq!(error(""), "EOF while parsing a value at line 1 column 0");
        assert_eq!(error("{\n  x"), "key must be a string at line 2 column 3");
        assert_eq!(error("[1,]"), "trailing comma at line 1 column 4");
        assert_eq!(error("{} x"), "trailing characters at line 1 column 4");
        assert_eq!(error("\u{feff}{}"), "expected value at line 1 column 1");
        assert_eq!(error("1e999"), "number out of range at line 1 column 5");
        assert_eq!(
            error("\"\\ud800\""),
            "unexpected end of hex escape at line 1 column 8"
        );
    }

    #[test]
    fn nesting_is_capped() {
        let nest = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(from_str(&nest(127)).is_ok());
        assert!(error(&nest(128)).starts_with("recursion limit exceeded"));
        assert!(from_str(&"[".repeat(1_000_000)).is_err());
        assert!(from_str(&"{\"a\":".repeat(1_000_000)).is_err());
    }
}
