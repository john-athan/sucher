//! Display width and grapheme clusters: how many terminal columns text takes and
//! where it may be cut. A port of the algorithms of unicode-width (non CJK) and
//! unicode-segmentation over tables generated from their data, because column
//! arithmetic that disagrees with the terminal corrupts the whole row.

use super::tables;

/// What the already measured text to the right asks of the next character to
/// its left. The bit layout is unicode-width's.
type Info = u16;

const DEFAULT: Info = 0;
const LINE_FEED: Info = 0x0001;
const EMOJI_MODIFIER: Info = 0x0002;
const REGIONAL_INDICATOR: Info = 0x0003;
const SEVERAL_REGIONAL_INDICATOR: Info = 0x0004;
const EMOJI_PRESENTATION: Info = 0x0005;
const ZWJ_EMOJI_PRESENTATION: Info = 0x1006;
const VS16_ZWJ_EMOJI_PRESENTATION: Info = 0x9006;
const KEYCAP_ZWJ_EMOJI_PRESENTATION: Info = 0x1007;
const VS16_KEYCAP_ZWJ_EMOJI_PRESENTATION: Info = 0x9007;
const REGIONAL_INDICATOR_ZWJ: Info = 0x0009;
const EVEN_REGIONAL_INDICATOR_ZWJ: Info = 0x000A;
const ODD_REGIONAL_INDICATOR_ZWJ: Info = 0x000B;
const TAG_END: Info = 0x0010;
const TAG_D1: Info = 0x0011;
const TAG_D2: Info = 0x0012;
const TAG_D3: Info = 0x0013;
const TAG_A1: Info = 0x0019;
const TAG_A2: Info = 0x001A;
const TAG_A3: Info = 0x001B;
const TAG_A4: Info = 0x001C;
const TAG_A5: Info = 0x001D;
const TAG_A6: Info = 0x001E;
const KIRAT_RAI_E: Info = 0x0020;
const KIRAT_RAI_AI: Info = 0x0021;
const VS1_2_3: Info = 0x0200;
const VS15: Info = 0x4000;
const VS16: Info = 0x8000;
const JOINING_ALEF: Info = 0x30FF;
const HEBREW_LAMED: Info = 0x3800;
const ZWJ_HEBREW_LAMED: Info = 0x3C00;
const BUGINESE_YA: Info = 0x3801;
const ZWJ_BUGINESE_YA: Info = 0x3C01;
const BUGINESE_I_ZWJ_YA: Info = 0x3C02;
const TIFINAGH: Info = 0x3803;
const ZWJ_TIFINAGH: Info = 0x3C03;
const TIFINAGH_JOINER: Info = 0x3C04;
const LISU_TONE: Info = 0x3C05;
const OLD_TURKIC: Info = 0x3806;
const ZWJ_OLD_TURKIC: Info = 0x3C06;
const KHMER_ELIGIBLE: Info = 0x3C07;

/// Infos of the context dependent characters, in the generator's order.
const SPECIAL: [Info; 16] = [
    LINE_FEED,
    HEBREW_LAMED,
    JOINING_ALEF,
    KHMER_ELIGIBLE,
    BUGINESE_YA,
    TIFINAGH,
    LISU_TONE,
    VS1_2_3,
    VS15,
    VS16,
    OLD_TURKIC,
    KIRAT_RAI_E,
    KIRAT_RAI_AI,
    REGIONAL_INDICATOR,
    EMOJI_MODIFIER,
    EMOJI_PRESENTATION,
];

/// Set on infos that survive the marks and joiners a ligature reaches through.
const LIGATURE_TRANSPARENT: Info = 0x2000;

fn value(table: &[(u32, u32, u8)], c: char) -> u8 {
    let c = c as u32;
    let i = table.partition_point(|&(_, hi, _)| hi < c);
    match table.get(i) {
        Some(&(lo, _, v)) if lo <= c => v,
        _ => 0,
    }
}

fn member(table: &[(u32, u32)], c: char) -> bool {
    let c = c as u32;
    let i = table.partition_point(|&(_, hi)| hi < c);
    table.get(i).is_some_and(|&(lo, _)| lo <= c)
}

/// Columns and context of a character on its own. Only valid from U+00A0 up.
fn lookup(c: char) -> (i8, Info) {
    match value(tables::WIDTH, c) {
        0 => (1, DEFAULT),
        code @ 1..=4 => (code as i8 - 1, DEFAULT),
        code => {
            let width = match code - 4 {
                8..=10 => 0,
                15 | 16 => 2,
                _ => 1,
            };
            (width, SPECIAL[usize::from(code - 5)])
        }
    }
}

fn set_vs16(info: Info) -> Info {
    if info & LIGATURE_TRANSPARENT != 0 || info & 0x9000 == 0x1000 {
        info | VS16
    } else {
        VS16
    }
}

/// The columns `c` adds, given what follows it, and what it asks of the
/// character before it.
fn step(c: char, mut next: Info) -> (i8, Info) {
    if next & VS16 != 0 {
        if member(tables::EMOJI_SEQ, c) {
            let width = if next & 0xB000 == 0x9000 { 0 } else { 2 };
            return (width, EMOJI_PRESENTATION);
        }
        next = if next & LIGATURE_TRANSPARENT != 0 {
            next & !VS16
        } else {
            DEFAULT
        };
    }
    if c <= '\u{A0}' {
        return match c {
            '\n' => (1, LINE_FEED),
            '\r' if next == LINE_FEED => (0, DEFAULT),
            _ => (1, DEFAULT),
        };
    }
    if next != DEFAULT {
        let transparent = next & LIGATURE_TRANSPARENT != 0;
        match c {
            '\u{FE0F}' => return (0, set_vs16(next)),
            '\u{FE01}' => return (0, if transparent { next | VS1_2_3 } else { VS1_2_3 }),
            '\u{FE0E}' => return (0, if transparent { next | VS15 } else { VS15 }),
            _ => {}
        }
        if next & VS15 != 0 {
            if member(tables::TEXT_SEQ, c) {
                return (1, DEFAULT);
            }
            next &= !VS15;
        }
        if next & VS1_2_3 != 0 {
            if matches!(c, '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}') {
                return (2, DEFAULT);
            }
            next &= !VS1_2_3;
        }
        if next & 0x0800 != 0 {
            if c == '\u{200D}' {
                return (0, next | 0x0400);
            }
            if member(tables::LIGATURE_TRANSPARENT, c) {
                return (0, next);
            }
        }
        if let Some(joined) = join(c, next) {
            return joined;
        }
    }
    lookup(c)
}

/// The multi character forms: ligatures, emoji ZWJ, flag and tag sequences.
fn join(c: char, next: Info) -> Option<(i8, Info)> {
    let tifinagh = matches!(c, '\u{2D31}'..='\u{2D65}' | '\u{2D6F}');
    let flag = matches!(c, '\u{1F1E6}'..='\u{1F1FF}');
    let tag_letter = matches!(c, '\u{E0061}'..='\u{E007A}');
    let tag_digit = matches!(c, '\u{E0030}'..='\u{E0039}');
    Some(match (next, c) {
        // Arabic Lam-Alef
        (JOINING_ALEF, _) if member(tables::JOINING_LAM, c) => (0, DEFAULT),
        (JOINING_ALEF, _) if member(tables::TRANSPARENT_ZERO, c) => (0, JOINING_ALEF),
        (ZWJ_HEBREW_LAMED, '\u{05D0}') => (0, DEFAULT),
        (KHMER_ELIGIBLE, '\u{17D2}') => (-1, DEFAULT),
        (ZWJ_BUGINESE_YA, '\u{1A17}') => (0, BUGINESE_I_ZWJ_YA),
        (BUGINESE_I_ZWJ_YA, '\u{1A15}') => (0, DEFAULT),
        (TIFINAGH | ZWJ_TIFINAGH, '\u{2D7F}') => (1, TIFINAGH_JOINER),
        (ZWJ_TIFINAGH, _) if tifinagh => (0, DEFAULT),
        (TIFINAGH_JOINER, _) if tifinagh => (-1, DEFAULT),
        (LISU_TONE, '\u{A4F8}'..='\u{A4FB}') => (0, DEFAULT),
        (ZWJ_OLD_TURKIC, '\u{10C32}') => (0, DEFAULT),
        (EMOJI_MODIFIER, _) if member(tables::MODIFIER_BASE, c) => (0, EMOJI_PRESENTATION),
        (REGIONAL_INDICATOR | SEVERAL_REGIONAL_INDICATOR, _) if flag => {
            (1, SEVERAL_REGIONAL_INDICATOR)
        }
        (
            EMOJI_PRESENTATION
            | SEVERAL_REGIONAL_INDICATOR
            | EVEN_REGIONAL_INDICATOR_ZWJ
            | ODD_REGIONAL_INDICATOR_ZWJ
            | EMOJI_MODIFIER,
            '\u{200D}',
        ) => (0, ZWJ_EMOJI_PRESENTATION),
        (ZWJ_EMOJI_PRESENTATION, '\u{20E3}') => (0, KEYCAP_ZWJ_EMOJI_PRESENTATION),
        (VS16_ZWJ_EMOJI_PRESENTATION, _) if member(tables::EMOJI_SEQ, c) => (0, EMOJI_PRESENTATION),
        (VS16_KEYCAP_ZWJ_EMOJI_PRESENTATION, '0'..='9' | '#' | '*') => (0, EMOJI_PRESENTATION),
        (ZWJ_EMOJI_PRESENTATION, _) if flag => (1, REGIONAL_INDICATOR_ZWJ),
        (REGIONAL_INDICATOR_ZWJ | ODD_REGIONAL_INDICATOR_ZWJ, _) if flag => {
            (-1, EVEN_REGIONAL_INDICATOR_ZWJ)
        }
        (EVEN_REGIONAL_INDICATOR_ZWJ, _) if flag => (3, ODD_REGIONAL_INDICATOR_ZWJ),
        (ZWJ_EMOJI_PRESENTATION, '\u{1F3FB}'..='\u{1F3FF}') => (0, EMOJI_MODIFIER),
        (ZWJ_EMOJI_PRESENTATION, '\u{E007F}') => (0, TAG_END),
        (TAG_END, _) if tag_letter => (0, TAG_A1),
        (TAG_A1, _) if tag_letter => (0, TAG_A2),
        (TAG_A2, _) if tag_letter => (0, TAG_A3),
        (TAG_A3, _) if tag_letter => (0, TAG_A4),
        (TAG_A4, _) if tag_letter => (0, TAG_A5),
        (TAG_A5, _) if tag_letter => (0, TAG_A6),
        (TAG_END | TAG_A1 | TAG_A2 | TAG_A3 | TAG_A4, _) if tag_digit => (0, TAG_D1),
        (TAG_D1, _) if tag_digit => (0, TAG_D2),
        (TAG_D2, _) if tag_digit => (0, TAG_D3),
        (TAG_A3 | TAG_A4 | TAG_A5 | TAG_A6 | TAG_D3, '\u{1F3F4}') => (0, EMOJI_PRESENTATION),
        (ZWJ_EMOJI_PRESENTATION, _) if lookup(c).1 == EMOJI_PRESENTATION => (0, EMOJI_PRESENTATION),
        (KIRAT_RAI_E, '\u{16D63}') => (0, DEFAULT),
        (KIRAT_RAI_E, '\u{16D67}') => (0, KIRAT_RAI_AI),
        (KIRAT_RAI_E, '\u{16D68}') => (1, KIRAT_RAI_E),
        (KIRAT_RAI_E, '\u{16D69}') => (0, DEFAULT),
        (KIRAT_RAI_AI, '\u{16D63}') => (0, DEFAULT),
        _ => return None,
    })
}

/// Columns a string takes.
pub fn str_width(s: &str) -> usize {
    s.chars()
        .rfold((0usize, DEFAULT), |(sum, next), c| {
            let (add, info) = step(c, next);
            (sum.wrapping_add_signed(isize::from(add)), info)
        })
        .0
}

/// Columns a string takes on screen: its width, except that terminals draw the
/// halfwidth katakana sound marks (zero width by Unicode) in a column each.
pub fn cell_width(s: &str) -> u16 {
    if s.len() == 1 {
        return 1;
    }
    let marks = s.chars().filter(|c| matches!(c, '\u{FF9E}' | '\u{FF9F}'));
    (str_width(s) as u16).saturating_add(marks.count() as u16)
}

// Grapheme break categories, numbered as the generator writes them.
const ANY: u8 = 0;
const CR: u8 = 1;
const CONTROL: u8 = 2;
const EXTEND: u8 = 3;
const PICTOGRAPHIC: u8 = 4;
const CONSONANT: u8 = 5;
const L: u8 = 6;
const LF: u8 = 7;
const LV: u8 = 8;
const LVT: u8 = 9;
const PREPEND: u8 = 10;
const REGIONAL: u8 = 11;
const SPACING_MARK: u8 = 12;
const T: u8 = 13;
const V: u8 = 14;
const ZWJ: u8 = 15;
const INCB_EXTEND: u8 = 0x10;
const INCB_LINKER: u8 = 0x20;

fn break_class(c: char) -> u8 {
    match c {
        ' '..='~' => ANY,
        // Precomposed Hangul: every 28th syllable has no final consonant.
        '\u{AC00}'..='\u{D7A3}' => {
            if (c as u32 - 0xAC00).is_multiple_of(28) {
                LV
            } else {
                LVT
            }
        }
        _ => value(tables::BREAK, c),
    }
}

/// What the rules that look further back than one character need to remember.
#[derive(Default)]
struct Context {
    /// Regional indicators in a row: flags are pairs.
    flags: usize,
    /// Inside `pictograph extend*`, and directly after `that ZWJ`.
    pictograph: bool,
    joiner: bool,
    /// Indic conjuncts: `consonant (extend | linker)*` with a linker among them.
    consonant: bool,
    linker: bool,
}

impl Context {
    fn push(&mut self, class: u8) {
        let cat = class & 0x0F;
        self.flags = if cat == REGIONAL { self.flags + 1 } else { 0 };
        self.joiner = cat == ZWJ && self.pictograph;
        self.pictograph = cat == PICTOGRAPHIC || (cat == EXTEND && self.pictograph);
        if class & INCB_LINKER != 0 {
            self.linker = true;
        } else if class & INCB_EXTEND == 0 {
            self.linker = false;
            self.consonant = cat == CONSONANT;
        }
    }

    fn breaks(&self, before: u8, after: u8) -> bool {
        match (before & 0x0F, after & 0x0F) {
            (CR, LF) => false,
            (CONTROL | CR | LF, _) | (_, CONTROL | CR | LF) => true,
            (L, L | V | LV | LVT) | (LV | V, V | T) | (LVT | T, T) => false,
            (_, EXTEND | ZWJ | SPACING_MARK) | (PREPEND, _) => false,
            (_, CONSONANT) => !(self.consonant && self.linker),
            (ZWJ, PICTOGRAPHIC) => !self.joiner,
            (REGIONAL, REGIONAL) => self.flags.is_multiple_of(2),
            _ => true,
        }
    }
}

/// Extended grapheme clusters (UAX 29), in one forward pass.
pub fn graphemes(s: &str) -> impl Iterator<Item = &str> {
    let mut chars = s.char_indices();
    let mut context = Context::default();
    let mut pending = chars.next().map(|(_, c)| break_class(c));
    let mut start = 0;
    std::iter::from_fn(move || {
        let mut before = pending?;
        for (i, c) in chars.by_ref() {
            let after = break_class(c);
            context.push(before);
            if context.breaks(before, after) {
                pending = Some(after);
                return Some(&s[std::mem::replace(&mut start, i)..i]);
            }
            before = after;
        }
        pending = None;
        Some(&s[start..])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths() {
        for (s, w) in [
            ("", 0),
            ("abc", 3),
            ("\u{3042}\u{6f22}", 4),
            ("e\u{301}", 1),
            ("\u{1F469}\u{200D}\u{1F4BB}", 2),
            ("\u{1F1E9}\u{1F1EA}", 2),
            ("\u{2328}\u{FE0F}", 2),
            ("\u{1F44D}\u{1F3FD}", 2),
            ("\u{644}\u{627}", 1),
        ] {
            assert_eq!(str_width(s), w, "{s:?}");
        }
        // unicode-width 0.2.3 already counts the mark; kept as ratatui had it.
        assert_eq!(cell_width("\u{FF76}\u{FF9E}"), 3);
    }

    #[test]
    fn clusters() {
        let cut = |s| graphemes(s).collect::<Vec<_>>();
        assert!(cut("").is_empty());
        assert_eq!(cut("ab\r\n"), ["a", "b", "\r\n"]);
        assert_eq!(cut("e\u{301}x"), ["e\u{301}", "x"]);
        let coder = "\u{1F469}\u{200D}\u{1F4BB}";
        assert_eq!(cut(coder), [coder]);
        assert_eq!(cut("\u{1F1E9}\u{1F1EA}\u{1F1EB}").len(), 2);
        assert_eq!(cut("\u{915}\u{94D}\u{937}").len(), 1);
        assert_eq!(cut("\u{1100}\u{1161}\u{11A8}\u{AC00}\u{11A8}").len(), 2);
    }

    /// A long run of joiners or flags must stay linear.
    #[test]
    fn long_runs() {
        let s = "\u{1F1E9}".repeat(200_000) + &"\u{200D}".repeat(200_000);
        assert_eq!(graphemes(&s).count(), 100_000);
        assert!(str_width(&s) > 0);
    }
}
