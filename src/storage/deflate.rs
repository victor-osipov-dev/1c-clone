//! Pure-std raw DEFLATE decoder (RFC 1951, no zlib/gzip wrapper).
//!
//! 1C stores `CONFIG` and compressed `PARAMS` blobs as raw DEFLATE streams:
//! `zlib.decompress(data, -15)` in Python inflates them; there is no zlib
//! header or Adler-32 trailer. This module supports all three RFC 1951 block
//! types: stored (BTYPE=00), fixed Huffman (01) and dynamic Huffman (10).

const MAX_OUTPUT: usize = 64 * 1024 * 1024;
const MAX_BITS: usize = 15;
/// Maximum payload of one stored block (LEN is a little-endian u16).
const STORED_BLOCK_MAX: usize = 0xFFFF;

/// Encode `bytes` as a raw DEFLATE stream (RFC 1951, no zlib/gzip wrapper).
///
/// Currently this always emits stored (uncompressed) blocks; the result is
/// larger than the input by 5 bytes per 64 KiB block, but every conforming
/// DEFLATE decoder accepts it, including [`inflate_raw`].
pub fn encode(bytes: &[u8]) -> Vec<u8> {
    encode_stored(bytes)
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

fn inflate_stored(reader: &mut BitReader<'_>, out: &mut Vec<u8>) -> Result<(), String> {
    reader.align_byte();
    let len = reader.read_u16_aligned()?;
    let nlen = reader.read_u16_aligned()?;
    if len != !nlen {
        return Err(format!(
            "stored DEFLATE block length complement mismatch: {:04X}/{:04X}",
            len, nlen
        ));
    }
    if out.len() + len as usize > MAX_OUTPUT {
        return Err("DEFLATE output exceeds size limit".to_string());
    }
    for _ in 0..len {
        out.push(reader.read_u8_aligned()?);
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

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, String> {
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

fn read_dynamic_trees(reader: &mut BitReader<'_>) -> Result<(Huffman, Huffman), String> {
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

fn inflate_huffman(
    reader: &mut BitReader<'_>,
    out: &mut Vec<u8>,
    lit: &Huffman,
    dist: &Huffman,
) -> Result<(), String> {
    loop {
        let sym = lit.decode(reader)?;
        match sym {
            0..=255 => {
                if out.len() >= MAX_OUTPUT {
                    return Err("DEFLATE output exceeds size limit".to_string());
                }
                out.push(sym as u8);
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
                if distance == 0 || distance > out.len() {
                    return Err(format!(
                        "DEFLATE back-reference distance {} exceeds output {}",
                        distance,
                        out.len()
                    ));
                }
                if out.len() + len > MAX_OUTPUT {
                    return Err("DEFLATE output exceeds size limit".to_string());
                }
                for _ in 0..len {
                    let b = out[out.len() - distance];
                    out.push(b);
                }
            }
            _ => return Err(format!("invalid DEFLATE length symbol {}", sym)),
        }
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
            assert_eq!(encode(&data), encoded);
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
}
