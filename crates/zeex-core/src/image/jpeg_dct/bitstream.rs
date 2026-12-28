use crate::contracts::ZeexError;

use super::markers::{MARKER_PREFIX, MARKER_RST0, is_restart_marker, jpeg_dct_error};

#[derive(Debug, Clone)]
pub(in crate::image) struct HuffmanDecodeTable {
    min_code: [i32; 17],
    max_code: [i32; 17],
    val_ptr: [usize; 17],
    symbols: Vec<u8>,
    fast_lut: [(u8, u8); 256],
}

impl HuffmanDecodeTable {
    pub(in crate::image) fn from_dht(
        counts: [u8; 16],
        symbols: Vec<u8>,
        reported_path: &str,
    ) -> Result<Self, ZeexError> {
        let mut min_code = [0_i32; 17];
        let mut max_code = [-1_i32; 17];
        let mut val_ptr = [0_usize; 17];
        let mut fast_lut = [(0_u8, 0_u8); 256];

        let mut code = 0_u32;
        let mut sym_idx = 0_usize;

        for (len_idx, &count_u8) in counts.iter().enumerate() {
            let bit_len = len_idx + 1;
            let count = usize::from(count_u8);
            if count > 0 {
                if let Some(slot) = min_code.get_mut(bit_len) {
                    *slot = i32::try_from(code).map_err(|_| {
                        jpeg_dct_error(reported_path, "invalid Huffman table code overflow")
                    })?;
                }
                if let Some(slot) = val_ptr.get_mut(bit_len) {
                    *slot = sym_idx;
                }
                for _ in 0..count {
                    let &symbol = symbols.get(sym_idx).ok_or_else(|| {
                        jpeg_dct_error(reported_path, "truncated Huffman symbol list")
                    })?;
                    if bit_len <= 8 {
                        let shift = 8 - bit_len;
                        let start = usize::try_from(code << shift).unwrap_or(256);
                        let span = 1_usize << shift;
                        if let Some(entries) = fast_lut.get_mut(start..start + span) {
                            let len_u8 = u8::try_from(bit_len).unwrap_or(0);
                            for entry in entries {
                                *entry = (symbol, len_u8);
                            }
                        }
                    }
                    code = code.checked_add(1).ok_or_else(|| {
                        jpeg_dct_error(reported_path, "Huffman code space overflow")
                    })?;
                    sym_idx += 1;
                }
                let last_code = code - 1;
                if last_code >= (1_u32 << bit_len) {
                    return Err(jpeg_dct_error(
                        reported_path,
                        "Huffman table exceeds valid canonical code space",
                    ));
                }
                if let Some(slot) = max_code.get_mut(bit_len) {
                    *slot = i32::try_from(last_code)
                        .map_err(|_| jpeg_dct_error(reported_path, "invalid Huffman max code"))?;
                }
            }
            code <<= 1;
        }

        Ok(Self {
            min_code,
            max_code,
            val_ptr,
            symbols,
            fast_lut,
        })
    }
}

#[derive(Debug, Clone)]
pub(super) struct HuffmanEncodeTable {
    codes: [(u16, u8); 256],
}

impl HuffmanEncodeTable {
    pub(super) fn from_spec(counts: &[u8; 16], symbols: &[u8]) -> Self {
        let mut codes = [(0_u16, 0_u8); 256];
        let mut code = 0_u32;
        let mut sym_idx = 0_usize;

        for (len_idx, &count_u8) in counts.iter().enumerate() {
            let bit_len = u8::try_from(len_idx + 1).unwrap_or(16);
            let count = usize::from(count_u8);
            for _ in 0..count {
                if let Some(&symbol) = symbols.get(sym_idx)
                    && let Some(slot) = codes.get_mut(usize::from(symbol))
                {
                    *slot = (u16::try_from(code).unwrap_or(0), bit_len);
                }
                code += 1;
                sym_idx += 1;
            }
            code <<= 1;
        }

        Self { codes }
    }

    #[inline]
    pub(super) fn lookup(&self, symbol: u8) -> Option<(u16, u8)> {
        let &(code, len) = self.codes.get(usize::from(symbol))?;
        if len == 0 { None } else { Some((code, len)) }
    }
}

pub(in crate::image) struct ScanBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_count: u8,
    hit_marker: Option<u8>,
}

impl<'a> ScanBitReader<'a> {
    pub(in crate::image) const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_count: 0,
            hit_marker: None,
        }
    }

    pub(super) const fn position(&self) -> usize {
        self.pos
    }

    #[inline]
    fn pull_byte(&mut self, reported_path: &str) -> Result<bool, ZeexError> {
        if self.hit_marker.is_some() {
            return Ok(false);
        }
        let Some(&byte) = self.data.get(self.pos) else {
            return Ok(false);
        };
        self.pos += 1;

        if byte != MARKER_PREFIX {
            self.bit_buf = (self.bit_buf << 8) | u64::from(byte);
            self.bit_count += 8;
            return Ok(true);
        }

        let next_byte = loop {
            let Some(&candidate) = self.data.get(self.pos) else {
                return Err(jpeg_dct_error(
                    reported_path,
                    "unexpected end of JPEG scan after 0xFF marker prefix",
                ));
            };
            self.pos += 1;
            if candidate != MARKER_PREFIX {
                break candidate;
            }
        };

        if next_byte == 0x00 {
            self.bit_buf = (self.bit_buf << 8) | 0xFF;
            self.bit_count += 8;
            return Ok(true);
        }

        self.hit_marker = Some(next_byte);
        Ok(false)
    }

    #[inline]
    fn ensure_bits(&mut self, needed: u8, reported_path: &str) -> Result<(), ZeexError> {
        while self.bit_count < needed {
            if !self.pull_byte(reported_path)? {
                break;
            }
        }
        Ok(())
    }

    #[inline]
    fn read_bit(&mut self, reported_path: &str) -> Result<u8, ZeexError> {
        if self.bit_count == 0 && !self.pull_byte(reported_path)? {
            return Err(jpeg_dct_error(
                reported_path,
                "unexpected end of JPEG entropy scan",
            ));
        }
        self.bit_count -= 1;
        let bit = (self.bit_buf >> self.bit_count) & 1;
        Ok(u8::try_from(bit).unwrap_or(0))
    }

    #[inline]
    pub(in crate::image) fn read_bits(
        &mut self,
        count: u8,
        reported_path: &str,
    ) -> Result<u32, ZeexError> {
        if count == 0 {
            return Ok(0);
        }
        self.ensure_bits(count, reported_path)?;
        if self.bit_count < count {
            return Err(jpeg_dct_error(
                reported_path,
                "truncated JPEG entropy bitstream",
            ));
        }
        self.bit_count -= count;
        let mask = (1_u64 << count) - 1;
        let value = (self.bit_buf >> self.bit_count) & mask;
        Ok(u32::try_from(value).unwrap_or(0))
    }

    #[inline]
    pub(in crate::image) fn decode_huffman(
        &mut self,
        table: &HuffmanDecodeTable,
        reported_path: &str,
    ) -> Result<u8, ZeexError> {
        self.ensure_bits(8, reported_path)?;
        if self.bit_count >= 8 {
            let peek = usize::try_from((self.bit_buf >> (self.bit_count - 8)) & 0xFF).unwrap_or(0);
            if let Some(&(symbol, len)) = table.fast_lut.get(peek)
                && len > 0
            {
                self.bit_count -= len;
                return Ok(symbol);
            }
        }

        let mut code = 0_i32;
        for bit_len in 1..=16_usize {
            let bit = self.read_bit(reported_path)?;
            code = (code << 1) | i32::from(bit);
            let max_c = table.max_code.get(bit_len).copied().unwrap_or(-1);
            if code <= max_c {
                let min_c = table.min_code.get(bit_len).copied().unwrap_or(0);
                let ptr = table.val_ptr.get(bit_len).copied().unwrap_or(0);
                let offset = usize::try_from(code - min_c)
                    .map_err(|_| jpeg_dct_error(reported_path, "invalid Huffman lookup offset"))?;
                return table
                    .symbols
                    .get(ptr + offset)
                    .copied()
                    .ok_or_else(|| jpeg_dct_error(reported_path, "Huffman symbol out of bounds"));
            }
        }

        Err(jpeg_dct_error(
            reported_path,
            "invalid Huffman code in JPEG scan",
        ))
    }

    pub(in crate::image) fn consume_restart_marker(
        &mut self,
        expected_rst_num: u8,
        reported_path: &str,
    ) -> Result<(), ZeexError> {
        if self.bit_count >= 8 {
            return Err(jpeg_dct_error(
                reported_path,
                "unaligned bitstream at JPEG restart marker",
            ));
        }
        self.bit_buf = 0;
        self.bit_count = 0;

        let marker = if let Some(found) = self.hit_marker.take() {
            found
        } else {
            self.read_next_marker(reported_path)?
        };

        let expected = MARKER_RST0 + (expected_rst_num & 7);
        if marker != expected {
            return Err(jpeg_dct_error(
                reported_path,
                "unexpected JPEG restart marker sequence",
            ));
        }
        Ok(())
    }

    pub(super) fn finish_scan_marker(&mut self, reported_path: &str) -> Result<u8, ZeexError> {
        self.bit_buf = 0;
        self.bit_count = 0;
        let mut marker = if let Some(found) = self.hit_marker.take() {
            found
        } else {
            self.read_next_marker(reported_path)?
        };

        while is_restart_marker(marker) {
            marker = self.read_next_marker(reported_path)?;
        }
        Ok(marker)
    }

    fn read_next_marker(&mut self, reported_path: &str) -> Result<u8, ZeexError> {
        loop {
            loop {
                let Some(&byte) = self.data.get(self.pos) else {
                    return Err(jpeg_dct_error(
                        reported_path,
                        "missing marker after JPEG entropy scan",
                    ));
                };
                self.pos += 1;
                if byte == MARKER_PREFIX {
                    break;
                }
            }
            let marker = loop {
                let Some(&byte) = self.data.get(self.pos) else {
                    return Err(jpeg_dct_error(
                        reported_path,
                        "truncated marker after JPEG entropy scan",
                    ));
                };
                self.pos += 1;
                if byte != MARKER_PREFIX {
                    break byte;
                }
            };
            if marker != 0x00 {
                return Ok(marker);
            }
        }
    }
}

pub(super) struct ScanBitWriter {
    out: Vec<u8>,
    bit_buf: u64,
    bit_count: u8,
}

impl ScanBitWriter {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    pub(super) fn write_bits(&mut self, bits: u32, count: u8) {
        if count == 0 {
            return;
        }
        let mask = (1_u64 << count) - 1;
        self.bit_buf = (self.bit_buf << count) | (u64::from(bits) & mask);
        self.bit_count += count;

        while self.bit_count >= 8 {
            self.bit_count -= 8;
            let byte = u8::try_from((self.bit_buf >> self.bit_count) & 0xFF).unwrap_or(0);
            self.out.push(byte);
            if byte == MARKER_PREFIX {
                self.out.push(0x00);
            }
        }
    }

    pub(super) fn finish(mut self) -> Vec<u8> {
        if self.bit_count > 0 {
            let pad = 8 - self.bit_count;
            let pad_bits = (1_u32 << pad) - 1;
            self.write_bits(pad_bits, pad);
        }
        self.out
    }
}

#[inline]
pub(in crate::image) fn extend_magnitude(raw: u32, category: u8) -> Result<i16, ZeexError> {
    if category == 0 {
        return Ok(0);
    }
    if category > 15 {
        return Err(ZeexError::Internal {
            detail: String::from("JPEG magnitude category exceeds 15"),
        });
    }
    let threshold = 1_u32 << (category - 1);
    let signed = if raw >= threshold {
        i32::try_from(raw).unwrap_or(0)
    } else {
        let span = (1_i32 << category) - 1;
        i32::try_from(raw).unwrap_or(0) - span
    };
    i16::try_from(signed).map_err(|_| ZeexError::Internal {
        detail: String::from("decoded DCT coefficient exceeds i16 range"),
    })
}

#[inline]
pub(super) fn encode_magnitude(value: i32) -> (u8, u32) {
    if value == 0 {
        return (0, 0);
    }
    let abs_val = value.unsigned_abs();
    let category = u8::try_from(32 - abs_val.leading_zeros()).unwrap_or(0);
    let bits = if value > 0 {
        abs_val
    } else {
        ((1_u32 << category) - 1) - abs_val
    };
    (category, bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::jpeg_dct::markers::MARKER_EOI;

    #[test]
    fn magnitude_encode_and_extend_roundtrip_across_baseline_range() -> Result<(), ZeexError> {
        for value in -2047..=2047_i32 {
            let (category, bits) = encode_magnitude(value);
            let decoded = i32::from(extend_magnitude(bits, category)?);
            assert_eq!(decoded, value);
        }
        assert!(extend_magnitude(0, 16).is_err());
        Ok(())
    }

    #[test]
    fn scan_bit_writer_and_reader_roundtrip_stuffed_ff_bytes_and_markers() -> Result<(), ZeexError>
    {
        let mut writer = ScanBitWriter::new(16);
        writer.write_bits(0xFF, 8);
        writer.write_bits(0b10110, 5);
        writer.write_bits(0xFF, 8);
        writer.write_bits(0b010, 3);
        let mut bytes = writer.finish();
        bytes.extend_from_slice(&[MARKER_PREFIX, MARKER_RST0, MARKER_PREFIX, MARKER_EOI]);

        let mut reader = ScanBitReader::new(&bytes);
        assert_eq!(reader.read_bits(8, "s.jpg")?, 0xFF);
        assert_eq!(reader.read_bits(5, "s.jpg")?, 0b10110);
        assert_eq!(reader.read_bits(8, "s.jpg")?, 0xFF);
        assert_eq!(reader.read_bits(3, "s.jpg")?, 0b010);
        reader.consume_restart_marker(0, "s.jpg")?;
        assert_eq!(reader.finish_scan_marker("s.jpg")?, MARKER_EOI);
        Ok(())
    }

    #[test]
    fn huffman_decode_table_rejects_oversubscribed_code_space() {
        let mut bad_counts = [0_u8; 16];
        if let Some(first) = bad_counts.first_mut() {
            *first = 3;
        }
        assert!(matches!(
            HuffmanDecodeTable::from_dht(bad_counts, vec![0, 1, 2], "bad.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));
    }
}
