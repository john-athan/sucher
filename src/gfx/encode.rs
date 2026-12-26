// One encoder per protocol. Each takes the already resized image and the cells
// it covers.

use super::sixel;
use crate::ui::style::Color;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat};
use std::fmt::Write;
use std::io::Cursor;

/// Start, escape and end. tmux only passes on a sequence that is wrapped, with
/// every escape inside doubled.
pub(super) fn wrapping(tmux: bool) -> (&'static str, &'static str, &'static str) {
    if tmux {
        ("\x1bPtmux;", "\x1b\x1b", "\x1b\\")
    } else {
        ("", "\x1b", "")
    }
}

/// Erases the cells under the picture. Without it, text left there shows through
/// transparent pixels, since the diff skips those cells from now on.
fn clear_area(data: &mut String, escape: &str, (width, height): (u16, u16)) {
    // Writing into a String cannot fail.
    if height == 1 {
        let _ = write!(data, "{escape}[{width}X");
    } else {
        for _ in 0..height {
            let _ = write!(data, "{escape}[{width}X{escape}[1B");
        }
        let _ = write!(data, "{escape}[{height}A");
    }
}

fn base64(bytes: &[u8], out: &mut String) {
    const CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    // Whole groups into a sized buffer: a screen of kitty pixels is megabytes,
    // and pushing them one char at a time is slow.
    let char = |n: u32, shift: u32| CHARS[(n >> shift) as usize & 63];
    let group = |a: u8, b: u8, c: u8| {
        let n = u32::from_be_bytes([0, a, b, c]);
        [char(n, 18), char(n, 12), char(n, 6), char(n, 0)]
    };
    let mut encoded = vec![b'='; bytes.len().div_ceil(3) * 4];
    let (whole, rest) = bytes.as_chunks::<3>();
    let (quads, _) = encoded.as_chunks_mut::<4>();
    for (&[a, b, c], quad) in whole.iter().zip(quads.iter_mut()) {
        *quad = group(a, b, c);
    }
    // One or two bytes left give two or three characters before the padding.
    if let Some(&a) = rest.first() {
        let last = group(a, rest.get(1).copied().unwrap_or(0), 0);
        let at = whole.len() * 4;
        encoded[at..at + rest.len() + 1].copy_from_slice(&last[..rest.len() + 1]);
    }
    // Only ASCII was written.
    out.push_str(std::str::from_utf8(&encoded).unwrap_or_default());
}

pub(super) struct Block {
    pub fg: Color,
    pub bg: Color,
    pub symbol: char,
}

/// Two pixels per cell, as the colours of a half block character.
pub(super) fn halfblocks(image: &DynamicImage, (width, height): (u16, u16)) -> Vec<Block> {
    let pixels = image
        .resize_exact(
            u32::from(width),
            u32::from(height) * 2,
            FilterType::Triangle,
        )
        .to_rgb8();
    let light =
        |c: [u8; 3]| 2126 * u32::from(c[0]) + 7152 * u32::from(c[1]) + 722 * u32::from(c[2]);
    let rgb = |c: [u8; 3]| Color::Rgb(c[0], c[1], c[2]);
    let mut blocks = Vec::with_capacity(usize::from(width) * usize::from(height));
    for y in 0..u32::from(height) {
        for x in 0..u32::from(width) {
            let top = pixels.get_pixel(x, 2 * y).0;
            let bottom = pixels.get_pixel(x, 2 * y + 1).0;
            // The brighter colour is the foreground, so that a terminal which
            // thickens glyphs does not darken the picture.
            let (fg, bg, symbol) = if top == bottom {
                (top, bottom, ' ')
            } else if light(bottom) > light(top) {
                (bottom, top, '\u{2584}')
            } else {
                (top, bottom, '\u{2580}')
            };
            blocks.push(Block {
                fg: rgb(fg),
                bg: rgb(bg),
                symbol,
            });
        }
    }
    blocks
}

pub(super) fn sixel(image: &DynamicImage, size: (u16, u16), tmux: bool) -> String {
    let rgba = image.to_rgba8();
    let body = sixel::encode(rgba.as_raw(), rgba.width() as usize, rgba.height() as usize);
    let (start, escape, end) = wrapping(tmux);
    let mut data = start.to_string();
    clear_area(&mut data, escape, size);
    // The body carries no escapes of its own, only the two around it.
    data.push_str(escape);
    data.push('P');
    data.push_str(&body);
    data.push_str(escape);
    data.push('\\');
    data.push_str(end);
    data
}

/// `None` if the image cannot be written as PNG (a float image, say).
pub(super) fn iterm2(image: &DynamicImage, size: (u16, u16), tmux: bool) -> Option<String> {
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    let (start, escape, end) = wrapping(tmux);
    let mut data = start.to_string();
    clear_area(&mut data, escape, size);
    let _ = write!(
        data,
        "{escape}]1337;File=inline=1;size={};width={}px;height={}px;doNotMoveCursor=1:",
        png.len(),
        image.width(),
        image.height(),
    );
    base64(&png, &mut data);
    data.push('\x07');
    data.push_str(end);
    Some(data)
}

/// Sends the pixels and declares a virtual placement, which the placeholder
/// cells then fill in. Cells, unlike a placement at the cursor, survive
/// scrolling, redraws and tmux.
pub(super) fn kitty(image: &DynamicImage, size: (u16, u16), id: u32, tmux: bool) -> String {
    let rgba = image.to_rgba8();
    let (start, escape, end) = wrapping(tmux);
    // The protocol takes at most 4096 base64 characters per command.
    let chunks = rgba.as_raw().chunks(4096 / 4 * 3);
    let count = chunks.len();
    let mut data = String::with_capacity(count * 4128 + 64);
    for (i, chunk) in chunks.enumerate() {
        data.push_str(start);
        let _ = write!(data, "{escape}_Gq=2,");
        if i == 0 {
            let _ = write!(
                data,
                "i={id},a=T,U=1,f=32,t=d,s={},v={},c={},r={},",
                rgba.width(),
                rgba.height(),
                size.0,
                size.1
            );
        }
        let _ = write!(data, "m={};", u8::from(i + 1 < count));
        base64(chunk, &mut data);
        let _ = write!(data, "{escape}\\");
        data.push_str(end);
    }
    data
}

/// The character kitty reserves for image placeholders.
pub(super) const PLACEHOLDER: char = '\u{10EEEE}';

/// Combining marks that number rows and columns, in the order of kitty's
/// rowcolumn-diacritics.txt.
pub(super) const DIACRITICS: [u32; 297] = [
    0x305, 0x30D, 0x30E, 0x310, 0x312, 0x33D, 0x33E, 0x33F, 0x346, 0x34A, 0x34B, 0x34C, 0x350,
    0x351, 0x352, 0x357, 0x35B, 0x363, 0x364, 0x365, 0x366, 0x367, 0x368, 0x369, 0x36A, 0x36B,
    0x36C, 0x36D, 0x36E, 0x36F, 0x483, 0x484, 0x485, 0x486, 0x487, 0x592, 0x593, 0x594, 0x595,
    0x597, 0x598, 0x599, 0x59C, 0x59D, 0x59E, 0x59F, 0x5A0, 0x5A1, 0x5A8, 0x5A9, 0x5AB, 0x5AC,
    0x5AF, 0x5C4, 0x610, 0x611, 0x612, 0x613, 0x614, 0x615, 0x616, 0x617, 0x657, 0x658, 0x659,
    0x65A, 0x65B, 0x65D, 0x65E, 0x6D6, 0x6D7, 0x6D8, 0x6D9, 0x6DA, 0x6DB, 0x6DC, 0x6DF, 0x6E0,
    0x6E1, 0x6E2, 0x6E4, 0x6E7, 0x6E8, 0x6EB, 0x6EC, 0x730, 0x732, 0x733, 0x735, 0x736, 0x73A,
    0x73D, 0x73F, 0x740, 0x741, 0x743, 0x745, 0x747, 0x749, 0x74A, 0x7EB, 0x7EC, 0x7ED, 0x7EE,
    0x7EF, 0x7F0, 0x7F1, 0x7F3, 0x816, 0x817, 0x818, 0x819, 0x81B, 0x81C, 0x81D, 0x81E, 0x81F,
    0x820, 0x821, 0x822, 0x823, 0x825, 0x826, 0x827, 0x829, 0x82A, 0x82B, 0x82C, 0x82D, 0x951,
    0x953, 0x954, 0xF82, 0xF83, 0xF86, 0xF87, 0x135D, 0x135E, 0x135F, 0x17DD, 0x193A, 0x1A17,
    0x1A75, 0x1A76, 0x1A77, 0x1A78, 0x1A79, 0x1A7A, 0x1A7B, 0x1A7C, 0x1B6B, 0x1B6D, 0x1B6E, 0x1B6F,
    0x1B70, 0x1B71, 0x1B72, 0x1B73, 0x1CD0, 0x1CD1, 0x1CD2, 0x1CDA, 0x1CDB, 0x1CE0, 0x1DC0, 0x1DC1,
    0x1DC3, 0x1DC4, 0x1DC5, 0x1DC6, 0x1DC7, 0x1DC8, 0x1DC9, 0x1DCB, 0x1DCC, 0x1DD1, 0x1DD2, 0x1DD3,
    0x1DD4, 0x1DD5, 0x1DD6, 0x1DD7, 0x1DD8, 0x1DD9, 0x1DDA, 0x1DDB, 0x1DDC, 0x1DDD, 0x1DDE, 0x1DDF,
    0x1DE0, 0x1DE1, 0x1DE2, 0x1DE3, 0x1DE4, 0x1DE5, 0x1DE6, 0x1DFE, 0x20D0, 0x20D1, 0x20D4, 0x20D5,
    0x20D6, 0x20D7, 0x20DB, 0x20DC, 0x20E1, 0x20E7, 0x20E9, 0x20F0, 0x2CEF, 0x2CF0, 0x2CF1, 0x2DE0,
    0x2DE1, 0x2DE2, 0x2DE3, 0x2DE4, 0x2DE5, 0x2DE6, 0x2DE7, 0x2DE8, 0x2DE9, 0x2DEA, 0x2DEB, 0x2DEC,
    0x2DED, 0x2DEE, 0x2DEF, 0x2DF0, 0x2DF1, 0x2DF2, 0x2DF3, 0x2DF4, 0x2DF5, 0x2DF6, 0x2DF7, 0x2DF8,
    0x2DF9, 0x2DFA, 0x2DFB, 0x2DFC, 0x2DFD, 0x2DFE, 0x2DFF, 0xA66F, 0xA67C, 0xA67D, 0xA6F0, 0xA6F1,
    0xA8E0, 0xA8E1, 0xA8E2, 0xA8E3, 0xA8E4, 0xA8E5, 0xA8E6, 0xA8E7, 0xA8E8, 0xA8E9, 0xA8EA, 0xA8EB,
    0xA8EC, 0xA8ED, 0xA8EE, 0xA8EF, 0xA8F0, 0xA8F1, 0xAAB0, 0xAAB2, 0xAAB3, 0xAAB7, 0xAAB8, 0xAABE,
    0xAABF, 0xAAC1, 0xFE20, 0xFE21, 0xFE22, 0xFE23, 0xFE24, 0xFE25, 0xFE26, 0x10A0F, 0x10A38,
    0x1D185, 0x1D186, 0x1D187, 0x1D188, 0x1D189, 0x1D1AA, 0x1D1AB, 0x1D1AC, 0x1D1AD, 0x1D242,
    0x1D243, 0x1D244,
];

/// The mark for `n`; `n` past the table gives the first.
pub(super) fn diacritic(n: u16) -> char {
    let code = DIACRITICS.get(usize::from(n)).unwrap_or(&DIACRITICS[0]);
    char::from_u32(*code).unwrap_or(PLACEHOLDER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, expect) in cases {
            let mut out = String::new();
            base64(input.as_bytes(), &mut out);
            assert_eq!(out, expect);
        }
    }

    #[test]
    fn kitty_chunks_and_wraps() {
        let image = DynamicImage::new_rgba8(64, 32);
        let data = kitty(&image, (8, 2), 7, false);
        assert!(data.starts_with("\x1b_Gq=2,i=7,a=T,U=1,f=32,t=d,s=64,v=32,c=8,r=2,m=1;"));
        assert_eq!(data.matches("\x1b_G").count(), 3);
        assert_eq!(data.matches("m=0;").count(), 1);
        let tmux = kitty(&image, (8, 2), 7, true);
        assert_eq!(tmux.matches("\x1bPtmux;\x1b\x1b_G").count(), 3);
    }

    #[test]
    fn iterm2_states_the_png_size() {
        let data = iterm2(&DynamicImage::new_rgb8(3, 2), (1, 1), false).unwrap();
        assert!(data.starts_with("\x1b[1X\x1b]1337;File=inline=1;size="));
        assert!(data.contains(";width=3px;height=2px;doNotMoveCursor=1:iVBOR"));
        assert!(data.ends_with('\x07'));
    }

    #[test]
    fn diacritics_are_all_characters() {
        assert!(DIACRITICS.iter().all(|&c| char::from_u32(c).is_some()));
        assert_eq!(diacritic(296), '\u{1D244}');
        assert_eq!(diacritic(297), diacritic(0));
    }
}
