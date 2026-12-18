//! Pure-std raw DEFLATE codec (RFC 1951, no zlib/gzip wrapper).
//!
//! 1C stores `CONFIG` and compressed `PARAMS` blobs as raw DEFLATE streams:
//! `zlib.decompress(data, -15)` in Python inflates them; there is no zlib
//! header or Adler-32 trailer. The decoder supports all three RFC 1951 block
//! types: stored (BTYPE=00), fixed Huffman (01) and dynamic Huffman (10). The
//! encoder emits stored blocks and LZ77-compressed fixed-Huffman blocks, and
//! [`encode`] keeps whichever is smaller.

use std::io::Read;

const MAX_OUTPUT: usize = 64 * 1024 * 1024;
const MAX_BITS: usize = 15;
/// Maximum payload of one stored block (LEN is a little-endian u16).
const STORED_BLOCK_MAX: usize = 0xFFFF;

/// Encode `bytes` as a raw DEFLATE stream (RFC 1951, no zlib/gzip wrapper).
///
/// This is [`encode_best`]: it emits whichever of the stored and fixed-Huffman
/// encodings is smaller, so the result is never larger than the stored form and
/// every conforming DEFLATE decoder accepts it, including [`inflate_raw`].
pub fn encode(bytes: &[u8]) -> Vec<u8> {
    encode_best(bytes)
}

/// Encode `bytes` with the smaller of [`encode_stored`] and [`encode_fixed`].
///
/// Ties prefer the stored block: it decodes without Huffman table lookups.
pub fn encode_best(bytes: &[u8]) -> Vec<u8> {
    let stored = encode_stored(bytes);
    let fixed = encode_fixed(bytes);
    if fixed.len() < stored.len() {
        fixed
    } else {
        stored
    }
}

/// Encode `bytes` as stored DEFLATE blocks (`BFINAL`/`BTYPE=00` + `LEN`/`NLEN`).
///
/// Empty input becomes a single final empty block, so the output is always a
/// complete stream.
pub fn encode_stored(bytes: &[u8]) -> Vec<u8> {
    let blocks = bytes.len().div_ceil(STORED_BLOCK_MAX).max(1);
    let mut out = Vec::with_capacity(bytes.len() + blocks * 5);
    if bytes.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
        return out;
    }
    let mut chunks = bytes.chunks(STORED_BLOCK_MAX).peekable();
    while let Some(chunk) = chunks.next() {
        // Bits are written LSB first: BFINAL in bit 0, BTYPE=00 in bits 1..3,
        // the rest of the byte is padding up to the next byte boundary.
        out.push(if chunks.peek().is_none() { 0x01 } else { 0x00 });
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out
}

/// Shortest LZ77 match the encoder will emit.
const MIN_MATCH: usize = 3;
/// Longest LZ77 match DEFLATE can express.
const MAX_MATCH: usize = 258;
/// Back-reference window of DEFLATE.
const WINDOW_SIZE: usize = 32_768;
/// Hash table size (2^HASH_BITS entries) for 3-byte sequences.
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
/// How many hash-chain candidates to inspect before settling for the best match.
const MAX_CHAIN: usize = 64;
/// Sentinel for "no position" in the LZ77 hash chains.
const NONE: u32 = u32::MAX;

/// Encode `bytes` as one final fixed-Huffman block (BTYPE=01) with LZ77
/// back-references.
///
/// The whole input goes into a single block, so the output is a complete
/// stream. Match finding is greedy: the longest match in a 32 KiB window wins,
/// capped at 258 bytes.
pub fn encode_fixed(bytes: &[u8]) -> Vec<u8> {
    let tokens = lz77_tokens(bytes);
    let mut writer = BitWriter::new();
    writer.write_bits(1, 1); // BFINAL
    writer.write_bits(1, 2); // BTYPE=01, fixed Huffman
    for token in tokens {
        match token {
            Token::Literal(byte) => {
                let (code, len) = fixed_lit_code(u16::from(byte));
                writer.write_code(code, len);
            }
            Token::Match { length, distance } => {
                let (symbol, extra_bits, extra) = length_code(length);
                let (code, len) = fixed_lit_code(symbol);
                writer.write_code(code, len);
                writer.write_bits(u32::from(extra), extra_bits);
                let (symbol, extra_bits, extra) = distance_code(distance);
                writer.write_code(symbol, 5);
                writer.write_bits(u32::from(extra), extra_bits);
            }
        }
    }
    let (code, len) = fixed_lit_code(256); // end of block
    writer.write_code(code, len);
    writer.finish()
}

/// One LZ77 token of the encoded stream.
enum Token {
    Literal(u8),
    Match { length: usize, distance: usize },
}

/// Greedy LZ77 parse of `bytes` using a hash chain of 3-byte sequences.
fn lz77_tokens(data: &[u8]) -> Vec<Token> {
    if data.len() > u32::MAX as usize {
        // Positions are u32; for absurd inputs fall back to literals only.
        return data.iter().map(|&b| Token::Literal(b)).collect();
    }
    let mut tokens = Vec::with_capacity(data.len());
    let mut head = vec![NONE; HASH_SIZE];
    let mut prev = vec![NONE; data.len()];
    let mut pos = 0usize;
    while pos < data.len() {
        let (length, distance) = longest_match(&head, &prev, data, pos);
        if length >= MIN_MATCH {
            tokens.push(Token::Match { length, distance });
            let end = pos + length;
            while pos < end {
                insert_position(&mut head, &mut prev, data, pos);
                pos += 1;
            }
        } else {
            tokens.push(Token::Literal(data[pos]));
            insert_position(&mut head, &mut prev, data, pos);
            pos += 1;
        }
    }
    tokens
}

/// Hash the 3 bytes at `pos`; the caller guarantees `pos + 3 <= data.len()`.
fn hash3(data: &[u8], pos: usize) -> usize {
    let word = u32::from(data[pos])
        | (u32::from(data[pos + 1]) << 8)
        | (u32::from(data[pos + 2]) << 16);
    (word.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

/// Push `pos` onto the hash chain of its 3-byte prefix.
fn insert_position(head: &mut [u32], prev: &mut [u32], data: &[u8], pos: usize) {
    if pos + MIN_MATCH <= data.len() {
        let hash = hash3(data, pos);
        prev[pos] = head[hash];
        head[hash] = pos as u32;
    }
}

/// Longest match for `pos` among earlier positions in the window.
///
/// Returns `(length, distance)`, or `(0, 0)` when no match of at least
/// [`MIN_MATCH`] bytes exists.
fn longest_match(head: &[u32], prev: &[u32], data: &[u8], pos: usize) -> (usize, usize) {
    let max_len = MAX_MATCH.min(data.len() - pos);
    if max_len < MIN_MATCH {
        return (0, 0);
    }
    let mut candidate = head[hash3(data, pos)];
    let mut best_len = 0usize;
    let mut best_dist = 0usize;
    let mut chain = MAX_CHAIN;
    while candidate != NONE && chain > 0 {
        let cand = candidate as usize;
        let distance = pos - cand;
        if distance > WINDOW_SIZE {
            // Chains are ordered by decreasing position, so every older
            // candidate is further away too.
            break;
        }
        if best_len < max_len && data[cand + best_len] == data[pos + best_len] {
            let mut len = 0usize;
            while len < max_len && data[cand + len] == data[pos + len] {
                len += 1;
            }
            if len > best_len {
                best_len = len;
                best_dist = distance;
                if len >= max_len {
                    break;
                }
            }
        }
        candidate = prev[cand];
        chain -= 1;
    }
    if best_len >= MIN_MATCH {
        (best_len, best_dist)
    } else {
        (0, 0)
    }
}

/// Fixed-Huffman literal/length code for `symbol` (RFC 1951 3.2.6).
fn fixed_lit_code(symbol: u16) -> (u16, u8) {
    match symbol {
        0..=143 => (0x30 + symbol, 8),
        144..=255 => (0x190 + symbol - 144, 9),
        256..=279 => (symbol - 256, 7),
        _ => (0xC0 + symbol - 280, 8),
    }
}

/// Length symbol, extra-bit count and extra-bit value for a match `length`.
fn length_code(length: usize) -> (u16, u8, u16) {
    for i in (0..LEN_BASE.len()).rev() {
        if length >= LEN_BASE[i] as usize {
            return (
                257 + i as u16,
                LEN_EXTRA[i],
                (length - LEN_BASE[i] as usize) as u16,
            );
        }
    }
    // The matcher never produces lengths below MIN_MATCH.
    (257, 0, 0)
}

/// Distance symbol, extra-bit count and extra-bit value for `distance`.
fn distance_code(distance: usize) -> (u16, u8, u16) {
    for i in (0..DIST_BASE.len()).rev() {
        if distance >= DIST_BASE[i] as usize {
            return (
                i as u16,
                DIST_EXTRA[i],
                (distance - DIST_BASE[i] as usize) as u16,
            );
        }
    }
    (0, 0, 0)
}

/// Bit sink that packs values least significant bit first, as DEFLATE expects.
struct BitWriter {
    out: Vec<u8>,
    bits: u32,
    count: u8,
}

impl BitWriter {
    fn new() -> BitWriter {
        BitWriter {
            out: Vec::new(),
            bits: 0,
            count: 0,
        }
    }

    /// Append the low `count` bits of `value`, least significant bit first.
    ///
    /// Used for block headers, extra bits and stored lengths. `count` is at
    /// most 13 here, so the accumulator cannot overflow.
    fn write_bits(&mut self, value: u32, count: u8) {
        let mask = if count == 0 { 0 } else { (1u32 << count) - 1 };
        self.bits |= (value & mask) << self.count;
        self.count += count;
        while self.count >= 8 {
            self.out.push((self.bits & 0xFF) as u8);
            self.bits >>= 8;
            self.count -= 8;
        }
    }

    /// Append a Huffman code, most significant bit of the code first.
    fn write_code(&mut self, code: u16, len: u8) {
        let mut reversed = 0u16;
        let mut remaining = code;
        for _ in 0..len {
            reversed = (reversed << 1) | (remaining & 1);
            remaining >>= 1;
        }
        self.write_bits(u32::from(reversed), len);
    }

    /// Pad the final byte with zero bits and return the stream.
    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.out.push((self.bits & 0xFF) as u8);
        }
        self.out
    }
}

/// Inflate a raw DEFLATE stream (RFC 1951).
pub fn inflate_raw(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut reader = BitReader { data, bit_pos: 0 };
    let mut out = Vec::new();
    loop {
        let bfinal = reader.read_bits(1)? != 0;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => inflate_stored(&mut reader, &mut out)?,
            1 => {
                let lit = fixed_lit_tree()?;
                let dist = fixed_dist_tree()?;
                inflate_huffman(&mut reader, &mut out, &lit, &dist)?;
            }
            2 => {
                let (lit, dist) = read_dynamic_trees(&mut reader)?;
                inflate_huffman(&mut reader, &mut out, &lit, &dist)?;
            }
            _ => return Err("invalid DEFLATE block type 3".to_string()),
        }
        if bfinal {
            break;
        }
    }
    Ok(out)
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn read_bit(&mut self) -> Result<u32, String> {
        let byte_idx = self.bit_pos >> 3;
        if byte_idx >= self.data.len() {
            return Err("unexpected end of DEFLATE stream".to_string());
        }
        let bit = (self.data[byte_idx] >> (self.bit_pos & 7)) & 1;
        self.bit_pos += 1;
        Ok(bit as u32)
    }

    fn read_bits(&mut self, count: u8) -> Result<u32, String> {
        let mut value = 0u32;
        for i in 0..count {
            value |= self.read_bit()? << i;
        }
        Ok(value)
    }

    fn align_byte(&mut self) {
        self.bit_pos = (self.bit_pos + 7) & !7;
    }

    fn read_u16_aligned(&mut self) -> Result<u16, String> {
        let pos = self.bit_pos >> 3;
        if pos + 2 > self.data.len() {
            return Err("unexpected end of stored DEFLATE block".to_string());
        }
        let value = u16::from_le_bytes([self.data[pos], self.data[pos + 1]]);
        self.bit_pos += 16;
        Ok(value)
    }

    fn read_u8_aligned(&mut self) -> Result<u8, String> {
        let pos = self.bit_pos >> 3;
        if pos >= self.data.len() {
            return Err("unexpected end of stored DEFLATE block".to_string());
        }
        let value = self.data[pos];
        self.bit_pos += 8;
        Ok(value)
    }
}

/// Bit-level input shared by the in-memory and streaming inflaters.
trait BitSource {
    fn read_bit(&mut self) -> Result<u32, String>;
    fn read_bits(&mut self, count: u8) -> Result<u32, String>;
    fn align_byte(&mut self);
    fn read_u16_aligned(&mut self) -> Result<u16, String>;
    fn read_u8_aligned(&mut self) -> Result<u8, String>;
}

impl BitSource for BitReader<'_> {
    fn read_bit(&mut self) -> Result<u32, String> {
        BitReader::read_bit(self)
    }
    fn read_bits(&mut self, count: u8) -> Result<u32, String> {
        BitReader::read_bits(self, count)
    }
    fn align_byte(&mut self) {
        BitReader::align_byte(self)
    }
    fn read_u16_aligned(&mut self) -> Result<u16, String> {
        BitReader::read_u16_aligned(self)
    }
    fn read_u8_aligned(&mut self) -> Result<u8, String> {
        BitReader::read_u8_aligned(self)
    }
}

/// Byte output shared by the in-memory and streaming inflaters.
trait ByteSink {
    /// Number of bytes written so far.
    fn out_len(&self) -> u64;
    /// Byte `distance` positions back from the end (1 = the last byte).
    fn byte_at(&self, distance: usize) -> Option<u8>;
    fn push(&mut self, byte: u8) -> Result<(), String>;
}

impl ByteSink for Vec<u8> {
    fn out_len(&self) -> u64 {
        self.len() as u64
    }
    fn byte_at(&self, distance: usize) -> Option<u8> {
        if distance == 0 || distance > self.len() {
            None
        } else {
            Some(self[self.len() - distance])
        }
    }
    fn push(&mut self, byte: u8) -> Result<(), String> {
        if self.len() >= MAX_OUTPUT {
            return Err("DEFLATE output exceeds size limit".to_string());
        }
        Vec::push(self, byte);
        Ok(())
    }
}

fn inflate_stored<S: BitSource, O: ByteSink>(reader: &mut S, out: &mut O) -> Result<(), String> {
    reader.align_byte();
    let len = reader.read_u16_aligned()?;
    let nlen = reader.read_u16_aligned()?;
    if len != !nlen {
        return Err(format!(
            "stored DEFLATE block length complement mismatch: {:04X}/{:04X} at output {}",
            len,
            nlen,
            out.out_len()
        ));
    }
    for _ in 0..len {
        out.push(reader.read_u8_aligned()?)?;
    }
    Ok(())
}

#[derive(Debug)]
struct Huffman {
    count: [u16; MAX_BITS + 1],
    symbol: Vec<u16>,
}

impl Huffman {
    fn from_lengths(lengths: &[u8]) -> Result<Huffman, String> {
        let mut count = [0u16; MAX_BITS + 1];
        for &len in lengths {
            if len as usize > MAX_BITS {
                return Err(format!("Huffman code length {} exceeds 15", len));
            }
            count[len as usize] += 1;
        }
        let mut left: i32 = 1;
        for len in 1..=MAX_BITS {
            left <<= 1;
            left -= count[len] as i32;
            if left < 0 {
                return Err("oversubscribed Huffman tree".to_string());
            }
        }
        let mut offsets = [0usize; MAX_BITS + 1];
        let mut total = 0usize;
        for len in 1..=MAX_BITS {
            offsets[len] = total;
            total += count[len] as usize;
        }
        let mut symbol = vec![0u16; total];
        for (sym, &len) in lengths.iter().enumerate() {
            if len != 0 {
                let idx = offsets[len as usize];
                symbol[idx] = sym as u16;
                offsets[len as usize] += 1;
            }
        }
        Ok(Huffman { count, symbol })
    }

    fn decode<S: BitSource>(&self, reader: &mut S) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=MAX_BITS {
            code |= reader.read_bit()? as i32;
            let count = self.count[len] as i32;
            if code - count < first {
                let idx = (index + (code - first)) as usize;
                return self
                    .symbol
                    .get(idx)
                    .copied()
                    .ok_or_else(|| "invalid Huffman symbol index".to_string());
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err("invalid Huffman code".to_string())
    }
}

fn fixed_lit_tree() -> Result<Huffman, String> {
    let mut lengths = [0u8; 288];
    for (i, len) in lengths.iter_mut().enumerate() {
        *len = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    Huffman::from_lengths(&lengths)
}

fn fixed_dist_tree() -> Result<Huffman, String> {
    let lengths = [5u8; 32];
    Huffman::from_lengths(&lengths)
}

fn read_dynamic_trees<S: BitSource>(reader: &mut S) -> Result<(Huffman, Huffman), String> {
    let hlit = reader.read_bits(5)? as usize + 257;
    let hdist = reader.read_bits(5)? as usize + 1;
    let hclen = reader.read_bits(4)? as usize + 4;
    if hlit > 288 {
        return Err(format!("bad dynamic HLIT {}", hlit));
    }
    if hdist > 32 {
        return Err(format!("bad dynamic HDIST {}", hdist));
    }
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut code_lengths = [0u8; 19];
    for &idx in ORDER.iter().take(hclen) {
        code_lengths[idx] = reader.read_bits(3)? as u8;
    }
    let code_tree = Huffman::from_lengths(&code_lengths)?;
    let total = hlit + hdist;
    let mut lengths = vec![0u8; total];
    let mut i = 0usize;
    while i < total {
        let sym = code_tree.decode(reader)?;
        match sym {
            0..=15 => {
                lengths[i] = sym as u8;
                i += 1;
            }
            16 => {
                if i == 0 {
                    return Err("dynamic DEFLATE repeat code 16 without previous length".to_string());
                }
                let prev = lengths[i - 1];
                let repeat = 3 + reader.read_bits(2)? as usize;
                if i + repeat > total {
                    return Err("dynamic DEFLATE length repeat overflows tables".to_string());
                }
                for _ in 0..repeat {
                    lengths[i] = prev;
                    i += 1;
                }
            }
            17 => {
                let repeat = 3 + reader.read_bits(3)? as usize;
                if i + repeat > total {
                    return Err("dynamic DEFLATE zero repeat overflows tables".to_string());
                }
                i += repeat;
            }
            18 => {
                let repeat = 11 + reader.read_bits(7)? as usize;
                if i + repeat > total {
                    return Err("dynamic DEFLATE long zero repeat overflows tables".to_string());
                }
                i += repeat;
            }
            _ => return Err(format!("invalid code-length symbol {}", sym)),
        }
    }
    let lit = Huffman::from_lengths(&lengths[..hlit])?;
    let dist = Huffman::from_lengths(&lengths[hlit..])?;
    Ok((lit, dist))
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
    13, 13,
];

fn inflate_huffman<S: BitSource, O: ByteSink>(
    reader: &mut S,
    out: &mut O,
    lit: &Huffman,
    dist: &Huffman,
) -> Result<(), String> {
    loop {
        let sym = lit.decode(reader)?;
        match sym {
            0..=255 => {
                out.push(sym as u8)?;
            }
            256 => return Ok(()),
            257..=285 => {
                let li = (sym - 257) as usize;
                let len = LEN_BASE[li] as usize + reader.read_bits(LEN_EXTRA[li])? as usize;
                let dsym = dist.decode(reader)?;
                if dsym > 29 {
                    return Err(format!("invalid DEFLATE distance symbol {}", dsym));
                }
                let di = dsym as usize;
                let distance =
                    DIST_BASE[di] as usize + reader.read_bits(DIST_EXTRA[di])? as usize;
                if distance == 0 || distance as u64 > out.out_len() {
                    return Err(format!(
                        "DEFLATE back-reference distance {} exceeds output {}",
                        distance,
                        out.out_len()
                    ));
                }
                for _ in 0..len {
                    let b = out
                        .byte_at(distance)
                        .ok_or_else(|| "DEFLATE back-reference out of window".to_string())?;
                    out.push(b)?;
                }
            }
            _ => return Err(format!("invalid DEFLATE length symbol {}", sym)),
        }
    }
}

// ---------------------------------------------------------------------------
// Streaming inflater
// ---------------------------------------------------------------------------

/// Compressed input is read in chunks of this size.
const INPUT_CHUNK: usize = 64 * 1024;

/// Incremental bit input over any [`Read`] source: pulls a chunk when fewer
/// bits than requested are buffered and compacts consumed bytes.
struct StreamInput<R: Read> {
    src: R,
    buf: Vec<u8>,
    pos: usize,
    bit: u8,
    eof: bool,
}

impl<R: Read> StreamInput<R> {
    fn new(src: R) -> Self {
        StreamInput {
            src,
            buf: Vec::new(),
            pos: 0,
            bit: 0,
            eof: false,
        }
    }

    fn available_bits(&self) -> usize {
        (self.buf.len() - self.pos) * 8 - self.bit as usize
    }

    fn ensure(&mut self, bits: usize) -> Result<(), String> {
        while self.available_bits() < bits {
            if self.eof {
                return Err("unexpected end of DEFLATE stream".to_string());
            }
            if self.pos > INPUT_CHUNK {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            let mut chunk = [0u8; INPUT_CHUNK];
            let n = self.src.read(&mut chunk).map_err(|e| e.to_string())?;
            if n == 0 {
                self.eof = true;
            } else {
                self.buf.extend_from_slice(&chunk[..n]);
            }
        }
        Ok(())
    }
}

impl<R: Read> BitSource for StreamInput<R> {
    fn read_bit(&mut self) -> Result<u32, String> {
        self.ensure(1)?;
        let bit = (self.buf[self.pos] >> self.bit) & 1;
        self.bit += 1;
        if self.bit == 8 {
            self.bit = 0;
            self.pos += 1;
        }
        Ok(bit as u32)
    }

    fn read_bits(&mut self, count: u8) -> Result<u32, String> {
        let mut value = 0u32;
        for i in 0..count {
            value |= self.read_bit()? << i;
        }
        Ok(value)
    }

    fn align_byte(&mut self) {
        if self.bit > 0 {
            self.bit = 0;
            self.pos += 1;
        }
    }

    fn read_u16_aligned(&mut self) -> Result<u16, String> {
        self.ensure(16)?;
        let value = u16::from_le_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.pos += 2;
        Ok(value)
    }

    fn read_u8_aligned(&mut self) -> Result<u8, String> {
        self.ensure(8)?;
        let value = self.buf[self.pos];
        self.pos += 1;
        Ok(value)
    }
}

/// Output sink that keeps the last 32 KiB for back-references and buffers the
/// freshly produced bytes until the caller drains them.
struct OutputWindow {
    window: Vec<u8>,
    head: usize,
    total: u64,
    pending: Vec<u8>,
    limit: Option<u64>,
}

impl OutputWindow {
    fn new(limit: Option<u64>) -> Self {
        OutputWindow {
            window: Vec::new(),
            head: 0,
            total: 0,
            pending: Vec::new(),
            limit,
        }
    }
}

impl ByteSink for OutputWindow {
    fn out_len(&self) -> u64 {
        self.total
    }

    fn byte_at(&self, distance: usize) -> Option<u8> {
        if distance == 0 || distance as u64 > self.total || distance > self.window.len() {
            return None;
        }
        Some(self.window[(self.head + WINDOW_SIZE - distance) % WINDOW_SIZE])
    }

    fn push(&mut self, byte: u8) -> Result<(), String> {
        if let Some(limit) = self.limit {
            if self.total >= limit {
                return Err("DEFLATE output exceeds size limit".to_string());
            }
        }
        if self.window.len() < WINDOW_SIZE {
            self.window.push(byte);
            self.head = self.window.len() % WINDOW_SIZE;
        } else {
            self.window[self.head] = byte;
            self.head = (self.head + 1) % WINDOW_SIZE;
        }
        self.total += 1;
        self.pending.push(byte);
        Ok(())
    }
}

/// Streaming raw-DEFLATE decoder: implements [`Read`] over the inflated bytes
/// while keeping only a 32 KiB history window and the undrained output in
/// memory, so arbitrarily large streams (multi-GB `.dt` dumps) can be decoded.
pub struct Inflater<R: Read> {
    input: StreamInput<R>,
    out: OutputWindow,
    block: Option<(Huffman, Huffman)>,
    last_block: bool,
    done: bool,
}

impl<R: Read> Inflater<R> {
    pub fn new(src: R) -> Self {
        Inflater {
            input: StreamInput::new(src),
            out: OutputWindow::new(None),
            block: None,
            last_block: false,
            done: false,
        }
    }

    /// Same as [`Inflater::new`] but stops with an error once more than
    /// `limit` bytes have been produced.
    pub fn with_limit(src: R, limit: u64) -> Self {
        Inflater {
            input: StreamInput::new(src),
            out: OutputWindow::new(Some(limit)),
            block: None,
            last_block: false,
            done: false,
        }
    }

    fn next_block(&mut self) -> Result<(), String> {
        let bfinal = self.input.read_bits(1)? != 0;
        let btype = self.input.read_bits(2)?;
        self.last_block = bfinal;
        match btype {
            0 => {
                inflate_stored(&mut self.input, &mut self.out)?;
                if bfinal {
                    self.done = true;
                }
            }
            1 => self.block = Some((fixed_lit_tree()?, fixed_dist_tree()?)),
            2 => self.block = Some(read_dynamic_trees(&mut self.input)?),
            _ => return Err("invalid DEFLATE block type 3".to_string()),
        }
        Ok(())
    }

    /// Decodes one symbol of the current block (or starts the next block).
    fn step(&mut self) -> Result<(), String> {
        loop {
            match self.block.take() {
                Some((lit, dist)) => {
                    let ended = self.decode_symbol(&lit, &dist)?;
                    if !ended {
                        self.block = Some((lit, dist));
                    } else if self.last_block {
                        self.done = true;
                    }
                    return Ok(());
                }
                None => {
                    if self.done {
                        return Ok(());
                    }
                    self.next_block()?;
                }
            }
        }
    }

    fn decode_symbol(&mut self, lit: &Huffman, dist: &Huffman) -> Result<bool, String> {
        let sym = lit.decode(&mut self.input)?;
        match sym {
            0..=255 => {
                self.out.push(sym as u8)?;
                Ok(false)
            }
            256 => Ok(true),
            257..=285 => {
                let li = (sym - 257) as usize;
                let len = LEN_BASE[li] as usize + self.input.read_bits(LEN_EXTRA[li])? as usize;
                let dsym = dist.decode(&mut self.input)?;
                if dsym > 29 {
                    return Err(format!("invalid DEFLATE distance symbol {}", dsym));
                }
                let di = dsym as usize;
                let distance =
                    DIST_BASE[di] as usize + self.input.read_bits(DIST_EXTRA[di])? as usize;
                if distance == 0 || distance as u64 > self.out.out_len() {
                    return Err(format!(
                        "DEFLATE back-reference distance {} exceeds output {}",
                        distance,
                        self.out.out_len()
                    ));
                }
                for _ in 0..len {
                    let b = self
                        .out
                        .byte_at(distance)
                        .ok_or_else(|| "DEFLATE back-reference out of window".to_string())?;
                    self.out.push(b)?;
                }
                Ok(false)
            }
            _ => Err(format!("invalid DEFLATE length symbol {}", sym)),
        }
    }
}

impl<R: Read> Read for Inflater<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.out.pending.len() < buf.len() && !self.done {
            self.step().map_err(std::io::Error::other)?;
        }
        let n = buf.len().min(self.out.pending.len());
        buf[..n].copy_from_slice(&self.out.pending[..n]);
        self.out.pending.drain(..n);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn inflates_stored_block() {
        // Python: zlib.compressobj(level=0, wbits=-15) on "stored-block-test"
        let compressed = decode_hex("011100eeff73746f7265642d626c6f636b2d74657374");
        assert_eq!(inflate_raw(&compressed).unwrap(), b"stored-block-test");
    }

    #[test]
    fn inflates_fixed_huffman_block() {
        // Python: zlib.compressobj(level=6, wbits=-15, strategy=zlib.Z_FIXED)
        let compressed = decode_hex(
            "4bcbac484d51c8284d4bcb4dcc5348cac94fce5628492d2e513030343236313533b7b00400",
        );
        assert_eq!(
            inflate_raw(&compressed).unwrap(),
            b"fixed huffman block test 0123456789"
        );
    }

    #[test]
    fn inflates_dynamic_huffman_block() {
        // Python: zlib.compressobj(level=9, wbits=-15) on a 1240-byte synthetic
        // text with varied word frequencies; block header BTYPE=2 (dynamic).
        let original = "lambda alphaalpha epsilon delta mu lambdalambda iota kappa alpha beta deltadelta kappa iota mumu mumu eta thetatheta epsilon gammagamma eta epsilon delta beta eta zeta kappa alphaalpha thetatheta beta betabeta epsilonepsilon kappa kappa mu alphaalpha delta beta beta epsilon lambda gamma zeta lambda mumu lambda kappakappa gammagamma mu gamma eta lambdalambda iota lambda alpha alpha eta beta kappakappa zeta lambda etaeta theta epsilon deltadelta iotaiota epsilonepsilon kappa kappa zeta gammagamma theta alpha gammagamma gammagamma etaeta beta etaeta thetatheta epsilonepsilon alphaalpha mu lambdalambda epsilonepsilon zeta epsilon gamma alphaalpha mu iota iota lambda lambdalambda kappa gamma gammagamma iota kappa theta beta epsilon alpha kappa betabeta theta iota gammagamma thetatheta gamma iotaiota eta iotaiota mu mu etaeta lambda thetatheta theta delta beta alphaalpha iota kappa alpha mumu alpha beta zeta iota epsilonepsilon theta iota mumu kappa delta eta beta lambda zeta eta mu lambdalambda lambda alpha mu beta delta iota gamma gamma theta beta iota alphaalpha iota beta gamma theta delta alpha eta eta theta etaeta mumu lambdalambda theta delta delta kappakappa iota mu alpha kappa iotaiota gamma iota gamma kappa lambda eta";
        let compressed = decode_hex("7d545b8ec3200cbc8aaf062a6aa3856da4b63f39fd92190303a9f62316f2636c8fede450e22d58c8fb234058da5f5b7efeda2de577b0f2b10c174adb9e55f913f6dd632ca6aa802f0368835bf9d46888d3e7fda812a2a7b887520284a99a40003ebf23cd299957e0621351501a1803296b2582206934d0fb65714cee1ab4e26f001255baa8f6d1ce95b72c64bbecd9055073d667276f2688e59fb8c0fea76de0499504637e51cfd3483282efe36ba984d2755b16cfe332fc25189d2855139ad0adc5ca4aca3e4cd5b9b9ef08fd10b8f242d34026b9ca3496bad1e2a54928a52c97b478b91eac941cd2d1eb5aa8938a11431066e93d7b3147bb9c751cd3fe55e3b85de1c2744962cfba7611074ddaf1d86a595b5225e7a3ac79a0fc3da65fc834c03e03993c9fb48fa3f903");
        assert_eq!(compressed[0] >> 1 & 3, 2, "vector must be dynamic Huffman");
        assert_eq!(inflate_raw(&compressed).unwrap(), original.as_bytes());
    }

    #[test]
    fn inflates_real_config_root_blob() {
        // Raw DEFLATE blob from CONFIG row "root" of InfoBaseClone.
        let compressed = decode_hex(
            "7bbf7b7fb5918e699ab1815152b291ae5962b299ae89a589856e92a179b26e8a9959a2b16592a5899999b94e2d00",
        );
        let out = inflate_raw(&compressed).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\u{feff}{2,5f302bc2-6ac6-4948-b17c-d66a39b94667,}"
        );
    }

    #[test]
    fn rejects_bad_streams() {
        assert!(inflate_raw(&[]).is_err());
        assert!(inflate_raw(&[0x07]).is_err()); // BTYPE=3 invalid
        assert!(inflate_raw(&[0x01, 0x00]).is_err()); // truncated stored block
    }

    /// `Read` that hands out at most `step` bytes per call, so the streaming
    /// inflater has to handle block headers split across chunk boundaries.
    struct ChunkedReader<'a> {
        data: &'a [u8],
        step: usize,
    }

    impl Read for ChunkedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.data.len().min(buf.len()).min(self.step);
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    fn inflate_streaming(encoded: &[u8], step: usize) -> Result<Vec<u8>, String> {
        let mut stream = Inflater::new(ChunkedReader { data: encoded, step });
        let mut out = Vec::new();
        stream
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())
            .map(|_| out)
    }

    #[test]
    fn streaming_inflater_matches_one_shot() {
        // Longer than the 32 KiB window so back-references span the ring.
        let original: String = "бухгалтерия accounting 12345 ".repeat(4000);
        for encoded in [
            encode(original.as_bytes()),
            encode_stored(original.as_bytes()),
            encode_fixed(original.as_bytes()),
        ] {
            for step in [1, 7, 1024, usize::MAX] {
                let out = inflate_streaming(&encoded, step).unwrap();
                assert_eq!(out, original.as_bytes(), "step {}", step);
            }
        }
    }

    #[test]
    fn streaming_inflater_rejects_truncated_and_oversized() {
        let encoded = encode(b"streaming limit test");
        let truncated = &encoded[..encoded.len() - 1];
        assert!(inflate_streaming(truncated, 5).is_err());

        let mut stream = Inflater::with_limit(ChunkedReader { data: &encoded, step: 3 }, 4);
        let mut out = Vec::new();
        let err = stream.read_to_end(&mut out).unwrap_err().to_string();
        assert!(err.contains("size limit"), "{}", err);
    }

    #[test]
    fn stored_encoder_round_trips_edge_lengths() {
        for len in [0usize, 1, 2, 250, 255, 256, 65534, 65535, 65536, 65537, 131_071] {
            let data: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(31) ^ (i >> 3)) as u8).collect();
            let encoded = encode_stored(&data);
            assert_eq!(
                inflate_raw(&encoded).unwrap(),
                data,
                "round-trip failed for {} bytes",
                len
            );
            // `encode` now picks the best block type, so it is never larger
            // than the stored encoding.
            let best = encode(&data);
            assert!(best.len() <= encoded.len());
            assert_eq!(inflate_raw(&best).unwrap(), data);
        }
    }

    #[test]
    fn stored_encoder_round_trips_random_ish_patterns() {
        // xorshift-style deterministic pattern with runs and high bytes.
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let data: Vec<u8> = (0..70_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect();
        assert_eq!(inflate_raw(&encode(&data)).unwrap(), data);
    }

    #[test]
    fn stored_encoder_splits_large_input_into_blocks() {
        let data = vec![0xABu8; 65535 * 2 + 10];
        let encoded = encode_stored(&data);
        // Two full blocks plus a short final one, each with a 5-byte header.
        assert_eq!(encoded.len(), data.len() + 3 * 5);
        // First byte of each block header: 0x00 except the final 0x01.
        assert_eq!(encoded[0], 0x00);
        assert_eq!(encoded[65535 + 5], 0x00);
        assert_eq!(encoded[(65535 + 5) * 2], 0x01);
        assert_eq!(inflate_raw(&encoded).unwrap(), data);
    }

    /// Round-trip `data` through the fixed-Huffman encoder and check the
    /// stream starts with a final fixed-Huffman block header (BFINAL=1,
    /// BTYPE=01).
    fn round_trip_fixed(data: &[u8]) {
        let encoded = encode_fixed(data);
        assert_eq!(encoded[0] & 0b111, 0b011, "expected final fixed block");
        assert_eq!(inflate_raw(&encoded).unwrap(), data);
    }

    #[test]
    fn fixed_encoder_round_trips_empty_input() {
        round_trip_fixed(&[]);
    }

    #[test]
    fn fixed_encoder_round_trips_single_byte() {
        for byte in [0u8, b'A', 0xFF] {
            round_trip_fixed(&[byte]);
        }
    }

    #[test]
    fn fixed_encoder_round_trips_repetitive_text() {
        let data = b"the quick brown fox jumps over the lazy dog. ".repeat(400);
        round_trip_fixed(&data);
    }

    #[test]
    fn fixed_encoder_round_trips_1c_v8_text() {
        let module = concat!(
            "\u{feff}{2,5f302bc2-6ac6-4948-b17c-d66a39b94667,}\n",
            "Процедура Тест() Экспорт\n",
            "    Сообщить(\"Привет, мир\");\n",
            "    Для Каждого Стр Из Массив Цикл\n",
            "        Стр = Стр + \"!\";\n",
            "    КонецЦикла;\n",
            "КонецПроцедуры\n",
        );
        round_trip_fixed(module.repeat(120).as_bytes());
    }

    #[test]
    fn fixed_encoder_round_trips_binary_data() {
        let mut data: Vec<u8> = (0..=255u8).collect();
        let mut state = 0x00C0_FFEEu64;
        for _ in 0..5000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            data.push(state as u8);
        }
        round_trip_fixed(&data);
    }

    #[test]
    fn fixed_encoder_round_trips_large_input() {
        let unit = b"0123456789abcdef 1C:Enterprise configuration data {";
        let data: Vec<u8> = unit.iter().copied().cycle().take(200_000).collect();
        assert!(data.len() > 64 * 1024);
        round_trip_fixed(&data);
    }

    #[test]
    fn fixed_encoder_round_trips_long_distance_matches() {
        // A match whose distance is close to the 32 KiB window limit.
        let mut data = vec![0x5Au8; 40_000];
        data.extend_from_slice(b"marker");
        data.extend_from_slice(&vec![0x5Au8; 40_000]);
        round_trip_fixed(&data);
    }

    #[test]
    fn fixed_encoder_beats_stored_on_repetitive_text() {
        let data = b"agent-c deflate fixed huffman ".repeat(300);
        let fixed = encode_fixed(&data);
        let stored = encode_stored(&data);
        assert!(fixed.len() < stored.len());
        assert!(fixed.len() < data.len() / 4);
        assert_eq!(inflate_raw(&fixed).unwrap(), data);
    }

    #[test]
    fn fixed_encoder_round_trips_window_edge_distance() {
        // A non-repeating 32 KiB prefix followed by its copy forces matches at
        // the maximum legal distance (32768).
        let mut state = 0x9E37_79B9u64;
        let prefix: Vec<u8> = (0..WINDOW_SIZE)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        let mut data = prefix.clone();
        data.extend_from_slice(&prefix);
        round_trip_fixed(&data);
    }

    #[test]
    fn encode_best_returns_smallest_candidate() {
        let samples: [&[u8]; 5] = [
            b"",
            b"x",
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            b"1C:Enterprise configuration {repeat me}",
            &[0x00, 0xFF, 0x13, 0x37, 0x42],
        ];
        for data in samples {
            let best = encode_best(data);
            let stored = encode_stored(data);
            let fixed = encode_fixed(data);
            assert!(
                best == stored || best == fixed,
                "encode_best is not one of the candidates"
            );
            assert_eq!(best.len(), stored.len().min(fixed.len()));
            assert_eq!(inflate_raw(&best).unwrap(), data);
        }
    }
}
