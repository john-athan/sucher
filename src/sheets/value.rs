//! Cell values, and telling from a number format that a number is a date.

/// One cell, as `calamine::Data` had it.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Data {
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
    DateTime(ExcelDateTime),
    /// ISO 8601 text, from .ods.
    DateTimeIso(String),
    DurationIso(String),
    Error(CellErrorType),
    #[default]
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellErrorType {
    Div0,
    NA,
    Name,
    Null,
    Num,
    Ref,
    Value,
    GettingData,
    /// Whatever else an .ods error cell shows.
    Other(String),
}

impl std::fmt::Display for CellErrorType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CellErrorType::Div0 => "#DIV/0!",
            CellErrorType::NA => "#N/A",
            CellErrorType::Name => "#NAME?",
            CellErrorType::Null => "#NULL!",
            CellErrorType::Num => "#NUM!",
            CellErrorType::Ref => "#REF!",
            CellErrorType::Value => "#VALUE!",
            CellErrorType::GettingData => "#DATA!",
            CellErrorType::Other(s) => s,
        })
    }
}

impl CellErrorType {
    /// The one-byte code of BIFF8 and BIFF12.
    pub(super) fn from_code(code: u8) -> Option<CellErrorType> {
        Some(match code {
            0x00 => CellErrorType::Null,
            0x07 => CellErrorType::Div0,
            0x0F => CellErrorType::Value,
            0x17 => CellErrorType::Ref,
            0x1D => CellErrorType::Name,
            0x24 => CellErrorType::Num,
            0x2A => CellErrorType::NA,
            0x2B => CellErrorType::GettingData,
            _ => return None,
        })
    }

    /// The text an .ods error cell shows.
    pub(super) fn from_text(text: String) -> CellErrorType {
        match text.as_str() {
            "#DIV/0!" => CellErrorType::Div0,
            "#N/A" => CellErrorType::NA,
            "#GETTING_DATA" | "#DATA!" => CellErrorType::GettingData,
            _ => CellErrorType::Other(text),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExcelDateTimeType {
    DateTime,
    TimeDelta,
}

/// A serial day number that its format says is a date or a duration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExcelDateTime {
    value: f64,
    kind: ExcelDateTimeType,
    is_1904: bool,
}

impl ExcelDateTime {
    pub fn new(value: f64, kind: ExcelDateTimeType, is_1904: bool) -> Self {
        ExcelDateTime {
            value,
            kind,
            is_1904,
        }
    }

    pub fn as_f64(&self) -> f64 {
        self.value
    }

    pub fn is_duration(&self) -> bool {
        self.kind == ExcelDateTimeType::TimeDelta
    }

    /// Year, month, day, hour, minute, second, millisecond. Serials outside
    /// the epoch to 9999-12-31 are clamped, and 1900 has Excel's 29 February.
    pub fn to_ymd_hms_milli(self) -> (u16, u8, u8, u8, u8, u8, u16) {
        let mut value = self.value;
        loop {
            let time = value.fract() * 86400.0;
            let mut milli = (time.fract() * 1000.0).round() as u64;
            let mut seconds = time as u64;
            if milli == 1000 {
                seconds += 1;
                milli = 0;
            }
            // Rounded up to midnight: that is the next day.
            if seconds == 86400 {
                value = value.floor() + 1.0;
                continue;
            }
            let (y, mo, d) = date(value.floor() as u64, self.is_1904);
            return (
                y,
                mo,
                d,
                (seconds / 3600) as u8,
                (seconds / 60 % 60) as u8,
                (seconds % 60) as u8,
                milli as u16,
            );
        }
    }
}

fn date(serial: u64, is_1904: bool) -> (u16, u8, u8) {
    // Days from 0000-03-01 to the day serial 0 stands for.
    let (epoch, last) = match is_1904 {
        true => (695_361, 2_957_003),  // 1904-01-01
        false => (693_899, 2_958_465), // 1899-12-30
    };
    let serial = serial.min(last);
    let day = match (is_1904, serial) {
        (false, 60) => return (1900, 2, 29),
        // Before the invented leap day the count starts a day later.
        (false, ..60) => epoch + 1 + serial,
        _ => epoch + serial,
    };
    // The proleptic Gregorian calendar in 400 year cycles, years from March.
    let (cycle, doc) = (day / 146_097, day % 146_097);
    let yoe = (doc - doc / 1460 + doc / 36524 - doc / 146_096) / 365;
    let doy = doc - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + cycle * 400 + u64::from(m <= 2);
    (y as u16, m as u8, d as u8)
}

/// What a number format makes of a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CellFormat {
    Other,
    DateTime,
    TimeDelta,
}

impl CellFormat {
    /// The meaning of a built-in format id.
    pub(super) fn builtin(id: u16) -> CellFormat {
        match id {
            14..=22 | 27..=36 | 45 | 47 | 50..=58 => CellFormat::DateTime,
            46 => CellFormat::TimeDelta,
            _ => CellFormat::Other,
        }
    }

    /// The meaning of a format string, judged by its first section.
    pub(super) fn custom(format: &str) -> CellFormat {
        let mut escaped = false;
        let mut quoted = false;
        let mut brackets = 0u8;
        let mut prev = ' ';
        // Inside `[h`, `[mm` and so on: elapsed time.
        let mut hms = false;
        let mut ap = false;
        // `aaa` and `aaaa` are the day of the week.
        let mut a_run = 0u8;
        // Characters left of a `General` token, which is no era name.
        let mut skip = 0u8;
        for (i, c) in format.char_indices() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if !escaped && !quoted && brackets == 0 && c.eq_ignore_ascii_case(&'a') {
                a_run += 1;
                if a_run == 3 {
                    return CellFormat::DateTime;
                }
            } else {
                a_run = 0;
            }
            match (c, escaped, quoted, ap, brackets) {
                (_, true, ..) => escaped = false,
                ('"', _, true, _, _) => quoted = false,
                (_, _, true, _, _) => (),
                // The character after `\`, `_` or `*` is always literal.
                ('_' | '\\' | '*', ..) => escaped = true,
                ('"', ..) => quoted = true,
                (';', ..) => return CellFormat::Other,
                ('[', ..) => brackets = brackets.wrapping_add(1),
                (']', .., 1) if hms => return CellFormat::TimeDelta,
                (']', ..) => brackets = brackets.saturating_sub(1),
                ('a' | 'A', _, _, false, 0) => ap = true,
                ('p' | 'm' | '/' | 'P' | 'M', _, _, true, 0) => return CellFormat::DateTime,
                (
                    'd' | 'm' | 'h' | 'y' | 's' | 'b' | 'D' | 'M' | 'H' | 'Y' | 'S' | 'B',
                    _,
                    _,
                    false,
                    0,
                ) => return CellFormat::DateTime,
                ('g' | 'G', _, _, _, 0)
                    if format
                        .get(i..i + 7)
                        .is_some_and(|w| w.eq_ignore_ascii_case("general")) =>
                {
                    skip = 6;
                }
                // `E+` and `E-` are scientific notation, a lone `e` the era year.
                ('e' | 'E', _, _, false, 0) if !format[i + 1..].starts_with(['+', '-']) => {
                    return CellFormat::DateTime;
                }
                ('g' | 'G', _, _, false, 0) => return CellFormat::DateTime,
                _ => {
                    if !(hms && c.eq_ignore_ascii_case(&prev)) {
                        hms = prev == '[' && matches!(c, 'm' | 'h' | 's' | 'M' | 'H' | 'S');
                    }
                }
            }
            prev = c;
        }
        CellFormat::Other
    }

    /// A stored float under this format.
    pub(super) fn float(self, value: f64, is_1904: bool) -> Data {
        let kind = match self {
            CellFormat::Other => return Data::Float(value),
            CellFormat::DateTime => ExcelDateTimeType::DateTime,
            CellFormat::TimeDelta => ExcelDateTimeType::TimeDelta,
        };
        Data::DateTime(ExcelDateTime::new(value, kind, is_1904))
    }

    /// A stored integer under this format.
    pub(super) fn int(self, value: i64, is_1904: bool) -> Data {
        match self {
            CellFormat::Other => Data::Int(value),
            _ => self.float(value as f64, is_1904),
        }
    }
}
