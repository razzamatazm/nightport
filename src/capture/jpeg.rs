//! Baseline JPEG to packed 4:2:2, for the compressed modes of UVC devices.
//!
//! Windows hands a device's MJPEG stream over as it came off the wire.
//! Decoding it here rather than in a system decoder has two uses. The code
//! values reach the app exactly as the device sent them, so there is no
//! second range compression to undo as there is on macOS. And the ShadowCast
//! puts a restart marker after every block group, which lets one frame be
//! decoded by several cores at once: a frame is ready sooner, where decoding
//! whole frames side by side would only raise the rate.

use rayon::prelude::*;

/// Where each coefficient of a block's stream goes, column first: the
/// transform below wants its input transposed.
const ZIGZAG: [u8; 64] = [
    0, 8, 1, 2, 9, 16, 24, 17, 10, 3, 4, 11, 18, 25, 32, 40, 33, 26, 19, 12, 5, 6, 13, 20, 27, 34, 41, 48, 56, 49, 42,
    35, 28, 21, 14, 7, 15, 22, 29, 36, 43, 50, 57, 58, 51, 44, 37, 30, 23, 31, 38, 45, 52, 59, 60, 53, 46, 39, 47, 54,
    61, 62, 55, 63,
];

/// How many bits the first-stage Huffman table looks at.
const FAST: u32 = 9;

#[derive(Clone)]
struct Huffman {
    /// Code length and symbol for every code of up to `FAST` bits; length 0 for longer ones.
    fast: Box<[(u8, u8); 1 << FAST]>,
    /// For each length, one past the largest code, left-aligned to 16 bits.
    limit: [u32; 18],
    /// For each length, what to add to a code to get its symbol's index.
    offset: [i32; 17],
    symbols: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u8], symbols: &[u8]) -> Option<Self> {
        let total: usize = counts.iter().map(|c| usize::from(*c)).sum();
        if counts.len() != 16 || symbols.len() < total || total > 256 {
            return None;
        }
        let mut table = Self {
            fast: Box::new([(0, 0); 1 << FAST]),
            limit: [0; 18],
            offset: [0; 17],
            symbols: symbols[..total].to_vec(),
        };
        let (mut code, mut index) = (0u32, 0usize);
        for length in 1..=16u32 {
            let count = u32::from(counts[length as usize - 1]);
            if code + count > 1 << length {
                return None;
            }
            table.offset[length as usize] = index as i32 - code as i32;
            for _ in 0..count {
                if length <= FAST {
                    let first = (code << (FAST - length)) as usize;
                    for slot in &mut table.fast[first..first + (1 << (FAST - length))] {
                        *slot = (length as u8, table.symbols[index]);
                    }
                }
                code += 1;
                index += 1;
            }
            table.limit[length as usize] = code << (16 - length);
            code <<= 1;
        }
        table.limit[17] = u32::MAX;
        Some(table)
    }
}

/// The tables a stream may leave out, as many webcams do: those of the
/// standard's Annex K.
fn standard_tables() -> [[Option<Huffman>; 4]; 2] {
    const DC: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    const DC_LUMA: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
    const DC_CHROMA: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
    const AC_LUMA: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
    const AC_CHROMA: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
    const AC_LUMA_SYMBOLS: [u8; 162] = [
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71,
        0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72,
        0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37,
        0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
        0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83,
        0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3,
        0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
        0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
        0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
    ];
    const AC_CHROMA_SYMBOLS: [u8; 162] = [
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22,
        0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1,
        0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36,
        0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58,
        0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a,
        0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a,
        0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba,
        0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
        0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
    ];
    [
        [Huffman::new(&DC_LUMA, &DC), Huffman::new(&DC_CHROMA, &DC), None, None],
        [Huffman::new(&AC_LUMA, &AC_LUMA_SYMBOLS), Huffman::new(&AC_CHROMA, &AC_CHROMA_SYMBOLS), None, None],
    ]
}

#[derive(Clone, Copy, Default)]
struct Component {
    id: u8,
    /// Blocks across and down in one block group.
    across: usize,
    down: usize,
    quant: usize,
    dc: usize,
    ac: usize,
}

struct Header<'a> {
    width: usize,
    height: usize,
    components: [Component; 3],
    /// One for a grey picture, otherwise three.
    count: usize,
    quant: [[f32; 64]; 4],
    huffman: [[Option<Huffman>; 4]; 2],
    /// Block groups between restart markers, or 0 for none.
    restart: usize,
    /// The coded picture and whatever follows it.
    scan: &'a [u8],
}

/// Decodes a device's frames, keeping its tables between them.
pub struct Decoder {
    standard: [[Option<Huffman>; 4]; 2],
}

fn be16(data: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?)))
}

impl Decoder {
    pub fn new() -> Self {
        Self { standard: standard_tables() }
    }

    fn header<'a>(&self, data: &'a [u8]) -> Result<Header<'a>, &'static str> {
        const SHORT: &str = "JPEG cut short";
        if !data.starts_with(&[0xff, 0xd8]) {
            return Err("not a JPEG");
        }
        let mut header = Header {
            width: 0,
            height: 0,
            components: Default::default(),
            count: 0,
            quant: [[0.0; 64]; 4],
            huffman: self.standard.clone(),
            restart: 0,
            scan: &[],
        };
        let mut at = 2;
        loop {
            // Markers may be padded with any number of 0xff bytes.
            while data.get(at + 1) == Some(&0xff) {
                at += 1;
            }
            if data.get(at) != Some(&0xff) {
                return Err(SHORT);
            }
            let kind = *data.get(at + 1).ok_or(SHORT)?;
            let length = be16(data, at + 2).ok_or(SHORT)?;
            let mut body = data.get(at + 4..at + 2 + length).ok_or(SHORT)?;
            at += 2 + length;
            match kind {
                0xdb => {
                    while let Some((&which, rest)) = body.split_first() {
                        let wide = which >> 4 != 0;
                        let size = if wide { 128 } else { 64 };
                        let (values, rest) = rest.split_at_checked(size).ok_or(SHORT)?;
                        let table = header.quant.get_mut(usize::from(which & 15)).ok_or("bad table")?;
                        for (i, slot) in ZIGZAG.iter().enumerate() {
                            let value = if wide { be16(values, i * 2).ok_or(SHORT)? } else { usize::from(values[i]) };
                            let slot = usize::from(*slot);
                            table[slot] = value as f32 * SCALE[slot / 8] * SCALE[slot % 8] / 8.0;
                        }
                        body = rest;
                    }
                }
                0xc4 => {
                    while let Some((&which, rest)) = body.split_first() {
                        let (counts, rest) = rest.split_at_checked(16).ok_or(SHORT)?;
                        let total = counts.iter().map(|c| usize::from(*c)).sum();
                        let (symbols, rest) = rest.split_at_checked(total).ok_or(SHORT)?;
                        let class = header.huffman.get_mut(usize::from(which >> 4)).ok_or("bad table")?;
                        let slot = class.get_mut(usize::from(which & 15)).ok_or("bad table")?;
                        *slot = Some(Huffman::new(counts, symbols).ok_or("bad table")?);
                        body = rest;
                    }
                }
                0xc0 | 0xc1 => {
                    if body.len() < 6 || body[0] != 8 {
                        return Err("not an 8-bit JPEG");
                    }
                    (header.height, header.width) = (be16(body, 1).ok_or(SHORT)?, be16(body, 3).ok_or(SHORT)?);
                    header.count = usize::from(body[5]);
                    if !matches!(header.count, 1 | 3) || body.len() < 6 + header.count * 3 {
                        return Err("unsupported JPEG components");
                    }
                    for (component, spec) in header.components.iter_mut().zip(body[6..].chunks_exact(3)) {
                        component.id = spec[0];
                        component.across = usize::from(spec[1] >> 4);
                        component.down = usize::from(spec[1] & 15);
                        component.quant = usize::from(spec[2] & 3);
                    }
                }
                0xc2..=0xcf if kind != 0xc8 && kind != 0xcc => return Err("not a baseline JPEG"),
                0xdd => header.restart = be16(body, 0).ok_or(SHORT)?,
                0xda => {
                    if usize::from(*body.first().ok_or(SHORT)?) != header.count {
                        return Err("unsupported JPEG scan");
                    }
                    for spec in body[1..].chunks_exact(2).take(header.count) {
                        let component =
                            header.components.iter_mut().find(|c| c.id == spec[0]).ok_or("bad JPEG scan")?;
                        (component.dc, component.ac) = (usize::from(spec[1] >> 4) & 3, usize::from(spec[1] & 3));
                    }
                    header.scan = &data[at..];
                    break;
                }
                0xd9 => return Err("JPEG holds no picture"),
                _ => {}
            }
        }
        if header.count == 1 {
            // A lone component is coded a block at a time whatever its factors say.
            (header.components[0].across, header.components[0].down) = (1, 1);
        }
        let [luma, cb, cr] = header.components;
        let luma_fits = matches!((luma.across, luma.down), (1 | 2, 1 | 2));
        // Some encoders write 4:2:2 in groups two blocks tall, with chroma as fine as luma downwards.
        let chroma_fits = header.count == 1
            || (cb.down == cr.down && [cb, cr].iter().all(|c| c.across == 1 && matches!(c.down, 1 | 2)))
                && cb.down <= luma.down;
        if header.width == 0 || header.height == 0 || !header.width.is_multiple_of(2) || !luma_fits || !chroma_fits {
            return Err("unsupported JPEG layout");
        }
        Ok(header)
    }

    /// Whether a frame has restart markers, which let `decode` share it out
    /// between cores. `None` if it cannot be read.
    pub fn divides(&self, data: &[u8]) -> Option<bool> {
        self.header(data).ok().map(|h| h.restart != 0)
    }

    /// Decode a frame that must be `width` by `height` into `out` as Y0 Cb
    /// Y1 Cr, `width * 2` bytes a row. Code values are not rescaled.
    pub fn decode(&self, data: &[u8], width: usize, height: usize, out: &mut Vec<u8>) -> Result<(), &'static str> {
        let header = self.header(data)?;
        if (header.width, header.height) != (width, height) {
            return Err("JPEG is not the size of the mode");
        }
        for component in &header.components[..header.count] {
            if header.huffman[0][component.dc].is_none() || header.huffman[1][component.ac].is_none() {
                return Err("JPEG table missing");
            }
        }
        let (group_w, group_h) = (header.components[0].across * 8, header.components[0].down * 8);
        let (groups_across, groups_down) = (width.div_ceil(group_w), height.div_ceil(group_h));
        let segments = segments(header.scan);
        let interval = if header.restart == 0 { groups_across * groups_down } else { header.restart };
        if segments.len() < (groups_across * groups_down).div_ceil(interval) {
            return Err("JPEG cut short");
        }
        out.resize(width * 2 * height, 0);

        // Work is split at rows of block groups that begin right after a restart marker. The strips
        // are a few times more than there are cores, so that one slow core does not hold the frame up.
        let strips = if header.restart == 0 { 1 } else { rayon::current_num_threads() * 3 };
        let mut every = groups_down.div_ceil(strips.max(1));
        while every < groups_down && !(every * groups_across).is_multiple_of(interval) {
            every += 1;
        }
        let strip_bytes = every * group_h * width * 2;
        let decode_strip = |(index, strip): (usize, &mut [u8])| {
            let first = index * every * groups_across / interval;
            decode_rows(&header, segments.get(first..).unwrap_or_default(), interval, groups_across, strip)
        };
        let whole = if strip_bytes >= out.len() {
            decode_strip((0, &mut out[..]))
        } else {
            out.par_chunks_mut(strip_bytes).enumerate().map(decode_strip).reduce(|| true, |a, b| a && b)
        };
        whole.then_some(()).ok_or("JPEG damaged")
    }
}

/// The stretches of coded data between restart markers.
fn segments(scan: &[u8]) -> Vec<&[u8]> {
    let mut found = Vec::with_capacity(1024);
    let mut start = 0;
    for at in memchr::memchr_iter(0xff, scan) {
        match scan.get(at + 1) {
            // A stuffed 0xff data byte, or padding before a marker.
            Some(0x00 | 0xff) => {}
            Some(0xd0..=0xd7) => {
                found.push(&scan[start..at]);
                start = at + 2;
            }
            // Any other marker ends the picture.
            _ => {
                found.push(&scan[start..at]);
                return found;
            }
        }
    }
    found.push(&scan[start..]);
    found
}

/// Reads one restart segment's bits. Past its end it reads zeros.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    /// The next bits, from the top.
    buffer: u64,
    held: u32,
    /// Bits made up past the end.
    spent: u32,
}

impl<'a> Bits<'a> {
    #[inline(always)]
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0, buffer: 0, held: 0, spent: 0 }
    }

    /// Hold at least 32 bits.
    #[inline(always)]
    fn fill(&mut self) {
        if self.held >= 32 {
            return;
        }
        if let Some(next) = self.data.get(self.at..self.at + 4) {
            let word = u32::from_be_bytes([next[0], next[1], next[2], next[3]]);
            // No byte of the four is 0xff, so none is stuffed.
            if (word & 0x8080_8080 & (!word).wrapping_sub(0x0101_0101)) == 0 {
                self.buffer |= u64::from(word) << (32 - self.held);
                self.held += 32;
                self.at += 4;
                return;
            }
        }
        while self.held <= 56 {
            let byte = match self.data.get(self.at) {
                Some(&byte) => {
                    self.at += if byte == 0xff { 2 } else { 1 };
                    byte
                }
                None => {
                    self.spent += 8;
                    0
                }
            };
            self.buffer |= u64::from(byte) << (56 - self.held);
            self.held += 8;
        }
    }

    #[inline(always)]
    fn skip(&mut self, count: u32) {
        self.buffer <<= count;
        self.held -= count;
    }

    #[inline(always)]
    fn symbol(&mut self, table: &Huffman) -> Option<u8> {
        let (length, symbol) = table.fast[(self.buffer >> (64 - FAST)) as usize];
        if length != 0 {
            self.skip(u32::from(length));
            return Some(symbol);
        }
        let code = (self.buffer >> 48) as u32;
        let mut length = FAST as usize + 1;
        while code >= table.limit[length] {
            length += 1;
        }
        if length > 16 {
            return None;
        }
        let index = (code >> (16 - length)) as i32 + table.offset[length];
        self.skip(length as u32);
        table.symbols.get(index as usize).copied()
    }

    /// A signed value stored in `size` bits, 1 to 15.
    #[inline(always)]
    fn value(&mut self, size: u32) -> i32 {
        let raw = (self.buffer >> (64 - size)) as i32;
        self.skip(size);
        // A leading zero bit marks a negative value.
        if raw >> (size - 1) == 0 {
            raw - (1 << size) + 1
        } else {
            raw
        }
    }
}

type Block = [[f32; 8]; 8];

/// Scale factors of the Arai, Agui and Nakajima transform, folded into the
/// quantisation tables.
const SCALE: [f32; 8] = [1.0, 1.387_039_9, 1.306_563, 1.175_875_6, 1.0, 0.785_694_96, 0.541_196_1, 0.275_899_38];

/// One dimension of the inverse transform, on eight columns at once.
#[inline(always)]
#[allow(clippy::needless_range_loop)] // `i` picks the column out of every row.
fn transform(b: &mut Block) {
    const SQRT2: f32 = std::f32::consts::SQRT_2;
    for i in 0..8 {
        let (t10, t11) = (b[0][i] + b[4][i], b[0][i] - b[4][i]);
        let t13 = b[2][i] + b[6][i];
        let t12 = (b[2][i] - b[6][i]) * SQRT2 - t13;
        let (t0, t3, t1, t2) = (t10 + t13, t10 - t13, t11 + t12, t11 - t12);

        let (z13, z10) = (b[5][i] + b[3][i], b[5][i] - b[3][i]);
        let (z11, z12) = (b[1][i] + b[7][i], b[1][i] - b[7][i]);
        let t7 = z11 + z13;
        let z5 = (z10 + z12) * 1.847_759_1;
        let t6 = z5 - z10 * 2.613_126 - t7;
        let t5 = (z11 - z13) * SQRT2 - t6;
        let t4 = z5 - z12 * 1.082_392_2 - t5;

        (b[0][i], b[7][i]) = (t0 + t7, t0 - t7);
        (b[1][i], b[6][i]) = (t1 + t6, t1 - t6);
        (b[2][i], b[5][i]) = (t2 + t5, t2 - t5);
        (b[3][i], b[4][i]) = (t3 + t4, t3 - t4);
    }
}

/// Coefficients (transposed) to samples.
#[inline(always)]
fn samples(mut b: Block) -> [[u8; 8]; 8] {
    transform(&mut b);
    let mut turned = [[0.0; 8]; 8];
    for (y, row) in turned.iter_mut().enumerate() {
        for (x, v) in row.iter_mut().enumerate() {
            *v = b[x][y];
        }
    }
    transform(&mut turned);
    turned.map(|row| {
        row.map(|v| {
            // Adding this much leaves the rounded value in the low bits, which the compiler can do
            // to a whole row at once where a cast it cannot.
            const ROUND: f32 = 12_582_912.0;
            ((v + 128.0).clamp(0.0, 255.0) + ROUND).to_bits() as u8
        })
    })
}

/// Read one block and turn it into samples. `None` if the stream makes no sense.
#[inline(always)]
fn block(bits: &mut Bits, dc: &Huffman, ac: &Huffman, quant: &[f32; 64], predicted: &mut i32) -> Option<[[u8; 8]; 8]> {
    bits.fill();
    let size = u32::from(bits.symbol(dc)?);
    if size > 15 {
        return None;
    }
    if size > 0 {
        *predicted = predicted.wrapping_add(bits.value(size));
    }
    let level = *predicted as f32 * quant[0];
    let mut coefficients = [[0.0f32; 8]; 8];
    let (mut at, mut flat) = (1, true);
    while at < 64 {
        bits.fill();
        let symbol = bits.symbol(ac)?;
        let (run, size) = (usize::from(symbol >> 4), u32::from(symbol & 15));
        if size == 0 {
            if run != 15 {
                break;
            }
            at += 16;
            continue;
        }
        at += run;
        let slot = usize::from(*ZIGZAG.get(at)?);
        coefficients[slot / 8][slot % 8] = bits.value(size) as f32 * quant[slot];
        flat = false;
        at += 1;
    }
    if flat {
        return Some([[(level + 128.0).round().clamp(0.0, 255.0) as u8; 8]; 8]);
    }
    coefficients[0][0] = level;
    Some(samples(coefficients))
}

fn decode_rows(header: &Header, segments: &[&[u8]], interval: usize, across: usize, out: &mut [u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("bmi2") {
        // The same code, compiled for wider vectors.
        #[target_feature(enable = "avx2,bmi1,bmi2")]
        fn wide(header: &Header, segments: &[&[u8]], interval: usize, across: usize, out: &mut [u8]) -> bool {
            decode_rows_with(header, segments, interval, across, out).is_some()
        }
        // SAFETY: the processor has just been found to have the features `wide` is compiled for.
        return unsafe { wide(header, segments, interval, across, out) };
    }
    decode_rows_with(header, segments, interval, across, out).is_some()
}

/// Decode whole rows of block groups into `out`. The first segment begins
/// at the first group of the first row.
#[inline(always)]
fn decode_rows_with(header: &Header, segments: &[&[u8]], interval: usize, across: usize, out: &mut [u8]) -> Option<()> {
    let stride = header.width * 2;
    let components = &header.components[..header.count];
    let (luma_across, luma_down) = (components[0].across, components[0].down);
    let chroma_down = components.get(1).map_or(1, |c| c.down);
    let (group_w, group_h) = (luma_across * 8, luma_down * 8);
    let tables: [(&Huffman, &Huffman, &[f32; 64]); 3] = {
        let of = |c: &Component| {
            Some((header.huffman[0][c.dc].as_ref()?, header.huffman[1][c.ac].as_ref()?, &header.quant[c.quant]))
        };
        let luma = of(&components[0])?;
        let chroma = |i: usize| components.get(i).map_or(Some(luma), of);
        [luma, chroma(1)?, chroma(2)?]
    };
    let mut segments = segments.iter();
    let mut bits = Bits::new(&[]);
    let mut predicted = [0i32; 3];
    let mut left = 0;
    for rows in out.chunks_mut(group_h * stride) {
        for group in 0..across {
            if left == 0 {
                bits = Bits::new(segments.next()?);
                predicted = [0; 3];
                left = interval;
            }
            left -= 1;

            let mut luma = [[[0u8; 8]; 8]; 4];
            let (dc, ac, quant) = tables[0];
            for sample in luma.iter_mut().take(luma_across * luma_down) {
                *sample = block(&mut bits, dc, ac, quant, &mut predicted[0])?;
            }
            let mut chroma = [[[[128u8; 8]; 8]; 2]; 2];
            if components.len() == 3 {
                for (i, column) in chroma.iter_mut().enumerate() {
                    let (dc, ac, quant) = tables[i + 1];
                    for sample in column.iter_mut().take(chroma_down) {
                        *sample = block(&mut bits, dc, ac, quant, &mut predicted[i + 1])?;
                    }
                }
            }
            // More made-up bits than are still waiting to be read means some were used.
            if bits.spent > bits.held {
                return None;
            }

            let left_edge = group * group_w * 2;
            let shown = (group_w * 2).min(stride - left_edge);
            for (y, row) in rows.chunks_exact_mut(stride).enumerate() {
                let mut line = [0u8; 32];
                let chroma_row = y * chroma_down / luma_down;
                let [cb, cr] = [0, 1].map(|c| &chroma[c][chroma_row / 8][chroma_row % 8]);
                let blocks = &luma[y / 8 * luma_across..];
                if luma_across == 2 {
                    let (first, second) = (&blocks[0][y % 8], &blocks[1][y % 8]);
                    for i in 0..4 {
                        line[i * 4] = first[i * 2];
                        line[i * 4 + 2] = first[i * 2 + 1];
                        line[i * 4 + 16] = second[i * 2];
                        line[i * 4 + 18] = second[i * 2 + 1];
                    }
                    for i in 0..8 {
                        line[i * 4 + 1] = cb[i];
                        line[i * 4 + 3] = cr[i];
                    }
                } else {
                    let first = &blocks[0][y % 8];
                    // Chroma as fine as luma: two pixels share the mean of theirs.
                    let pair =
                        |c: &[u8; 8], i: usize| (u16::from(c[i * 2]) + u16::from(c[i * 2 + 1])).div_ceil(2) as u8;
                    for i in 0..4 {
                        line[i * 4..i * 4 + 4].copy_from_slice(&[
                            first[i * 2],
                            pair(cb, i),
                            first[i * 2 + 1],
                            pair(cr, i),
                        ]);
                    }
                }
                row[left_edge..left_edge + shown].copy_from_slice(&line[..shown]);
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// JPEGs of ffmpeg's test picture, and ffmpeg's own decode of each as
    /// packed 4:2:2. The first is laid out as the ShadowCast's are, with a
    /// restart marker after every block group; `testdata/make.sh` made them.
    const CASES: [(&str, &[u8], &[u8]); 4] = [
        ("4:2:2 with restarts", include_bytes!("testdata/422r.jpg"), include_bytes!("testdata/422r.yuyv")),
        ("4:2:2 in tall groups", include_bytes!("testdata/422.jpg"), include_bytes!("testdata/422.yuyv")),
        ("4:2:0", include_bytes!("testdata/420.jpg"), include_bytes!("testdata/420.yuyv")),
        ("4:4:4", include_bytes!("testdata/444.jpg"), include_bytes!("testdata/444.yuyv")),
    ];
    const SIZE: (usize, usize) = (96, 72);

    #[test]
    fn matches_a_reference_decoder_to_two_code_values() {
        let decoder = Decoder::new();
        let mut out = Vec::new();
        for (name, jpeg, want) in CASES {
            decoder.decode(jpeg, SIZE.0, SIZE.1, &mut out).expect(name);
            assert_eq!(out.len(), want.len(), "{name}");
            let worst = out.iter().zip(want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 2, "{name}: off by {worst}");
        }
    }

    #[test]
    fn strips_give_what_one_pass_gives() {
        let (_, jpeg, _) = CASES[0];
        let decoder = Decoder::new();
        assert_eq!(decoder.divides(jpeg), Some(true));
        assert_eq!(decoder.divides(CASES[1].1), Some(false));
        assert_eq!(decoder.divides(&jpeg[..20]), None);
        let decode = |threads: usize| {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            let mut out = Vec::new();
            pool.install(|| decoder.decode(jpeg, SIZE.0, SIZE.1, &mut out)).unwrap();
            out
        };
        assert_eq!(decode(1), decode(7));
    }

    #[test]
    fn damaged_frames_are_refused_and_never_panic() {
        let decoder = Decoder::new();
        let mut out = Vec::new();
        for (name, jpeg, _) in CASES {
            for cut in (0..jpeg.len() - 2).step_by(7) {
                let result = decoder.decode(&jpeg[..cut], SIZE.0, SIZE.1, &mut out);
                // Cutting only the last few bytes can leave a whole picture.
                assert!(result.is_err() || cut > jpeg.len() - 40, "{name} cut at {cut}");
            }
            for at in (2..jpeg.len()).step_by(3) {
                let mut bad = jpeg.to_vec();
                bad[at] ^= 0x5a;
                let _ = decoder.decode(&bad, SIZE.0, SIZE.1, &mut out);
            }
        }
        assert!(decoder.decode(CASES[0].1, 128, 72, &mut out).is_err(), "wrong size");
        assert!(decoder.decode(&[], 96, 72, &mut out).is_err());
    }

    /// Prints what a frame costs. Give it a JPEG as `NIGHTPORT_JPEG` and its
    /// size as `NIGHTPORT_JPEG_SIZE=3840x2160`, and run with
    /// `cargo test --release -- --ignored --nocapture time_per_jpeg`.
    #[test]
    #[ignore]
    fn time_per_jpeg() {
        let jpeg = std::fs::read(std::env::var("NIGHTPORT_JPEG").expect("NIGHTPORT_JPEG")).unwrap();
        let size = std::env::var("NIGHTPORT_JPEG_SIZE").expect("NIGHTPORT_JPEG_SIZE");
        let (w, h) = size.split_once('x').unwrap();
        let (w, h) = (w.parse().unwrap(), h.parse().unwrap());
        let decoder = Decoder::new();
        for threads in [1, 4, 8, 16] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            let mut out = Vec::new();
            pool.install(|| decoder.decode(&jpeg, w, h, &mut out)).unwrap();
            let mut times: Vec<f64> = (0..60)
                .map(|_| {
                    let began = std::time::Instant::now();
                    pool.install(|| decoder.decode(&jpeg, w, h, &mut out)).unwrap();
                    began.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            times.sort_by(f64::total_cmp);
            println!("{} KB, {threads} threads: median {:.2} ms, worst {:.2}", jpeg.len() / 1000, times[30], times[59]);
        }
    }
}
