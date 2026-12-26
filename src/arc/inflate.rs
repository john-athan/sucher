//! Raw DEFLATE (RFC 1951) as a stream. Accepts and refuses what zlib does, so a
//! file that opened before still opens.

use std::io::{self, Read};

use super::{invalid, truncated};

/// How far back a match may reach.
const WINDOW: usize = 32 * 1024;
/// Decoding stops once this much of the buffer is filled.
const LIMIT: usize = WINDOW + 64 * 1024;
/// Room past `LIMIT` for one whole match plus the overshoot of an 8-byte copy.
const OUT: usize = LIMIT + 258 + 8;
const IN: usize = 32 * 1024;

// A table entry: code length in bits 0..5, extra-bit count (or subtable index
// width) in 8..13, the kind in 13..16, the value (or subtable start) above.
const INVALID: u32 = 0;
const LITERAL: u32 = 1;
const BASE: u32 = 2;
const END: u32 = 3;
const SUB: u32 = 4;

const fn entry(kind: u32, value: u32, extra: u32) -> u32 {
    value << 16 | kind << 13 | extra << 8
}

fn kind(e: u32) -> u32 {
    e >> 13 & 7
}

#[derive(Clone, Copy)]
enum Alphabet {
    CodeLengths,
    Literals,
    Distances,
}

impl Alphabet {
    fn entry(self, sym: u32) -> u32 {
        match self {
            Alphabet::CodeLengths => entry(LITERAL, sym, 0),
            Alphabet::Literals => match sym {
                0..256 => entry(LITERAL, sym, 0),
                256 => entry(END, 0, 0),
                257..265 => entry(BASE, sym - 254, 0),
                265..285 => {
                    let extra = (sym - 261) / 4;
                    entry(BASE, ((4 + (sym - 261) % 4) << extra) + 3, extra)
                }
                285 => entry(BASE, 258, 0),
                _ => INVALID,
            },
            Alphabet::Distances => match sym {
                0..4 => entry(BASE, sym + 1, 0),
                4..30 => {
                    let extra = sym / 2 - 1;
                    entry(BASE, ((2 + sym % 2) << extra) + 1, extra)
                }
                _ => INVALID,
            },
        }
    }

    fn primary(self) -> u32 {
        match self {
            Alphabet::CodeLengths => 7,
            Alphabet::Literals => 10,
            Alphabet::Distances => 8,
        }
    }
}

/// A canonical Huffman code as a lookup table: the next `primary` bits index it
/// directly, longer codes go through one subtable.
#[derive(Default)]
struct Table {
    entries: Vec<u32>,
    primary: u32,
}

impl Table {
    fn build(&mut self, lengths: &[u8], alphabet: Alphabet) -> io::Result<()> {
        let mut count = [0u32; 16];
        for &len in lengths {
            count[len as usize] += 1;
        }
        let max = (1..16).rev().find(|&l| count[l] != 0).unwrap_or(0);
        let mut left = 1i32;
        for &n in &count[1..] {
            left = (left << 1) - n as i32;
            if left < 0 {
                return Err(invalid("invalid deflate code: over-subscribed"));
            }
        }
        // zlib lets one lone 1-bit code, or none at all, leave the code open.
        let lone = max <= 1 && !matches!(alphabet, Alphabet::CodeLengths);
        if left > 0 && max != 0 && !lone {
            return Err(invalid("invalid deflate code: incomplete"));
        }

        self.primary = alphabet.primary();
        let root = 1usize << self.primary;
        self.entries.clear();
        self.entries.resize(root, INVALID);
        let mut next = [0u32; 16];
        for l in 2..16 {
            next[l] = (next[l - 1] + count[l - 1]) << 1;
        }
        let sub_bits = (max as u32).saturating_sub(self.primary);
        for (sym, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let len = u32::from(len);
            let code = next[len as usize];
            next[len as usize] += 1;
            // Deflate sends codes most significant bit first into an LSB-first stream.
            let reversed = (code.reverse_bits() >> (32 - len)) as usize;
            let e = alphabet.entry(sym as u32) | len;
            if len <= self.primary {
                for slot in self.entries[..root]
                    .iter_mut()
                    .skip(reversed)
                    .step_by(1 << len)
                {
                    *slot = e;
                }
            } else {
                let prefix = reversed & (root - 1);
                if kind(self.entries[prefix]) != SUB {
                    let start = self.entries.len();
                    self.entries.resize(start + (1 << sub_bits), INVALID);
                    self.entries[prefix] = entry(SUB, start as u32, sub_bits);
                }
                let start = (self.entries[prefix] >> 16) as usize;
                let sub = &mut self.entries[start..start + (1 << sub_bits)];
                for slot in sub
                    .iter_mut()
                    .skip(reversed >> self.primary)
                    .step_by(1 << (len - self.primary))
                {
                    *slot = e;
                }
            }
        }
        Ok(())
    }

    #[inline(always)]
    fn lookup(&self, bits: u64) -> u32 {
        let e = self.entries[bits as usize & ((1 << self.primary) - 1)];
        if kind(e) != SUB {
            return e;
        }
        let rest = (bits >> self.primary) as usize & ((1 << (e >> 8 & 31)) - 1);
        self.entries[(e >> 16) as usize + rest]
    }
}

/// The compressed bytes, read ahead into a bit buffer.
struct Bits<R> {
    src: R,
    input: Box<[u8]>,
    pos: usize,
    len: usize,
    bits: u64,
    count: u32,
}

impl<R: Read> Bits<R> {
    /// Make `input[pos..len]` non-empty. False at the end of the source.
    fn more(&mut self) -> io::Result<bool> {
        if self.pos < self.len {
            return Ok(true);
        }
        loop {
            match self.src.read(&mut self.input) {
                Ok(n) => {
                    (self.pos, self.len) = (0, n);
                    return Ok(n != 0);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Top the bit buffer up to at least 56 bits, or to the end of the input.
    #[inline(always)]
    fn refill(&mut self) -> io::Result<()> {
        if let Some(word) = self.input[..self.len].get(self.pos..self.pos + 8) {
            // Bits above `count` are the bytes still to come, so OR-ing them in
            // again on the next refill changes nothing.
            self.bits |= u64::from_le_bytes(word.try_into().unwrap_or_default()) << self.count;
            self.pos += ((63 - self.count) >> 3) as usize;
            self.count |= 56;
            return Ok(());
        }
        while self.count <= 56 && self.more()? {
            self.bits |= u64::from(self.input[self.pos]) << self.count;
            self.pos += 1;
            self.count += 8;
        }
        Ok(())
    }

    #[inline(always)]
    fn consume(&mut self, n: u32) -> io::Result<()> {
        if n > self.count {
            return Err(truncated("incomplete deflate stream"));
        }
        self.bits >>= n;
        self.count -= n;
        Ok(())
    }

    #[inline(always)]
    fn take(&mut self, n: u32) -> io::Result<u32> {
        let v = self.bits as u32 & ((1u32 << n) - 1);
        self.consume(n)?;
        Ok(v)
    }

    /// `take` for the slow places, which have not refilled.
    fn get(&mut self, n: u32) -> io::Result<u32> {
        if self.count < n {
            self.refill()?;
        }
        self.take(n)
    }

    /// One Huffman symbol. The caller has refilled.
    #[inline(always)]
    fn symbol(&mut self, table: &Table) -> io::Result<u32> {
        let e = table.lookup(self.bits);
        if kind(e) == INVALID {
            // With fewer bits than the longest code this may just be cut off.
            return Err(if self.count < 15 {
                truncated("incomplete deflate stream")
            } else {
                invalid("invalid deflate symbol")
            });
        }
        self.consume(e & 31)?;
        Ok(e)
    }
}

#[derive(Clone, Copy)]
enum State {
    Header,
    Stored(usize),
    Codes,
    Done,
}

pub struct Inflate<R> {
    bits: Bits<R>,
    /// The last 32 KiB of output followed by what is being decoded.
    out: Box<[u8]>,
    written: usize,
    served: usize,
    state: State,
    last: bool,
    literals: Table,
    distances: Table,
    /// A failure found while decoding, reported once the bytes before it are out.
    error: Option<(io::ErrorKind, String)>,
}

impl<R: Read> Inflate<R> {
    pub fn new(src: R) -> Self {
        Inflate {
            bits: Bits {
                src,
                input: vec![0; IN].into_boxed_slice(),
                pos: 0,
                len: 0,
                bits: 0,
                count: 0,
            },
            out: vec![0; OUT].into_boxed_slice(),
            written: 0,
            served: 0,
            state: State::Header,
            last: false,
            literals: Table::default(),
            distances: Table::default(),
            error: None,
        }
    }

    /// The next byte outside the deflate data: a wrapper's header or trailer.
    /// Only valid before the first `read` or after it returned 0.
    pub fn byte(&mut self) -> io::Result<u8> {
        let b = &mut self.bits;
        let odd = b.count % 8;
        b.bits >>= odd;
        b.count -= odd;
        if b.count > 0 {
            return Ok(b.take(8)? as u8);
        }
        b.bits = 0;
        if !b.more()? {
            return Err(truncated("unexpected end of file"));
        }
        b.pos += 1;
        Ok(b.input[b.pos - 1])
    }

    /// Decode until the buffer is full or the stream ends.
    fn fill(&mut self) -> io::Result<()> {
        if self.written > WINDOW {
            self.out.copy_within(self.written - WINDOW..self.written, 0);
            self.written = WINDOW;
            self.served = WINDOW;
        }
        while self.written < LIMIT {
            match self.state {
                State::Header => self.block_header()?,
                State::Stored(left) => self.stored(left)?,
                State::Codes => self.codes()?,
                State::Done => break,
            }
        }
        Ok(())
    }

    fn end_block(&mut self) {
        self.state = if self.last {
            State::Done
        } else {
            State::Header
        };
    }

    fn block_header(&mut self) -> io::Result<()> {
        self.last = self.bits.get(1)? == 1;
        match self.bits.get(2)? {
            0 => {
                let odd = self.bits.count % 8;
                self.bits.consume(odd)?;
                let len = self.bits.get(16)?;
                if self.bits.get(16)? != len ^ 0xffff {
                    return Err(invalid("invalid stored block lengths"));
                }
                self.state = State::Stored(len as usize);
            }
            1 => {
                let mut lengths = [8u8; 288];
                lengths[144..256].fill(9);
                lengths[256..280].fill(7);
                self.literals.build(&lengths, Alphabet::Literals)?;
                self.distances.build(&[5; 32], Alphabet::Distances)?;
                self.state = State::Codes;
            }
            2 => {
                self.dynamic_tables()?;
                self.state = State::Codes;
            }
            _ => return Err(invalid("invalid deflate block type")),
        }
        Ok(())
    }

    fn dynamic_tables(&mut self) -> io::Result<()> {
        const ORDER: [usize; 19] = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];
        let literals = self.bits.get(5)? as usize + 257;
        let distances = self.bits.get(5)? as usize + 1;
        let codes = self.bits.get(4)? as usize + 4;
        if literals > 286 || distances > 30 {
            return Err(invalid("too many length or distance symbols"));
        }
        let mut lengths = [0u8; 19];
        for &i in &ORDER[..codes] {
            lengths[i] = self.bits.get(3)? as u8;
        }
        let mut table = Table::default();
        table.build(&lengths, Alphabet::CodeLengths)?;

        let total = literals + distances;
        let mut all = [0u8; 286 + 30];
        let mut n = 0;
        while n < total {
            self.bits.refill()?;
            let sym = self.bits.symbol(&table)? >> 16;
            let (value, repeat) = match sym {
                16 => {
                    if n == 0 {
                        return Err(invalid("invalid code length repeat"));
                    }
                    (all[n - 1], 3 + self.bits.take(2)?)
                }
                17 => (0, 3 + self.bits.take(3)?),
                18 => (0, 11 + self.bits.take(7)?),
                len => (len as u8, 1),
            };
            let end = n + repeat as usize;
            if end > total {
                return Err(invalid("invalid code length repeat"));
            }
            all[n..end].fill(value);
            n = end;
        }
        if all[256] == 0 {
            return Err(invalid("missing end-of-block code"));
        }
        self.literals.build(&all[..literals], Alphabet::Literals)?;
        self.distances
            .build(&all[literals..total], Alphabet::Distances)
    }

    fn stored(&mut self, mut left: usize) -> io::Result<()> {
        let b = &mut self.bits;
        // Whole bytes already sitting in the bit buffer come first.
        while left > 0 && b.count >= 8 && self.written < LIMIT {
            self.out[self.written] = b.take(8)? as u8;
            self.written += 1;
            left -= 1;
        }
        if b.count == 0 {
            b.bits = 0;
            while left > 0 && self.written < LIMIT {
                if !b.more()? {
                    return Err(truncated("incomplete deflate stream"));
                }
                let n = left.min(b.len - b.pos).min(LIMIT - self.written);
                self.out[self.written..self.written + n]
                    .copy_from_slice(&b.input[b.pos..b.pos + n]);
                b.pos += n;
                self.written += n;
                left -= n;
            }
        }
        if left == 0 {
            self.end_block();
        } else {
            self.state = State::Stored(left);
        }
        Ok(())
    }

    fn codes(&mut self) -> io::Result<()> {
        let mut w = self.written;
        let result = loop {
            if w >= LIMIT {
                break Ok(false);
            }
            match self.step(&mut w) {
                Ok(false) => {}
                other => break other,
            }
        };
        // Kept even on failure: what decoded before it is real.
        self.written = w;
        if result? {
            self.end_block();
        }
        Ok(())
    }

    /// One or two literals, one match, or the end of the block (true).
    #[inline(always)]
    fn step(&mut self, w: &mut usize) -> io::Result<bool> {
        // 48 bits cover the longest match: 15 + 5 extra + 15 + 13 extra.
        self.bits.refill()?;
        let e = self.bits.symbol(&self.literals)?;
        if kind(e) == LITERAL {
            self.out[*w] = (e >> 16) as u8;
            *w += 1;
            let e = self.literals.lookup(self.bits.bits);
            if kind(e) == LITERAL && e & 31 <= self.bits.count {
                self.bits.consume(e & 31)?;
                self.out[*w] = (e >> 16) as u8;
                *w += 1;
            }
            return Ok(false);
        }
        if kind(e) == END {
            return Ok(true);
        }
        let len = ((e >> 16) + self.bits.take(e >> 8 & 31)?) as usize;
        let d = self.bits.symbol(&self.distances)?;
        let dist = ((d >> 16) + self.bits.take(d >> 8 & 31)?) as usize;
        // The buffer holds all output so far, or at least a full window of it.
        if dist > *w {
            return Err(invalid("invalid distance too far back"));
        }
        let (dst, src) = (*w, *w - dist);
        if dist >= 8 {
            let mut i = 0;
            while i < len {
                let chunk: [u8; 8] = self.out[src + i..src + i + 8]
                    .try_into()
                    .unwrap_or_default();
                self.out[dst + i..dst + i + 8].copy_from_slice(&chunk);
                i += 8;
            }
        } else if dist == 1 {
            let byte = self.out[src];
            self.out[dst..dst + len].fill(byte);
        } else {
            for i in 0..len {
                self.out[dst + i] = self.out[src + i];
            }
        }
        *w += len;
        Ok(false)
    }
}

impl<R: Read> Read for Inflate<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let pending = &self.out[self.served..self.written];
            if !pending.is_empty() {
                let n = pending.len().min(buf.len());
                buf[..n].copy_from_slice(&pending[..n]);
                self.served += n;
                return Ok(n);
            }
            if let Some((kind, msg)) = &self.error {
                return Err(io::Error::new(*kind, msg.clone()));
            }
            if matches!(self.state, State::Done) {
                return Ok(0);
            }
            if let Err(e) = self.fill() {
                self.error = Some((e.kind(), e.to_string()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Inflate;
    use std::io::{self, Read};

    fn inflate(data: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        Inflate::new(data).read_to_end(&mut out)?;
        Ok(out)
    }

    /// Bits LSB-first, the way deflate packs them.
    fn pack(fields: &[(u32, u32)]) -> Vec<u8> {
        let (mut out, mut bits, mut n) = (Vec::new(), 0u64, 0);
        for &(value, len) in fields {
            bits |= u64::from(value) << n;
            n += len;
            while n >= 8 {
                out.push(bits as u8);
                bits >>= 8;
                n -= 8;
            }
        }
        if n > 0 {
            out.push(bits as u8);
        }
        out
    }

    #[test]
    fn stored_fixed_and_overlapping_match() {
        let stored = [1, 3, 0, 0xfc, 0xff, b'a', b'b', b'c'];
        assert_eq!(inflate(&stored).unwrap(), b"abc");
        // zlib's raw stream for "abcabcabcabc": three literals and a match.
        let fixed = [0x4b, 0x4c, 0x4a, 0x4e, 0x84, 0x21, 0x00];
        assert_eq!(inflate(&fixed).unwrap(), b"abcabcabcabc");
    }

    #[test]
    fn refuses_what_zlib_refuses() {
        // Block type 3.
        assert!(inflate(&[7]).is_err());
        // A match before any output: fixed block, length 3, distance 1.
        assert!(inflate(&pack(&[(1, 1), (1, 2), (0x40, 7), (0, 5), (0, 7)])).is_err());
        // Code-length code with every length 1: over-subscribed.
        let mut over = vec![(1, 1), (2, 2), (0, 5), (0, 5), (15, 4)];
        over.extend([(1, 3); 19]);
        assert!(inflate(&pack(&over)).is_err());
        // Stored length check.
        assert!(inflate(&[1, 3, 0, 0, 0, b'a', b'b', b'c']).is_err());
    }

    #[test]
    fn every_truncation_is_an_error() {
        let whole = [0x4b, 0x4c, 0x4a, 0x4e, 0x84, 0x21, 0x00];
        for n in 0..whole.len() - 1 {
            assert!(inflate(&whole[..n]).is_err(), "{n}");
        }
    }

    #[test]
    fn a_bomb_is_bounded_by_take() {
        // A fixed block that repeats one zero byte for as long as the input lasts.
        let mut fields = vec![(1, 1), (1, 2), (0b0000_1100, 8)];
        // Length 258 (code 285 = 11000101, sent reversed), distance 1.
        fields.extend([(0b1010_0011, 8), (0, 5)].repeat(100_000));
        fields.push((0, 7));
        let data = pack(&fields);
        let mut out = Vec::new();
        Inflate::new(&data[..])
            .take(1000)
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, [0; 1000]);
        assert_eq!(inflate(&data).unwrap().len(), 1 + 258 * 100_000);
    }
}
