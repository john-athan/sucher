//! CRC-32 as zip and gzip use it, sixteen bytes per step: a byte at a time would
//! cost more than inflating does.

const fn tables() -> [[u32; 256]; 16] {
    let mut t = [[0u32; 256]; 16];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[0][n] = c;
        n += 1;
    }
    let mut i = 1;
    while i < 16 {
        let mut n = 0;
        while n < 256 {
            let c = t[i - 1][n];
            t[i][n] = (c >> 8) ^ t[0][(c & 0xff) as usize];
            n += 1;
        }
        i += 1;
    }
    t
}

static TABLES: [[u32; 256]; 16] = tables();

#[derive(Default, Clone, Copy)]
pub struct Crc32(u32);

impl Crc32 {
    pub fn update(&mut self, data: &[u8]) {
        self.0 = !advance(!self.0, data);
    }

    pub fn sum(self) -> u32 {
        self.0
    }
}

fn advance(mut c: u32, data: &[u8]) -> u32 {
    let (blocks, rest) = data.as_chunks::<16>();
    for b in blocks {
        let mut x = *b;
        for (x, c) in x.iter_mut().zip(c.to_le_bytes()) {
            *x ^= c;
        }
        c = 0;
        for (i, &byte) in x.iter().enumerate() {
            c ^= TABLES[15 - i][byte as usize];
        }
    }
    rest.iter().fold(c, |c, &b| {
        (c >> 8) ^ TABLES[0][((c ^ u32::from(b)) & 0xff) as usize]
    })
}

#[cfg(test)]
mod tests {
    use super::Crc32;

    #[test]
    fn known_value_in_any_split() {
        let data = b"The quick brown fox jumps over the lazy dog";
        for cut in 0..data.len() {
            let mut c = Crc32::default();
            c.update(&data[..cut]);
            c.update(&data[cut..]);
            assert_eq!(c.sum(), 0x414f_a339);
        }
    }
}
