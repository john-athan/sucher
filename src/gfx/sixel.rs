// Sixel: at most 256 colours, six pixel rows per band. The palette comes from
// Wu's variance cuts refined by k-means, and visible error is diffused
// (Floyd-Steinberg). Images that already have few colours keep them exactly.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

const MAX_COLORS: usize = 256;
/// Unpainted columns that are cheaper to write out than to start a new piece.
const GAP: usize = 8;
/// Per channel error below which a pixel passes nothing on to its neighbours.
const CLOSE: i32 = 1;
/// Below this alpha a pixel is left unpainted; sixel has no half transparency.
const OPAQUE: u8 = 128;

/// A colour as the protocol states it: percent per channel.
type Percent = [u8; 3];

fn percent(c: u8) -> u8 {
    ((u32::from(c) * 100 + 127) / 255) as u8
}

/// What the terminal shows for a percentage.
fn level(p: u8) -> i32 {
    (i32::from(p) * 255 + 50) / 100
}

/// The sequence body between `ESC P` and `ESC \`. `rgba` holds `width * height`
/// pixels.
pub(super) fn encode(rgba: &[u8], width: usize, height: usize) -> String {
    let (palette, indices) = match exact(rgba) {
        Some(found) => found,
        None => {
            let palette = quantize(rgba);
            let indices = dither(rgba, width, &palette);
            (palette, indices)
        }
    };
    write_bands(rgba, &indices, &palette, width, height)
}

/// Palette and indices without loss, if 256 colours are enough.
fn exact(rgba: &[u8]) -> Option<(Vec<Percent>, Vec<u8>)> {
    let mut palette = Vec::new();
    let mut seen = HashMap::new();
    let mut indices = Vec::with_capacity(rgba.len() / 4);
    let mut last = None;
    for pixel in rgba.as_chunks::<4>().0.iter() {
        if pixel[3] < OPAQUE {
            indices.push(0);
            continue;
        }
        let color = [percent(pixel[0]), percent(pixel[1]), percent(pixel[2])];
        let index = match last {
            Some((c, i)) if c == color => i,
            _ => match seen.get(&color) {
                Some(&i) => i,
                None => {
                    let i = u8::try_from(palette.len()).ok()?;
                    palette.push(color);
                    seen.insert(color, i);
                    i
                }
            },
        };
        last = Some((color, index));
        indices.push(index);
    }
    Some((palette, indices))
}

/// Histogram resolution: 6 bits per channel.
const BINS: usize = 64;
/// Moment tables have an empty plane at index 0 on each axis.
const SIDE: usize = BINS + 1;

fn at(r: usize, g: usize, b: usize) -> usize {
    (r * SIDE + g) * SIDE + b
}

/// Count, channel sums and sum of squares of a set of pixels.
#[derive(Clone, Copy, Default)]
struct Moment {
    n: i64,
    sum: [i64; 3],
    squares: i64,
}

impl Moment {
    fn add(&mut self, other: &Moment, sign: i64) {
        self.n += sign * other.n;
        for i in 0..3 {
            self.sum[i] += sign * other.sum[i];
        }
        self.squares += sign * other.squares;
    }

    /// The part of the variance that depends on how pixels are grouped.
    fn score(&self) -> f64 {
        let sum: f64 = self.sum.iter().map(|&s| (s as f64) * (s as f64)).sum();
        sum / self.n as f64
    }

    fn variance(&self) -> f64 {
        if self.n == 0 {
            0.0
        } else {
            self.squares as f64 - self.score()
        }
    }

    fn mean(&self) -> [f32; 3] {
        self.sum.map(|s| s as f32 / self.n as f32)
    }
}

/// A box of histogram bins: `low` exclusive, `high` inclusive.
#[derive(Clone, Copy)]
struct Cube {
    low: [usize; 3],
    high: [usize; 3],
}

/// The pixels in a box, from the cumulative table.
fn volume(table: &[Moment], cube: &Cube) -> Moment {
    let mut total = Moment::default();
    for corner in 0..8 {
        let pick = |axis: usize| {
            if corner >> axis & 1 == 0 {
                cube.high[axis]
            } else {
                cube.low[axis]
            }
        };
        let sign = if u32::count_ones(corner) % 2 == 0 {
            1
        } else {
            -1
        };
        total.add(&table[at(pick(0), pick(1), pick(2))], sign);
    }
    total
}

/// Cuts a box where the two halves have the least variance, returning both.
fn split(table: &[Moment], cube: &Cube) -> Option<(Cube, Cube)> {
    let whole = volume(table, cube);
    let mut best: Option<(f64, Cube, Cube)> = None;
    for axis in 0..3 {
        for cut in cube.low[axis] + 1..cube.high[axis] {
            let mut lower = *cube;
            lower.high[axis] = cut;
            let half = volume(table, &lower);
            if half.n == 0 || half.n == whole.n {
                continue;
            }
            let mut rest = whole;
            rest.add(&half, -1);
            let score = half.score() + rest.score();
            if best.is_none_or(|(s, ..)| score > s) {
                let mut upper = *cube;
                upper.low[axis] = cut;
                best = Some((score, lower, upper));
            }
        }
    }
    best.map(|(_, lower, upper)| (lower, upper))
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]) * (a[0] - b[0]) + (a[1] - b[1]) * (a[1] - b[1]) + (a[2] - b[2]) * (a[2] - b[2])
}

fn nearest(centers: &[[f32; 3]], color: [f32; 3]) -> usize {
    let mut best = (f32::MAX, 0);
    for (i, &center) in centers.iter().enumerate() {
        let d = distance(center, color);
        if d < best.0 {
            best = (d, i);
        }
    }
    best.1
}

fn quantize(rgba: &[u8]) -> Vec<Percent> {
    let mut table = vec![Moment::default(); SIDE * SIDE * SIDE];
    for pixel in rgba.as_chunks::<4>().0.iter().filter(|p| p[3] >= OPAQUE) {
        let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(i64::from);
        let bin = |c: i64| (c >> 2) as usize + 1;
        let moment = &mut table[at(bin(r), bin(g), bin(b))];
        moment.n += 1;
        moment.sum[0] += r;
        moment.sum[1] += g;
        moment.sum[2] += b;
        moment.squares += r * r + g * g + b * b;
    }
    let used: Vec<Moment> = table.iter().filter(|m| m.n > 0).copied().collect();
    // Running sums along each axis in turn make every box a sum of 8 corners.
    for step in [1, SIDE, SIDE * SIDE] {
        for i in step..table.len() {
            if (i / step) % SIDE != 0 {
                let previous = table[i - step];
                table[i].add(&previous, 1);
            }
        }
    }

    let everything = Cube {
        low: [0; 3],
        high: [BINS; 3],
    };
    let mut cubes = vec![(everything, volume(&table, &everything).variance())];
    while cubes.len() < MAX_COLORS {
        let worst = cubes
            .iter()
            .enumerate()
            .filter(|(_, c)| c.1 > 0.0)
            .max_by(|a, b| a.1.1.total_cmp(&b.1.1));
        let Some((i, &(cube, _))) = worst else { break };
        match split(&table, &cube) {
            Some((lower, upper)) => {
                cubes[i] = (lower, volume(&table, &lower).variance());
                cubes.push((upper, volume(&table, &upper).variance()));
            }
            // One bin: nothing left to cut here.
            None => cubes[i].1 = 0.0,
        }
    }
    let mut centers: Vec<[f32; 3]> = cubes
        .iter()
        .map(|(cube, _)| volume(&table, cube))
        .filter(|m| m.n > 0)
        .map(|m| m.mean())
        .collect();

    // k-means over the occupied bins, not the pixels: same result, far cheaper.
    for _ in 0..3 {
        let mut sums = vec![Moment::default(); centers.len()];
        for bin in &used {
            sums[nearest(&centers, bin.mean())].add(bin, 1);
        }
        for (center, sum) in centers.iter_mut().zip(&sums) {
            if sum.n > 0 {
                *center = sum.mean();
            }
        }
    }
    centers
        .iter()
        .map(|c| c.map(|v| percent((v + 0.5) as u8)))
        .collect()
}

/// Floyd-Steinberg, alternating direction per row so errors do not drift one way.
/// An empty palette (nothing opaque) yields zeros.
fn dither(rgba: &[u8], width: usize, palette: &[Percent]) -> Vec<u8> {
    let mut indices = vec![0; rgba.len() / 4];
    if palette.is_empty() {
        return indices;
    }
    let shown: Vec<[i32; 3]> = palette.iter().map(|c| c.map(level)).collect();
    // Exact nearest colour: looking it up by a coarser colour tints flat areas
    // whose shade shares a cell with another one. Sorted by green, the search
    // can stop once green alone is too far.
    let mut by_green: Vec<usize> = (0..shown.len()).collect();
    by_green.sort_by_key(|&i| shown[i][1]);
    let mut cache = vec![(u32::MAX, 0u8); 1 << 18];
    // Errors in 128ths, one spare slot on either side. The weights are 7, 3, 5
    // and 1 sixteenths at 7/8 strength: less hides the banding of smooth
    // gradients badly, and full strength only adds noise.
    let mut current = vec![[0i32; 3]; width + 2];
    let mut next = vec![[0i32; 3]; width + 2];
    for (y, row) in rgba.chunks_exact(width * 4).enumerate() {
        let backwards = y % 2 == 1;
        for step in 0..width {
            let x = if backwards { width - 1 - step } else { step };
            let pixel = &row[x * 4..x * 4 + 4];
            if pixel[3] < OPAQUE {
                continue;
            }
            let mut color = [0i32; 3];
            for i in 0..3 {
                color[i] = (i32::from(pixel[i]) + ((current[x + 1][i] + 64) >> 7)).clamp(0, 255);
            }
            let key = color.iter().fold(0u32, |k, &c| k << 8 | c as u32);
            let slot = (key.wrapping_mul(0x9e37_79b1) >> 14) as usize;
            if cache[slot].0 != key {
                let from = by_green.partition_point(|&i| shown[i][1] < color[1]);
                let (mut best, mut found) = (i32::MAX, 0);
                let mut visit = |i: usize| {
                    let c = shown[i];
                    let dg = (c[1] - color[1]).pow(2);
                    if dg >= best {
                        return false;
                    }
                    let d = dg + (c[0] - color[0]).pow(2) + (c[2] - color[2]).pow(2);
                    if d < best {
                        (best, found) = (d, i);
                    }
                    true
                };
                for &i in &by_green[from..] {
                    if !visit(i) {
                        break;
                    }
                }
                for &i in by_green[..from].iter().rev() {
                    if !visit(i) {
                        break;
                    }
                }
                cache[slot] = (key, found as u8);
            }
            let index = usize::from(cache[slot].1);
            indices[y * width + x] = index as u8;
            // Only dither what the palette misses visibly. Elsewhere diffusion
            // adds noise, which costs runs and therefore bytes.
            let close = (0..3).all(|i| (i32::from(pixel[i]) - shown[index][i]).abs() <= CLOSE);
            let (ahead, behind) = if backwards { (x, x + 2) } else { (x + 2, x) };
            for i in 0..3 {
                let error = if close { 0 } else { color[i] - shown[index][i] };
                current[ahead][i] += error * 49;
                next[behind][i] += error * 21;
                next[x + 1][i] += error * 35;
                next[ahead][i] += error * 7;
            }
        }
        std::mem::swap(&mut current, &mut next);
        next.fill([0; 3]);
    }
    indices
}

fn push_number(out: &mut String, n: usize) {
    if n >= 10 {
        push_number(out, n / 10);
    }
    out.push(char::from(b'0' + (n % 10) as u8));
}

fn push_run(out: &mut String, bits: u8, count: usize) {
    let c = char::from(63 + bits);
    if count > 3 {
        out.push('!');
        push_number(out, count);
        out.push(c);
    } else {
        for _ in 0..count {
            out.push(c);
        }
    }
}

fn write_bands(
    rgba: &[u8],
    indices: &[u8],
    palette: &[Percent],
    width: usize,
    height: usize,
) -> String {
    // P1 9 and the raster attributes both say square pixels; P2 1 leaves
    // unpainted pixels as they are.
    let mut out = String::from("9;1;0q\"1;1;");
    push_number(&mut out, width);
    out.push(';');
    push_number(&mut out, height);
    for (i, color) in palette.iter().enumerate() {
        out.push('#');
        push_number(&mut out, i);
        out.push_str(";2");
        for &channel in color {
            out.push(';');
            push_number(&mut out, usize::from(channel));
        }
    }

    // One row of sixel bits per colour, and how far each row is filled.
    let mut rows = vec![0u8; palette.len() * width];
    let mut ends = vec![0usize; palette.len()];
    let mut segments = Vec::new();
    let mut passes = Vec::new();
    let mut ends_of_passes = BinaryHeap::new();
    for band in 0..height.div_ceil(6) {
        for y in band * 6..height.min(band * 6 + 6) {
            for x in 0..width {
                let i = y * width + x;
                if rgba[i * 4 + 3] >= OPAQUE {
                    let color = usize::from(indices[i]);
                    rows[color * width + x] |= 1 << (y % 6);
                    ends[color] = ends[color].max(x + 1);
                }
            }
        }
        // Cut each colour's row at long gaps, then fill passes over the band
        // with pieces that do not overlap: a gap or a colour change costs a few
        // bytes, going back to the left edge for every colour costs far more.
        segments.clear();
        for (color, end) in ends.iter_mut().enumerate() {
            let row = &rows[color * width..color * width + *end];
            let mut x = 0;
            while let Some(skip) = row[x..].iter().position(|&bits| bits != 0) {
                let start = x + skip;
                let (mut last, mut x2) = (start, start + 1);
                while x2 < row.len() && x2 - last <= GAP {
                    if row[x2] != 0 {
                        last = x2;
                    }
                    x2 += 1;
                }
                segments.push((start, last + 1, color));
                x = last + 1;
            }
            *end = 0;
        }
        segments.sort_unstable();
        // Each segment joins the pass that ended earliest, if that one is free.
        passes.clear();
        ends_of_passes.clear();
        for (i, &(start, end, _)) in segments.iter().enumerate() {
            match ends_of_passes.peek() {
                Some(&Reverse((free, pass))) if free <= start => {
                    ends_of_passes.pop();
                    passes.push((pass, i));
                    ends_of_passes.push(Reverse((end, pass)));
                }
                _ => {
                    let pass = ends_of_passes.len();
                    passes.push((pass, i));
                    ends_of_passes.push(Reverse((end, pass)));
                }
            }
        }
        passes.sort_unstable();
        let (mut pass, mut x, mut current) = (0, 0, usize::MAX);
        for &(p, i) in &passes {
            let (start, end, color) = segments[i];
            if p != pass {
                out.push('$');
                (pass, x) = (p, 0);
            }
            if color != current {
                out.push('#');
                push_number(&mut out, color);
                current = color;
            }
            if start > x {
                push_run(&mut out, 0, start - x);
            }
            let row = &mut rows[color * width + start..color * width + end];
            for run in row.chunk_by(|a, b| a == b) {
                push_run(&mut out, run[0], run.len());
            }
            row.fill(0);
            x = end;
        }
        if !passes.is_empty() {
            out.push('$');
        }
        out.push('-');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Just enough of a decoder for what `encode` writes.
    fn decode(body: &str, width: usize, height: usize) -> Vec<Option<[i32; 3]>> {
        let bytes = &body.as_bytes()[body.find('"').unwrap()..];
        let mut image = vec![None; width * height];
        let mut palette = [[0; 3]; MAX_COLORS];
        let (mut i, mut x, mut band, mut color, mut count) = (0, 0, 0, 0, 1);
        let number = |i: &mut usize| {
            let mut n = 0;
            while *i < bytes.len() && bytes[*i].is_ascii_digit() {
                n = n * 10 + usize::from(bytes[*i] - b'0');
                *i += 1;
            }
            n
        };
        while i < bytes.len() {
            let c = bytes[i];
            i += 1;
            match c {
                b'"' => {
                    while bytes[i] != b'#' && bytes[i] != b'-' {
                        i += 1;
                    }
                }
                b'#' => {
                    color = number(&mut i);
                    if i < bytes.len() && bytes[i] == b';' {
                        let mut fields = [0; 4];
                        for field in &mut fields {
                            i += 1;
                            *field = number(&mut i);
                        }
                        palette[color] = [1, 2, 3].map(|k| level(fields[k] as u8));
                    }
                }
                b'!' => count = number(&mut i),
                b'$' => x = 0,
                b'-' => (x, band) = (0, band + 1),
                63..=126 => {
                    for _ in 0..count {
                        for bit in 0..6 {
                            if (c - 63) >> bit & 1 == 1 {
                                image[(band * 6 + bit) * width + x] = Some(palette[color]);
                            }
                        }
                        x += 1;
                    }
                    count = 1;
                }
                _ => panic!("unexpected byte {c}"),
            }
        }
        image
    }

    /// Mean squared error per channel over the opaque pixels.
    fn error(rgba: &[u8], width: usize, height: usize) -> f64 {
        let image = decode(&encode(rgba, width, height), width, height);
        let mut sum = 0.0;
        let mut n = 0;
        for (pixel, shown) in rgba.as_chunks::<4>().0.iter().zip(image) {
            assert_eq!(shown.is_some(), pixel[3] >= OPAQUE);
            if let Some(shown) = shown {
                for i in 0..3 {
                    sum += f64::from(shown[i] - i32::from(pixel[i])).powi(2);
                    n += 1;
                }
            }
        }
        if n == 0 { 0.0 } else { sum / f64::from(n) }
    }

    fn pixels(width: usize, height: usize, f: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| f(x, y))
            .collect()
    }

    #[test]
    fn few_colors_survive_exactly() {
        let flat = pixels(40, 17, |x, y| {
            let v = if (x / 5 + y / 5) % 2 == 0 { 0 } else { 255 };
            [v, 255 - v, 51, if x > 30 { 0 } else { 255 }]
        });
        assert_eq!(error(&flat, 40, 17), 0.0);
    }

    #[test]
    fn close_flat_shades_keep_their_own_colors() {
        // A dark background and a shade two levels off it, among enough other
        // colours to need a palette.
        let image = pixels(400, 200, |x, y| match (x / 100, y < 100) {
            (0, _) => [13, 17, 23, 255],
            (1, _) => [16, 20, 27, 255],
            _ => [x as u8, y as u8, 200, 255],
        });
        let shown = decode(&encode(&image, 400, 200), 400, 200);
        for (x, want) in [(50, [13, 17, 23]), (150, [16, 20, 27])] {
            let got = shown[100 * 400 + x].unwrap();
            assert!((0..3).all(|i| (got[i] - want[i]).abs() <= 2), "{got:?}");
        }
    }

    #[test]
    fn colors_that_do_not_overlap_share_a_pass() {
        let stripes = pixels(200, 6, |x, _| [(x / 2) as u8, (x / 2) as u8, 0, 255]);
        let body = encode(&stripes, 200, 6);
        assert_eq!(body.matches('$').count(), 1);
    }

    #[test]
    fn gradients_stay_close() {
        let smooth = pixels(256, 96, |x, y| [x as u8, (y * 2) as u8, 128, 255]);
        assert!(error(&smooth, 256, 96) < 30.0);
    }

    #[test]
    fn odd_sizes_and_full_transparency() {
        let mut seed = 1u32;
        for (w, h) in [(1, 1), (1, 7), (7, 1), (13, 6), (300, 1), (1, 300)] {
            seed = seed.wrapping_mul(48271);
            let noise = pixels(w, h, |x, y| {
                let v = seed.wrapping_add((x * 7919 + y * 104_729) as u32);
                let v = v.wrapping_mul(2_654_435_761).to_le_bytes();
                [v[1], v[2], v[3], v[0] | 1]
            });
            error(&noise, w, h);
            error(&pixels(w, h, |_, _| [9, 9, 9, 0]), w, h);
        }
    }
}
