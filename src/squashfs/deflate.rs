//! DEFLATE/zlib decompressor for SquashFS gzip blocks.
//!
//! Implements RFC 1950 zlib framing over RFC 1951 DEFLATE (stored, fixed and
//! dynamic Huffman blocks). The decoder writes into a bounded output buffer and
//! never allocates based on untrusted lengths beyond `max_out`.

use alloc::vec::Vec;

use kernel_core::{KernelError, KernelResult};

const MAX_BITS: usize = 15;
const LITLEN_SYMBOLS: usize = 288;
const DIST_SYMBOLS: usize = 32;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buffer: u32,
    bits: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            buffer: 0,
            bits: 0,
        }
    }

    fn read_bits(&mut self, count: u8) -> KernelResult<u32> {
        if count == 0 {
            return Ok(0);
        }
        while self.bits < count {
            if self.pos >= self.data.len() {
                return Err(KernelError::Corrupted);
            }
            self.buffer |= u32::from(self.data[self.pos]) << self.bits;
            self.pos += 1;
            self.bits += 8;
        }
        let mask = if count >= 32 {
            u32::MAX
        } else {
            (1u32 << count) - 1
        };
        let value = self.buffer & mask;
        self.buffer >>= count;
        self.bits -= count;
        Ok(value)
    }

    fn align_byte(&mut self) {
        let drop = self.bits % 8;
        if drop != 0 {
            self.buffer >>= drop;
            self.bits -= drop;
        }
    }
}

struct Huffman {
    counts: [u16; MAX_BITS + 1],
    symbols: Vec<u16>,
}

impl Huffman {
    fn from_lengths(lengths: &[u8]) -> KernelResult<Self> {
        let mut counts = [0u16; MAX_BITS + 1];
        for &length in lengths {
            if usize::from(length) > MAX_BITS {
                return Err(KernelError::Corrupted);
            }
            if length > 0 {
                counts[usize::from(length)] += 1;
            }
        }
        // Reject over-subscribed trees.
        let mut left: i32 = 1;
        for count in counts.iter().skip(1) {
            left <<= 1;
            left -= i32::from(*count);
            if left < 0 {
                return Err(KernelError::Corrupted);
            }
        }
        let mut offsets = [0usize; MAX_BITS + 2];
        let mut total = 0usize;
        for len in 1..=MAX_BITS {
            offsets[len] = total;
            total += usize::from(counts[len]);
        }
        let mut symbols = Vec::new();
        symbols
            .try_reserve_exact(total)
            .map_err(|_| KernelError::NoMemory)?;
        symbols.resize(total, 0);
        let mut cursor = offsets;
        for (symbol, &length) in lengths.iter().enumerate() {
            if length == 0 {
                continue;
            }
            let bucket = usize::from(length);
            let index = cursor[bucket];
            symbols[index] = symbol as u16;
            cursor[bucket] += 1;
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader) -> KernelResult<u16> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index = 0usize;
        for len in 1..=MAX_BITS {
            code |= reader.read_bits(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                let position = index + (code - first) as usize;
                return self
                    .symbols
                    .get(position)
                    .copied()
                    .ok_or(KernelError::Corrupted);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(KernelError::Corrupted)
    }
}

fn fixed_trees() -> KernelResult<(Huffman, Huffman)> {
    let mut lit_lengths = [0u8; LITLEN_SYMBOLS];
    for (symbol, length) in lit_lengths.iter_mut().enumerate() {
        *length = match symbol {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let dist_lengths = [5u8; DIST_SYMBOLS];
    Ok((
        Huffman::from_lengths(&lit_lengths)?,
        Huffman::from_lengths(&dist_lengths)?,
    ))
}

fn dynamic_trees(reader: &mut BitReader) -> KernelResult<(Huffman, Huffman)> {
    let hlit = reader.read_bits(5)? as usize + 257;
    let hdist = reader.read_bits(5)? as usize + 1;
    let hclen = reader.read_bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(KernelError::Corrupted);
    }
    let mut code_lengths = [0u8; 19];
    for index in 0..hclen {
        code_lengths[CODE_LENGTH_ORDER[index]] = reader.read_bits(3)? as u8;
    }
    let code_tree = Huffman::from_lengths(&code_lengths)?;
    let total = hlit + hdist;
    let mut lengths = Vec::new();
    lengths
        .try_reserve_exact(total)
        .map_err(|_| KernelError::NoMemory)?;
    while lengths.len() < total {
        let symbol = code_tree.decode(reader)?;
        match symbol {
            0..=15 => lengths.push(symbol as u8),
            16 => {
                let previous = *lengths.last().ok_or(KernelError::Corrupted)?;
                let repeat = reader.read_bits(2)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(KernelError::Corrupted);
                }
                for _ in 0..repeat {
                    lengths.push(previous);
                }
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(KernelError::Corrupted);
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                if lengths.len() + repeat > total {
                    return Err(KernelError::Corrupted);
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => return Err(KernelError::Corrupted),
        }
    }
    let lit = Huffman::from_lengths(&lengths[..hlit])?;
    let dist = Huffman::from_lengths(&lengths[hlit..])?;
    Ok((lit, dist))
}

fn inflate_into(data: &[u8], start: usize, max_out: usize) -> KernelResult<Vec<u8>> {
    let mut reader = BitReader::new(data, start);
    let mut output = Vec::new();
    let mut reserve = max_out.min(64 * 1024);
    output
        .try_reserve_exact(reserve)
        .map_err(|_| KernelError::NoMemory)?;
    let mut push = |output: &mut Vec<u8>, byte: u8| -> KernelResult<()> {
        if output.len() >= max_out {
            return Err(KernelError::Corrupted);
        }
        if output.len() == output.capacity() {
            reserve = reserve.saturating_mul(2).max(64).min(max_out);
            let extra = reserve.saturating_sub(output.len());
            output
                .try_reserve(extra)
                .map_err(|_| KernelError::NoMemory)?;
        }
        output.push(byte);
        Ok(())
    };
    loop {
        let final_block = reader.read_bits(1)? != 0;
        let block_type = reader.read_bits(2)?;
        match block_type {
            0 => {
                reader.align_byte();
                let len = reader.read_bits(16)? as usize;
                let nlen = reader.read_bits(16)? as usize;
                if len != (!nlen & 0xffff) {
                    return Err(KernelError::Corrupted);
                }
                for _ in 0..len {
                    let byte = reader.read_bits(8)? as u8;
                    push(&mut output, byte)?;
                }
            }
            1 | 2 => {
                let (lit, dist) = if block_type == 1 {
                    fixed_trees()?
                } else {
                    dynamic_trees(&mut reader)?
                };
                loop {
                    let symbol = lit.decode(&mut reader)?;
                    if symbol < 256 {
                        push(&mut output, symbol as u8)?;
                    } else if symbol == 256 {
                        break;
                    } else if symbol <= 285 {
                        let index = usize::from(symbol - 257);
                        let length = usize::from(LEN_BASE[index])
                            + reader.read_bits(LEN_EXTRA[index])? as usize;
                        let distance_symbol = dist.decode(&mut reader)? as usize;
                        if distance_symbol >= 30 {
                            return Err(KernelError::Corrupted);
                        }
                        let distance = usize::from(DIST_BASE[distance_symbol])
                            + reader.read_bits(DIST_EXTRA[distance_symbol])? as usize;
                        if distance == 0 || distance > output.len() {
                            return Err(KernelError::Corrupted);
                        }
                        for _ in 0..length {
                            let byte = output[output.len() - distance];
                            push(&mut output, byte)?;
                        }
                    } else {
                        return Err(KernelError::Corrupted);
                    }
                }
            }
            _ => return Err(KernelError::Corrupted),
        }
        if final_block {
            return Ok(output);
        }
    }
}

/// Decompress one zlib-wrapped DEFLATE stream with a bounded output size.
pub(crate) fn decompress_zlib(input: &[u8], max_out: usize) -> KernelResult<Vec<u8>> {
    if input.len() < 2 {
        return Err(KernelError::Corrupted);
    }
    let cmf = input[0];
    let flg = input[1];
    if cmf & 0x0f != 8 || cmf >> 4 > 7 {
        return Err(KernelError::Corrupted);
    }
    if (u16::from(cmf) << 8 | u16::from(flg)) % 31 != 0 {
        return Err(KernelError::Corrupted);
    }
    let mut start = 2usize;
    if flg & 0x20 != 0 {
        start += 4;
        if start > input.len() {
            return Err(KernelError::Corrupted);
        }
    }
    inflate_into(input, start, max_out)
}
