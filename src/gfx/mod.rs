// Pictures in terminal cells: asks the terminal once which graphics protocol it
// speaks (kitty, iTerm2, sixel, else coloured half blocks) and draws an image,
// fitted into an area, into the ratatui buffer.
//
// A pixel protocol is an escape sequence in the symbol of one cell. Every other
// cell under the picture is marked `Skip`, so the diff never writes text over
// the pixels, and the next frame that does draw there erases them.

mod detect;
mod encode;
mod sixel;
mod tty;

use crate::ui::buffer::{Buffer, CellDiffOption};
use crate::ui::layout::Rect;
use crate::ui::style::Color;
use crate::ui::widgets::StatefulWidget;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageBuffer, Rgba};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io;
use std::num::NonZeroU16;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Protocol {
    Halfblocks,
    Sixel,
    Kitty,
    Iterm2,
}

/// What the terminal can do, asked once per run.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Picker {
    /// Cell size in pixels, never zero.
    font: (u16, u16),
    protocol: Protocol,
    /// Inside tmux every sequence has to be wrapped to reach the outer terminal.
    tmux: bool,
}

impl Picker {
    /// Queries the terminal over stdio. Call before anything else reads stdin,
    /// or the reply arrives as key presses.
    pub fn from_query_stdio() -> io::Result<Self> {
        detect::from_query_stdio()
    }

    /// A picker with known answers, without talking to a terminal.
    pub fn new(protocol: Protocol, font: (u16, u16), tmux: bool) -> Self {
        let font = (font.0.max(1), font.1.max(1));
        Self {
            font,
            protocol,
            tmux,
        }
    }

    pub fn new_resize_protocol(&self, image: DynamicImage) -> StatefulProtocol {
        // Random, so images of earlier runs still held by the terminal are not
        // mistaken for this one.
        let id = RandomState::new().build_hasher().finish() as u32;
        StatefulProtocol {
            desired: cells(image.width(), image.height(), self.font),
            image,
            picker: *self,
            id,
            size: (0, 0),
            encoded: None,
        }
    }
}

enum Encoded {
    Blocks(Vec<encode::Block>),
    /// Sixel or iTerm2: the whole picture, written into the first cell.
    Escape(String),
    /// Kitty: the pixels are sent once, later frames only place them.
    Kitty(Option<String>),
}

/// An image plus its encoding for the area it was last drawn in.
pub struct StatefulProtocol {
    image: DynamicImage,
    /// Cells the image covers at its own size.
    desired: (u16, u16),
    picker: Picker,
    id: u32,
    /// Cells of the current encoding.
    size: (u16, u16),
    encoded: Option<Encoded>,
}

impl StatefulProtocol {
    /// The cell size to encode for, or `None` when the current encoding fits.
    /// Encoding is expensive, so a redraw must not repeat it.
    fn needs_resize(&self, area: (u16, u16)) -> Option<(u16, u16)> {
        let (fw, fh) = self.picker.font;
        let (dw, dh) = self.desired;
        let encoded = self.encoded.is_some();
        if encoded
            && dw <= area.0
            && dh <= area.1
            && self.size == self.desired
            && (self.image.width() == u32::from(dw) * u32::from(fw)
                || self.image.height() == u32::from(dh) * u32::from(fh))
        {
            return None;
        }
        // Fit never enlarges: the image's own size caps both axes.
        let (w, h) = (self.image.width(), self.image.height());
        let (pw, ph) = fit(
            (w, h),
            (
                (u32::from(area.0) * u32::from(fw)).min(w),
                (u32::from(area.1) * u32::from(fh)).min(h),
            ),
        );
        let size = cells(pw, ph, self.picker.font);
        (!encoded || size != self.size).then_some(size)
    }

    /// The image scaled into `size` cells, padded with transparency so that it
    /// covers whole cells.
    fn resized(&self, size: (u16, u16)) -> DynamicImage {
        let width = u32::from(size.0) * u32::from(self.picker.font.0);
        let height = u32::from(size.1) * u32::from(self.picker.font.1);
        let image = self.image.resize(width, height, FilterType::Nearest);
        if image.width() == width && image.height() == height {
            return image;
        }
        let mut canvas: DynamicImage =
            ImageBuffer::from_pixel(width, height, Rgba([0u8, 0, 0, 0])).into();
        imageops::overlay(&mut canvas, &image, 0, 0);
        canvas
    }

    fn resize_encode(&mut self, size: (u16, u16)) {
        let image = self.resized(size);
        let tmux = self.picker.tmux;
        let encoded = match self.picker.protocol {
            Protocol::Halfblocks => Some(Encoded::Blocks(encode::halfblocks(&image, size))),
            Protocol::Sixel => Some(Encoded::Escape(encode::sixel(&image, size, tmux))),
            Protocol::Iterm2 => encode::iterm2(&image, size, tmux).map(Encoded::Escape),
            Protocol::Kitty => Some(Encoded::Kitty(Some(encode::kitty(
                &image, size, self.id, tmux,
            )))),
        };
        // A failed encode leaves the previous one, which is tried again next time.
        if encoded.is_some() {
            self.encoded = encoded;
            self.size = size;
        }
    }

    fn draw(&mut self, area: Rect, buf: &mut Buffer) {
        let (width, height) = self.size;
        match &mut self.encoded {
            None => {}
            Some(Encoded::Blocks(blocks)) => {
                for (i, block) in blocks.iter().enumerate() {
                    // usize first: a large pane has more than 65535 cells.
                    let x = (i % usize::from(width)) as u16;
                    let y = (i / usize::from(width)) as u16;
                    if x >= area.width || y >= area.height {
                        continue;
                    }
                    if let Some(cell) = buf.cell_mut((area.x + x, area.y + y)) {
                        cell.set_fg(block.fg)
                            .set_bg(block.bg)
                            .set_char(block.symbol);
                    }
                }
            }
            Some(Encoded::Escape(data)) => {
                // Drawn whole or not at all: the terminal would paint the rest
                // over the neighbours.
                if width > area.width || height > area.height {
                    return;
                }
                let first = (area.x, area.y);
                if let Some(cell) = buf.cell_mut(first) {
                    cell.set_symbol(data).set_diff_option(ONE_WIDE);
                }
                for y in area.y..area.y.saturating_add(height) {
                    for x in area.x..area.x.saturating_add(width) {
                        if (x, y) != first
                            && let Some(cell) = buf.cell_mut((x, y))
                        {
                            cell.set_diff_option(CellDiffOption::Skip);
                        }
                    }
                }
            }
            Some(Encoded::Kitty(transmit)) => {
                let mut transmit = transmit.take();
                let [extra, r, g, b] = self.id.to_be_bytes();
                // A position past the diacritic table cannot be said, so those
                // cells stay empty.
                let limit = encode::DIACRITICS.len() as u16;
                let mut symbol = String::new();
                for y in 0..area.height.min(height).min(limit) {
                    for x in 0..area.width.min(width).min(limit) {
                        let Some(cell) = buf.cell_mut((area.x + x, area.y + y)) else {
                            continue;
                        };
                        symbol.clear();
                        if let Some(sequence) = transmit.take() {
                            symbol.push_str(&sequence);
                        }
                        symbol.push(encode::PLACEHOLDER);
                        // The other cells of a row inherit the position.
                        if x == 0 {
                            symbol.push(encode::diacritic(y));
                            symbol.push(encode::diacritic(0));
                            symbol.push(encode::diacritic(u16::from(extra)));
                        }
                        cell.set_symbol(&symbol)
                            .set_fg(Color::Rgb(r, g, b))
                            .set_diff_option(ONE_WIDE);
                    }
                }
            }
        }
    }
}

/// An escape sequence has no printable width; the diff must count one cell.
const ONE_WIDE: CellDiffOption = CellDiffOption::ForcedWidth(NonZeroU16::MIN);

/// Draws a [`StatefulProtocol`], fitted into the area, never enlarged.
pub struct StatefulImage;

impl StatefulWidget for StatefulImage {
    type State = StatefulProtocol;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        if area.width == 0
            || area.height == 0
            || state.image.width() == 0
            || state.image.height() == 0
        {
            return;
        }
        if let Some(size) = state.needs_resize((area.width, area.height)) {
            state.resize_encode(size);
        }
        state.draw(area, buf);
    }
}

/// Cells needed to hold `width` x `height` pixels.
fn cells(width: u32, height: u32, font: (u16, u16)) -> (u16, u16) {
    (
        (width as f32 / f32::from(font.0)).ceil() as u16,
        (height as f32 / f32::from(font.1)).ceil() as u16,
    )
}

/// The largest size of the same proportions inside `bound`, at least 1x1.
fn fit((width, height): (u32, u32), bound: (u32, u32)) -> (u32, u32) {
    let ratio = (f64::from(bound.0) / f64::from(width)).min(f64::from(bound.1) / f64::from(height));
    (
        ((f64::from(width) * ratio).round() as u32).max(1),
        ((f64::from(height) * ratio).round() as u32).max(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbImage;

    const ALL: [Protocol; 4] = [
        Protocol::Halfblocks,
        Protocol::Sixel,
        Protocol::Kitty,
        Protocol::Iterm2,
    ];

    fn picture(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x * 7) as u8, (y * 5) as u8, (x + y) as u8])
        }))
    }

    fn draw(state: &mut StatefulProtocol, area: Rect, canvas: Rect) -> Buffer {
        let mut buf = Buffer::empty(canvas);
        StatefulImage.render(area, &mut buf, state);
        buf
    }

    #[test]
    fn fit_keeps_proportions_and_never_enlarges() {
        let picker = Picker::new(Protocol::Halfblocks, (10, 20), false);
        let mut state = picker.new_resize_protocol(picture(100, 100));
        assert_eq!(state.needs_resize((8, 10)), Some((8, 4)));
        assert_eq!(state.needs_resize((40, 40)), Some((10, 5)));
        state.resize_encode((10, 5));
        assert_eq!(state.needs_resize((11, 6)), None);
        assert_eq!(state.needs_resize((10, 5)), None);
        assert_eq!(state.needs_resize((4, 5)), Some((4, 2)));
    }

    #[test]
    fn every_covered_cell_is_marked_and_nothing_outside_is_touched() {
        for protocol in ALL {
            let picker = Picker::new(protocol, (8, 16), false);
            let mut state = picker.new_resize_protocol(picture(64, 48));
            let canvas = Rect::new(0, 0, 14, 7);
            let area = Rect::new(2, 1, 10, 5);
            for _ in 0..2 {
                let buf = draw(&mut state, area, canvas);
                let empty = Buffer::empty(canvas);
                for y in 0..canvas.height {
                    for x in 0..canvas.width {
                        let covered = (2..10).contains(&x) && (1..4).contains(&y);
                        if !covered {
                            assert_eq!(buf[(x, y)], empty[(x, y)], "{protocol:?} {x},{y}");
                        } else if matches!(protocol, Protocol::Sixel | Protocol::Iterm2) {
                            let expect = if (x, y) == (2, 1) {
                                ONE_WIDE
                            } else {
                                CellDiffOption::Skip
                            };
                            assert_eq!(buf[(x, y)].diff_option, expect);
                        } else {
                            assert_ne!(buf[(x, y)], empty[(x, y)], "{protocol:?} {x},{y}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn kitty_sends_the_pixels_only_once_per_size() {
        let picker = Picker::new(Protocol::Kitty, (8, 16), false);
        let mut state = picker.new_resize_protocol(picture(64, 48));
        let area = Rect::new(0, 0, 20, 10);
        let first = draw(&mut state, area, area);
        assert!(first[(0, 0)].symbol().starts_with("\x1b_Gq=2,i="));
        let second = draw(&mut state, area, area);
        assert!(second[(0, 0)].symbol().starts_with(encode::PLACEHOLDER));
        let smaller = draw(&mut state, Rect::new(0, 0, 4, 10), area);
        assert!(smaller[(0, 0)].symbol().starts_with("\x1b_G"));
    }

    #[test]
    fn odd_areas_and_images_never_panic() {
        let sizes = [(1, 1), (1, 500), (500, 1), (7, 13), (0, 0), (0, 5)];
        let areas = [(0, 0), (1, 1), (1, 30), (30, 1), (3, 2), (300, 300)];
        for protocol in ALL {
            for font in [(1, 1), (10, 20), (256, 256)] {
                for (w, h) in sizes {
                    let mut state =
                        Picker::new(protocol, font, true).new_resize_protocol(picture(w, h));
                    for (aw, ah) in areas {
                        // An area partly outside the buffer must be clipped.
                        draw(&mut state, Rect::new(1, 1, aw, ah), Rect::new(0, 0, 20, 10));
                    }
                }
            }
        }
    }
}
