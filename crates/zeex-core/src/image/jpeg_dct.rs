use crate::contracts::ZeexError;
use crate::image::ExifOrientation;
use crate::image::exif::{
    build_minimal_exif_app1_payload, is_exif_app1_payload, parse_exif_orientation_from_app1,
    update_exif_app1_orientation,
};

const MARKER_PREFIX: u8 = 0xFF;
const MARKER_SOI: u8 = 0xD8;
const MARKER_EOI: u8 = 0xD9;
const MARKER_SOS: u8 = 0xDA;
const MARKER_DQT: u8 = 0xDB;
const MARKER_DRI: u8 = 0xDD;
const MARKER_DHT: u8 = 0xC4;
const MARKER_DAC: u8 = 0xCC;
const MARKER_SOF0: u8 = 0xC0;
const MARKER_SOF1: u8 = 0xC1;
const MARKER_SOF2: u8 = 0xC2;
const MARKER_APP0: u8 = 0xE0;
const MARKER_APP1: u8 = 0xE1;
const MARKER_APP15: u8 = 0xEF;
const MARKER_COM: u8 = 0xFE;
const MARKER_RST0: u8 = 0xD0;
const MARKER_RST7: u8 = 0xD7;
const MARKER_TEM: u8 = 0x01;

const ZIGZAG_TO_NATURAL: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const ANNEX_K_DC_LUM_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const ANNEX_K_DC_LUM_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const ANNEX_K_DC_CHR_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const ANNEX_K_DC_CHR_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const ANNEX_K_AC_LUM_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const ANNEX_K_AC_LUM_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

const ANNEX_K_AC_CHR_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const ANNEX_K_AC_CHR_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
    0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
    0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

#[derive(Debug)]
pub(crate) enum DctTransformOutcome {
    Transformed {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
    FallbackToExif,
}

#[derive(Debug, Clone)]
struct QuantTable {
    is_16bit: bool,
    values_zigzag: [u16; 64],
}

impl QuantTable {
    fn transposed(&self) -> Self {
        let mut natural = [0_u16; 64];
        for (zz_idx, &nat_idx) in ZIGZAG_TO_NATURAL.iter().enumerate() {
            if let Some(&val) = self.values_zigzag.get(zz_idx)
                && let Some(slot) = natural.get_mut(nat_idx)
            {
                *slot = val;
            }
        }
        let mut transposed_nat = [0_u16; 64];
        for row in 0..8_usize {
            for col in 0..8_usize {
                if let Some(&val) = natural.get(col * 8 + row)
                    && let Some(slot) = transposed_nat.get_mut(row * 8 + col)
                {
                    *slot = val;
                }
            }
        }
        let mut out_zigzag = [0_u16; 64];
        for (zz_idx, &nat_idx) in ZIGZAG_TO_NATURAL.iter().enumerate() {
            if let Some(&val) = transposed_nat.get(nat_idx)
                && let Some(slot) = out_zigzag.get_mut(zz_idx)
            {
                *slot = val;
            }
        }
        Self {
            is_16bit: self.is_16bit,
            values_zigzag: out_zigzag,
        }
    }
}

#[derive(Debug, Clone)]
struct HuffmanDecodeTable {
    min_code: [i32; 17],
    max_code: [i32; 17],
    val_ptr: [usize; 17],
    symbols: Vec<u8>,
    fast_lut: [(u8, u8); 256],
}

impl HuffmanDecodeTable {
    fn from_dht(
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
struct HuffmanEncodeTable {
    codes: [(u16, u8); 256],
}

impl HuffmanEncodeTable {
    fn from_spec(counts: &[u8; 16], symbols: &[u8]) -> Self {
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

    fn lookup(&self, symbol: u8) -> Option<(u16, u8)> {
        let &(code, len) = self.codes.get(usize::from(symbol))?;
        if len == 0 { None } else { Some((code, len)) }
    }
}

#[derive(Debug, Clone, Copy)]
struct FrameComponent {
    id: u8,
    h_samp: u8,
    v_samp: u8,
    quant_table_id: u8,
}

#[derive(Debug, Clone)]
struct FrameHeader {
    sof_marker: u8,
    width: u16,
    height: u16,
    components: Vec<FrameComponent>,
}

#[derive(Debug, Clone, Copy)]
struct ScanComponentSelector {
    frame_comp_index: usize,
    dc_table_id: u8,
    ac_table_id: u8,
}

#[derive(Debug, Clone)]
struct PreservedSegment {
    marker: u8,
    payload: Vec<u8>,
}

#[derive(Debug)]
struct CompactBlockPlane {
    width_blocks: usize,
    height_blocks: usize,
    dc: Vec<i16>,
    ac_offsets: Vec<u32>,
    ac_lengths: Vec<u8>,
    ac_data: Vec<u8>,
}

impl CompactBlockPlane {
    fn try_new(
        width_blocks: usize,
        height_blocks: usize,
        memory_budget_remaining: &mut usize,
    ) -> Option<Self> {
        let total_blocks = width_blocks.checked_mul(height_blocks)?;
        let header_bytes = total_blocks.checked_mul(7)?;
        if header_bytes > *memory_budget_remaining {
            return None;
        }
        *memory_budget_remaining -= header_bytes;
        Some(Self {
            width_blocks,
            height_blocks,
            dc: vec![0_i16; total_blocks],
            ac_offsets: vec![0_u32; total_blocks],
            ac_lengths: vec![0_u8; total_blocks],
            ac_data: Vec::new(),
        })
    }

    fn store_block(
        &mut self,
        bx: usize,
        by: usize,
        zigzag_coeffs: &[i16; 64],
        memory_budget_remaining: &mut usize,
    ) -> Result<bool, ZeexError> {
        let block_index = by
            .checked_mul(self.width_blocks)
            .and_then(|base| base.checked_add(bx))
            .ok_or_else(|| ZeexError::Internal {
                detail: String::from("DCT block index overflow"),
            })?;
        let &dc_val = zigzag_coeffs.first().ok_or_else(|| ZeexError::Internal {
            detail: String::from("missing DC coefficient"),
        })?;
        if let Some(slot) = self.dc.get_mut(block_index) {
            *slot = dc_val;
        }

        let start_offset = self.ac_data.len();
        let mut encoded_ac = [0_u8; 189];
        let mut ac_written = 0_usize;

        for zz_idx in 1..64_usize {
            let val = zigzag_coeffs.get(zz_idx).copied().unwrap_or(0);
            if val == 0 {
                continue;
            }
            let pos_u8 = u8::try_from(zz_idx).unwrap_or(63);
            if let Ok(small) = i8::try_from(val) {
                let [raw_byte] = small.to_be_bytes();
                if let Some(slice) = encoded_ac.get_mut(ac_written..ac_written + 2) {
                    slice.copy_from_slice(&[pos_u8, raw_byte]);
                }
                ac_written += 2;
            } else {
                let [hi, lo] = val.to_be_bytes();
                if let Some(slice) = encoded_ac.get_mut(ac_written..ac_written + 3) {
                    slice.copy_from_slice(&[pos_u8 | 0x80, hi, lo]);
                }
                ac_written += 3;
            }
        }

        if ac_written > *memory_budget_remaining {
            return Ok(false);
        }
        *memory_budget_remaining -= ac_written;

        let Ok(offset_u32) = u32::try_from(start_offset) else {
            return Ok(false);
        };
        let len_u8 = u8::try_from(ac_written).map_err(|_| ZeexError::Internal {
            detail: String::from("packed AC block exceeds 255 bytes"),
        })?;

        if let Some(ac_slice) = encoded_ac.get(..ac_written) {
            self.ac_data.extend_from_slice(ac_slice);
        }
        if let Some(slot) = self.ac_offsets.get_mut(block_index) {
            *slot = offset_u32;
        }
        if let Some(slot) = self.ac_lengths.get_mut(block_index) {
            *slot = len_u8;
        }
        Ok(true)
    }

    fn load_natural_block(&self, bx: usize, by: usize) -> Result<[i16; 64], ZeexError> {
        let block_index = by
            .checked_mul(self.width_blocks)
            .and_then(|base| base.checked_add(bx))
            .ok_or_else(|| ZeexError::Internal {
                detail: String::from("DCT block lookup index overflow"),
            })?;
        let mut natural = [0_i16; 64];
        let dc_val = self.dc.get(block_index).copied().unwrap_or(0);
        if let Some(first) = natural.first_mut() {
            *first = dc_val;
        }

        let offset = usize::try_from(self.ac_offsets.get(block_index).copied().unwrap_or(0))
            .map_err(|_| ZeexError::Internal {
                detail: String::from("AC offset exceeds addressable memory"),
            })?;
        let byte_len = usize::from(self.ac_lengths.get(block_index).copied().unwrap_or(0));
        let slice =
            self.ac_data
                .get(offset..offset + byte_len)
                .ok_or_else(|| ZeexError::Internal {
                    detail: String::from("compact AC slice out of bounds"),
                })?;

        let mut cursor = 0_usize;
        while cursor < slice.len() {
            let tag = slice
                .get(cursor)
                .copied()
                .ok_or_else(|| ZeexError::Internal {
                    detail: String::from("truncated packed AC tag"),
                })?;
            let zz_idx = usize::from(tag & 0x7F);
            let value = if (tag & 0x80) == 0 {
                let raw = slice
                    .get(cursor + 1)
                    .copied()
                    .ok_or_else(|| ZeexError::Internal {
                        detail: String::from("truncated 8-bit packed AC value"),
                    })?;
                cursor += 2;
                i16::from(i8::from_be_bytes([raw]))
            } else {
                let hi = slice
                    .get(cursor + 1)
                    .copied()
                    .ok_or_else(|| ZeexError::Internal {
                        detail: String::from("truncated 16-bit packed AC high byte"),
                    })?;
                let lo = slice
                    .get(cursor + 2)
                    .copied()
                    .ok_or_else(|| ZeexError::Internal {
                        detail: String::from("truncated 16-bit packed AC low byte"),
                    })?;
                cursor += 3;
                i16::from_be_bytes([hi, lo])
            };
            if let Some(&nat_idx) = ZIGZAG_TO_NATURAL.get(zz_idx)
                && let Some(slot) = natural.get_mut(nat_idx)
            {
                *slot = value;
            }
        }

        Ok(natural)
    }
}

struct ScanBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_count: u8,
    hit_marker: Option<u8>,
}

impl<'a> ScanBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_count: 0,
            hit_marker: None,
        }
    }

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

    fn ensure_bits(&mut self, needed: u8, reported_path: &str) -> Result<(), ZeexError> {
        while self.bit_count < needed {
            if !self.pull_byte(reported_path)? {
                break;
            }
        }
        Ok(())
    }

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

    fn read_bits(&mut self, count: u8, reported_path: &str) -> Result<u32, ZeexError> {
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

    fn decode_huffman(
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

    fn consume_restart_marker(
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

    fn finish_scan_marker(&mut self, reported_path: &str) -> Result<u8, ZeexError> {
        self.bit_buf = 0;
        self.bit_count = 0;
        let mut marker = if let Some(found) = self.hit_marker.take() {
            found
        } else {
            self.read_next_marker(reported_path)?
        };

        while (MARKER_RST0..=MARKER_RST7).contains(&marker) {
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

struct ScanBitWriter {
    out: Vec<u8>,
    bit_buf: u64,
    bit_count: u8,
}

impl ScanBitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn write_bits(&mut self, bits: u32, count: u8) {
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

    fn finish(mut self) -> Vec<u8> {
        if self.bit_count > 0 {
            let pad = 8 - self.bit_count;
            let pad_bits = (1_u32 << pad) - 1;
            self.write_bits(pad_bits, pad);
        }
        self.out
    }
}

fn jpeg_dct_error(reported_path: &str, detail: impl Into<String>) -> ZeexError {
    ZeexError::InvalidImageData {
        path: reported_path.to_owned(),
        reason: detail.into(),
    }
}

fn extend_magnitude(raw: u32, category: u8) -> Result<i16, ZeexError> {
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

fn encode_magnitude(value: i32) -> (u8, u32) {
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

struct ParsedDctImage {
    quant_tables: [Option<QuantTable>; 4],
    dc_tables: [Option<HuffmanDecodeTable>; 4],
    ac_tables: [Option<HuffmanDecodeTable>; 4],
    preserved_segments: Vec<PreservedSegment>,
    restart_interval: u16,
    frame_header: Option<FrameHeader>,
    decoded_planes: Option<Vec<CompactBlockPlane>>,
    decoded_components: [bool; 4],
    remaining_memory_budget: usize,
    pending_marker: Option<u8>,
    saw_eoi: bool,
}

impl ParsedDctImage {
    fn new(max_memory_bytes: usize) -> Self {
        Self {
            quant_tables: [None, None, None, None],
            dc_tables: [None, None, None, None],
            ac_tables: [None, None, None, None],
            preserved_segments: Vec::new(),
            restart_interval: 0,
            frame_header: None,
            decoded_planes: None,
            decoded_components: [false; 4],
            remaining_memory_budget: max_memory_bytes,
            pending_marker: None,
            saw_eoi: false,
        }
    }

    fn ensure_planes(&mut self) -> Result<bool, ZeexError> {
        if self.decoded_planes.is_some() {
            return Ok(true);
        }
        let frame = self
            .frame_header
            .as_ref()
            .ok_or_else(|| ZeexError::Internal {
                detail: String::from("missing frame header when allocating DCT planes"),
            })?;
        let (max_h, max_v) = frame_max_sampling(frame);
        let mcu_cols = usize::from(frame.width) / (usize::from(max_h) * 8);
        let mcu_rows = usize::from(frame.height) / (usize::from(max_v) * 8);
        let mut planes = Vec::with_capacity(frame.components.len());
        for &comp in &frame.components {
            let (eff_h, eff_v) = effective_sampling(&frame.components, comp);
            let plane_cols = mcu_cols * usize::from(eff_h);
            let plane_rows = mcu_rows * usize::from(eff_v);
            let Some(plane) = CompactBlockPlane::try_new(
                plane_cols,
                plane_rows,
                &mut self.remaining_memory_budget,
            ) else {
                return Ok(false);
            };
            planes.push(plane);
        }
        self.decoded_planes = Some(planes);
        Ok(true)
    }

    fn all_components_decoded(&self) -> bool {
        let Some(frame) = self.frame_header.as_ref() else {
            return false;
        };
        (0..frame.components.len())
            .all(|idx| self.decoded_components.get(idx).copied().unwrap_or(false))
    }
}

enum MarkerStep {
    Continue,
    FallbackToExif,
}

fn process_dct_marker(
    state: &mut ParsedDctImage,
    marker: u8,
    jpeg_bytes: &[u8],
    pos: &mut usize,
    reported_path: &str,
) -> Result<MarkerStep, ZeexError> {
    let payload = read_segment_payload(jpeg_bytes, pos, reported_path)?;

    match marker {
        MARKER_DQT => parse_dqt_segment(payload, &mut state.quant_tables, reported_path)?,
        MARKER_DHT => {
            parse_dht_segment(
                payload,
                &mut state.dc_tables,
                &mut state.ac_tables,
                reported_path,
            )?;
        }
        MARKER_DRI => {
            let [hi, lo] = payload
                .try_into()
                .map_err(|_| jpeg_dct_error(reported_path, "invalid JPEG DRI segment length"))?;
            state.restart_interval = u16::from_be_bytes([hi, lo]);
        }
        MARKER_SOF0 | MARKER_SOF1 => {
            if state.frame_header.is_some() {
                return Err(jpeg_dct_error(reported_path, "duplicate JPEG SOF marker"));
            }
            state.frame_header = Some(parse_sof_segment(marker, payload, reported_path)?);
        }
        MARKER_SOF2 => return Ok(MarkerStep::FallbackToExif),
        MARKER_DAC => {
            return Err(jpeg_dct_error(
                reported_path,
                "arithmetic-coded JPEG is not supported",
            ));
        }
        0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
            return Err(jpeg_dct_error(
                reported_path,
                "unsupported JPEG coding process",
            ));
        }
        MARKER_APP0..=MARKER_APP15 | MARKER_COM => {
            state.preserved_segments.push(PreservedSegment {
                marker,
                payload: payload.to_vec(),
            });
        }
        MARKER_SOS => {
            return process_sos_marker(state, payload, jpeg_bytes, pos, reported_path);
        }
        _ => {}
    }

    Ok(MarkerStep::Continue)
}

fn process_sos_marker(
    state: &mut ParsedDctImage,
    payload: &[u8],
    jpeg_bytes: &[u8],
    pos: &mut usize,
    reported_path: &str,
) -> Result<MarkerStep, ZeexError> {
    let frame = state
        .frame_header
        .clone()
        .ok_or_else(|| jpeg_dct_error(reported_path, "JPEG SOS encountered before SOF"))?;
    let Some(selectors) = parse_sos_selectors(payload, &frame, reported_path)? else {
        return Ok(MarkerStep::FallbackToExif);
    };
    if !is_frame_mcu_aligned(&frame) {
        return Ok(MarkerStep::FallbackToExif);
    }
    for sel in &selectors {
        if state
            .decoded_components
            .get(sel.frame_comp_index)
            .copied()
            .unwrap_or(true)
        {
            return Ok(MarkerStep::FallbackToExif);
        }
    }
    if !state.ensure_planes()? {
        return Ok(MarkerStep::FallbackToExif);
    }

    let scan_slice = jpeg_bytes
        .get(*pos..)
        .ok_or_else(|| jpeg_dct_error(reported_path, "missing JPEG entropy scan payload"))?;
    let planes = state
        .decoded_planes
        .as_mut()
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("DCT planes missing after allocation"),
        })?;
    let (fits, consumed, trailing_marker) = decode_baseline_scan_into_planes(
        scan_slice,
        &frame,
        &selectors,
        &state.dc_tables,
        &state.ac_tables,
        state.restart_interval,
        planes,
        &mut state.remaining_memory_budget,
        reported_path,
    )?;
    if !fits {
        return Ok(MarkerStep::FallbackToExif);
    }
    for sel in &selectors {
        if let Some(flag) = state.decoded_components.get_mut(sel.frame_comp_index) {
            *flag = true;
        }
    }
    *pos = pos.saturating_add(consumed);
    state.pending_marker = Some(trailing_marker);
    Ok(MarkerStep::Continue)
}

pub(crate) fn try_lossless_dct_transform(
    jpeg_bytes: &[u8],
    transform: ExifOrientation,
    max_memory_bytes: usize,
    reported_path: &str,
) -> Result<DctTransformOutcome, ZeexError> {
    if jpeg_bytes.get(0..2) != Some(&[MARKER_PREFIX, MARKER_SOI]) {
        return Err(jpeg_dct_error(reported_path, "invalid JPEG SOI marker"));
    }

    let mut state = ParsedDctImage::new(max_memory_bytes);
    let mut pos = 2_usize;

    while pos < jpeg_bytes.len() || state.pending_marker.is_some() {
        let marker = if let Some(pending) = state.pending_marker.take() {
            pending
        } else {
            let Some(found) = read_marker_at(jpeg_bytes, &mut pos, reported_path)? else {
                break;
            };
            found
        };

        if marker == MARKER_EOI {
            state.saw_eoi = true;
            break;
        }
        if marker == MARKER_TEM || (MARKER_RST0..=MARKER_RST7).contains(&marker) {
            continue;
        }
        if marker == MARKER_SOI {
            return Err(jpeg_dct_error(
                reported_path,
                "unexpected nested SOI marker",
            ));
        }

        match process_dct_marker(&mut state, marker, jpeg_bytes, &mut pos, reported_path)? {
            MarkerStep::Continue => {}
            MarkerStep::FallbackToExif => return Ok(DctTransformOutcome::FallbackToExif),
        }
    }

    if !state.saw_eoi {
        return Err(jpeg_dct_error(reported_path, "missing JPEG EOI marker"));
    }
    if !state.all_components_decoded() {
        return Ok(DctTransformOutcome::FallbackToExif);
    }
    let frame = state
        .frame_header
        .as_ref()
        .ok_or_else(|| jpeg_dct_error(reported_path, "missing JPEG SOF frame header"))?;
    let planes = state
        .decoded_planes
        .as_ref()
        .ok_or_else(|| jpeg_dct_error(reported_path, "missing JPEG scan data"))?;

    let Some(reencoded) = encode_transformed_jpeg(
        frame,
        &state.quant_tables,
        &state.preserved_segments,
        planes,
        transform,
        jpeg_bytes.len(),
        reported_path,
    )?
    else {
        return Ok(DctTransformOutcome::FallbackToExif);
    };

    let (out_width, out_height) =
        transform.oriented_dimensions(u32::from(frame.width), u32::from(frame.height));

    Ok(DctTransformOutcome::Transformed {
        width: out_width,
        height: out_height,
        bytes: reencoded,
    })
}

pub(crate) fn rewrite_jpeg_exif_orientation(
    jpeg_bytes: &[u8],
    new_orientation: ExifOrientation,
    reported_path: &str,
) -> Result<Vec<u8>, ZeexError> {
    if jpeg_bytes.get(0..2) != Some(&[MARKER_PREFIX, MARKER_SOI]) {
        return Err(jpeg_dct_error(reported_path, "invalid JPEG SOI marker"));
    }

    let mut out = Vec::with_capacity(jpeg_bytes.len().saturating_add(64));
    out.extend_from_slice(&[MARKER_PREFIX, MARKER_SOI]);

    let mut pos = 2_usize;
    let mut updated_exif = false;
    let mut insertion_offset_after_app0: Option<usize> = None;

    while pos < jpeg_bytes.len() {
        let marker_start = pos;
        let Some(marker) = read_marker_at(jpeg_bytes, &mut pos, reported_path)? else {
            break;
        };

        if marker == MARKER_SOS || marker == MARKER_EOI {
            if !updated_exif {
                let minimal = build_minimal_exif_app1_payload(new_orientation);
                if let Some(insert_at) = insertion_offset_after_app0 {
                    let mut segment_bytes = Vec::with_capacity(minimal.len() + 4);
                    write_segment(&mut segment_bytes, MARKER_APP1, &minimal)?;
                    let tail = out.split_off(insert_at);
                    out.extend_from_slice(&segment_bytes);
                    out.extend_from_slice(&tail);
                } else {
                    write_segment(&mut out, MARKER_APP1, &minimal)?;
                }
            }
            if let Some(rest) = jpeg_bytes.get(marker_start..) {
                out.extend_from_slice(rest);
            }
            return Ok(out);
        }

        if marker == MARKER_TEM || (MARKER_RST0..=MARKER_RST7).contains(&marker) {
            out.extend_from_slice(&[MARKER_PREFIX, marker]);
            continue;
        }

        let payload = read_segment_payload(jpeg_bytes, &mut pos, reported_path)?;

        if marker == MARKER_APP1 && is_exif_app1_payload(payload) && !updated_exif {
            let new_payload = update_exif_app1_orientation(payload, new_orientation)
                .unwrap_or_else(|| build_minimal_exif_app1_payload(new_orientation));
            write_segment(&mut out, MARKER_APP1, &new_payload)?;
            updated_exif = true;
        } else {
            write_segment(&mut out, marker, payload)?;
            if marker == MARKER_APP0 && insertion_offset_after_app0.is_none() {
                insertion_offset_after_app0 = Some(out.len());
            }
        }
    }

    Err(jpeg_dct_error(
        reported_path,
        "truncated JPEG missing SOS or EOI marker",
    ))
}

fn read_marker_at(
    bytes: &[u8],
    pos: &mut usize,
    reported_path: &str,
) -> Result<Option<u8>, ZeexError> {
    if *pos >= bytes.len() {
        return Ok(None);
    }
    let first = bytes
        .get(*pos)
        .copied()
        .ok_or_else(|| jpeg_dct_error(reported_path, "truncated JPEG marker"))?;
    if first != MARKER_PREFIX {
        return Err(jpeg_dct_error(
            reported_path,
            "expected 0xFF JPEG marker prefix",
        ));
    }
    while let Some(&byte) = bytes.get(*pos) {
        *pos += 1;
        if byte != MARKER_PREFIX {
            return Ok(Some(byte));
        }
    }
    Err(jpeg_dct_error(
        reported_path,
        "truncated JPEG marker after 0xFF",
    ))
}

fn read_segment_payload<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    reported_path: &str,
) -> Result<&'a [u8], ZeexError> {
    let len_slice = bytes
        .get(*pos..*pos + 2)
        .ok_or_else(|| jpeg_dct_error(reported_path, "truncated JPEG segment length"))?;
    let [hi, lo]: [u8; 2] = len_slice
        .try_into()
        .map_err(|_| jpeg_dct_error(reported_path, "invalid JPEG segment length slice"))?;
    let seg_len = usize::from(u16::from_be_bytes([hi, lo]));
    if seg_len < 2 {
        return Err(jpeg_dct_error(
            reported_path,
            "JPEG segment length smaller than 2",
        ));
    }
    let payload_len = seg_len - 2;
    let payload_start = *pos + 2;
    let payload_end = payload_start
        .checked_add(payload_len)
        .ok_or_else(|| jpeg_dct_error(reported_path, "JPEG segment length overflow"))?;
    let payload = bytes
        .get(payload_start..payload_end)
        .ok_or_else(|| jpeg_dct_error(reported_path, "truncated JPEG segment payload"))?;
    *pos = payload_end;
    Ok(payload)
}

fn parse_dqt_segment(
    payload: &[u8],
    quant_tables: &mut [Option<QuantTable>; 4],
    reported_path: &str,
) -> Result<(), ZeexError> {
    let mut cursor = 0_usize;
    while cursor < payload.len() {
        let info = payload
            .get(cursor)
            .copied()
            .ok_or_else(|| jpeg_dct_error(reported_path, "truncated DQT header"))?;
        cursor += 1;
        let precision = info >> 4;
        let table_id = usize::from(info & 0x0F);
        if precision > 1 || table_id >= 4 {
            return Err(jpeg_dct_error(
                reported_path,
                "invalid DQT precision or table identifier",
            ));
        }

        let mut values_zigzag = [0_u16; 64];
        if precision == 0 {
            let table_bytes = payload
                .get(cursor..cursor + 64)
                .ok_or_else(|| jpeg_dct_error(reported_path, "truncated 8-bit DQT table"))?;
            cursor += 64;
            for (dst, &src) in values_zigzag.iter_mut().zip(table_bytes) {
                *dst = u16::from(src);
            }
        } else {
            let table_bytes = payload
                .get(cursor..cursor + 128)
                .ok_or_else(|| jpeg_dct_error(reported_path, "truncated 16-bit DQT table"))?;
            cursor += 128;
            let (chunks, _) = table_bytes.as_chunks::<2>();
            for (dst, &[hi, lo]) in values_zigzag.iter_mut().zip(chunks) {
                *dst = u16::from_be_bytes([hi, lo]);
            }
        }

        if let Some(slot) = quant_tables.get_mut(table_id) {
            *slot = Some(QuantTable {
                is_16bit: precision == 1,
                values_zigzag,
            });
        }
    }
    Ok(())
}

fn parse_dht_segment(
    payload: &[u8],
    dc_tables: &mut [Option<HuffmanDecodeTable>; 4],
    ac_tables: &mut [Option<HuffmanDecodeTable>; 4],
    reported_path: &str,
) -> Result<(), ZeexError> {
    let mut cursor = 0_usize;
    while cursor < payload.len() {
        let info = payload
            .get(cursor)
            .copied()
            .ok_or_else(|| jpeg_dct_error(reported_path, "truncated DHT header"))?;
        cursor += 1;
        let table_class = info >> 4;
        let table_id = usize::from(info & 0x0F);
        if table_class > 1 || table_id >= 4 {
            return Err(jpeg_dct_error(
                reported_path,
                "invalid DHT table class or identifier",
            ));
        }
        let counts_slice = payload
            .get(cursor..cursor + 16)
            .ok_or_else(|| jpeg_dct_error(reported_path, "truncated DHT length counts"))?;
        let counts: [u8; 16] = counts_slice
            .try_into()
            .map_err(|_| jpeg_dct_error(reported_path, "invalid DHT length counts"))?;
        cursor += 16;

        let total_symbols: usize = counts.iter().map(|&c| usize::from(c)).sum();
        if total_symbols > 256 {
            return Err(jpeg_dct_error(
                reported_path,
                "DHT table contains more than 256 symbols",
            ));
        }
        let symbols = payload
            .get(cursor..cursor + total_symbols)
            .ok_or_else(|| jpeg_dct_error(reported_path, "truncated DHT symbols"))?
            .to_vec();
        cursor += total_symbols;

        let table = HuffmanDecodeTable::from_dht(counts, symbols, reported_path)?;
        if table_class == 0 {
            if let Some(slot) = dc_tables.get_mut(table_id) {
                *slot = Some(table);
            }
        } else if let Some(slot) = ac_tables.get_mut(table_id) {
            *slot = Some(table);
        }
    }
    Ok(())
}

fn parse_sof_segment(
    sof_marker: u8,
    payload: &[u8],
    reported_path: &str,
) -> Result<FrameHeader, ZeexError> {
    let header_slice = payload
        .get(0..6)
        .ok_or_else(|| jpeg_dct_error(reported_path, "truncated JPEG SOF header"))?;
    let [precision, h_hi, h_lo, w_hi, w_lo, comp_count]: [u8; 6] = header_slice
        .try_into()
        .map_err(|_| jpeg_dct_error(reported_path, "invalid JPEG SOF header"))?;
    if precision != 8 {
        return Err(jpeg_dct_error(
            reported_path,
            "only 8-bit JPEG precision is supported",
        ));
    }
    let height = u16::from_be_bytes([h_hi, h_lo]);
    let width = u16::from_be_bytes([w_hi, w_lo]);
    let num_components = usize::from(comp_count);
    if width == 0 || height == 0 || num_components == 0 || num_components > 4 {
        return Err(jpeg_dct_error(
            reported_path,
            "invalid JPEG SOF dimensions or component count",
        ));
    }
    if payload.len() != 6 + num_components * 3 {
        return Err(jpeg_dct_error(
            reported_path,
            "JPEG SOF payload length does not match component count",
        ));
    }

    let mut components = Vec::with_capacity(num_components);
    for idx in 0..num_components {
        let base = 6 + idx * 3;
        let comp_slice = payload
            .get(base..base + 3)
            .ok_or_else(|| jpeg_dct_error(reported_path, "truncated SOF component entry"))?;
        let [id, sampling, quant_table_id]: [u8; 3] = comp_slice
            .try_into()
            .map_err(|_| jpeg_dct_error(reported_path, "invalid SOF component entry"))?;
        let h_samp = sampling >> 4;
        let v_samp = sampling & 0x0F;
        if !(1..=4).contains(&h_samp) || !(1..=4).contains(&v_samp) || quant_table_id >= 4 {
            return Err(jpeg_dct_error(
                reported_path,
                "invalid JPEG component sampling factor or quantization table ID",
            ));
        }
        if components
            .iter()
            .any(|existing: &FrameComponent| existing.id == id)
        {
            return Err(jpeg_dct_error(
                reported_path,
                "duplicate component identifier in JPEG SOF",
            ));
        }
        components.push(FrameComponent {
            id,
            h_samp,
            v_samp,
            quant_table_id,
        });
    }

    Ok(FrameHeader {
        sof_marker,
        width,
        height,
        components,
    })
}

fn parse_sos_selectors(
    payload: &[u8],
    frame: &FrameHeader,
    reported_path: &str,
) -> Result<Option<Vec<ScanComponentSelector>>, ZeexError> {
    let comp_count = usize::from(
        payload
            .first()
            .copied()
            .ok_or_else(|| jpeg_dct_error(reported_path, "empty JPEG SOS header"))?,
    );
    if comp_count == 0
        || comp_count > frame.components.len()
        || payload.len() != 1 + comp_count * 2 + 3
    {
        return Err(jpeg_dct_error(
            reported_path,
            "invalid JPEG SOS header length",
        ));
    }

    let mut selectors = Vec::with_capacity(comp_count);
    for idx in 0..comp_count {
        let base = 1 + idx * 2;
        let entry = payload
            .get(base..base + 2)
            .ok_or_else(|| jpeg_dct_error(reported_path, "truncated SOS component selector"))?;
        let [comp_id, table_ids]: [u8; 2] = entry
            .try_into()
            .map_err(|_| jpeg_dct_error(reported_path, "invalid SOS component selector"))?;
        let dc_table_id = table_ids >> 4;
        let ac_table_id = table_ids & 0x0F;
        if dc_table_id >= 4 || ac_table_id >= 4 {
            return Err(jpeg_dct_error(
                reported_path,
                "invalid SOS Huffman table selector",
            ));
        }
        let frame_comp_index = frame
            .components
            .iter()
            .position(|comp| comp.id == comp_id)
            .ok_or_else(|| {
                jpeg_dct_error(reported_path, "SOS references unknown frame component")
            })?;
        if selectors
            .iter()
            .any(|existing: &ScanComponentSelector| existing.frame_comp_index == frame_comp_index)
        {
            return Err(jpeg_dct_error(
                reported_path,
                "duplicate component in JPEG SOS header",
            ));
        }
        selectors.push(ScanComponentSelector {
            frame_comp_index,
            dc_table_id,
            ac_table_id,
        });
    }

    let spectral = payload
        .get(1 + comp_count * 2..1 + comp_count * 2 + 3)
        .ok_or_else(|| jpeg_dct_error(reported_path, "truncated SOS spectral selector"))?;
    let [ss, se, ah_al]: [u8; 3] = spectral
        .try_into()
        .map_err(|_| jpeg_dct_error(reported_path, "invalid SOS spectral selector"))?;
    if ss != 0 || se != 63 || ah_al != 0 {
        return Ok(None);
    }

    Ok(Some(selectors))
}

fn effective_sampling(components: &[FrameComponent], comp: FrameComponent) -> (u8, u8) {
    if components.len() == 1 {
        (1, 1)
    } else {
        (comp.h_samp, comp.v_samp)
    }
}

fn frame_max_sampling(frame: &FrameHeader) -> (u8, u8) {
    if frame.components.len() == 1 {
        return (1, 1);
    }
    let mut max_h = 1_u8;
    let mut max_v = 1_u8;
    for comp in &frame.components {
        max_h = max_h.max(comp.h_samp);
        max_v = max_v.max(comp.v_samp);
    }
    (max_h, max_v)
}

fn is_frame_mcu_aligned(frame: &FrameHeader) -> bool {
    let (max_h, max_v) = frame_max_sampling(frame);
    let mcu_w = u16::from(max_h) * 8;
    let mcu_h = u16::from(max_v) * 8;
    frame.width.is_multiple_of(mcu_w) && frame.height.is_multiple_of(mcu_h)
}

fn decode_single_dct_block(
    reader: &mut ScanBitReader<'_>,
    dc_table: &HuffmanDecodeTable,
    ac_table: &HuffmanDecodeTable,
    prev_dc: &mut i32,
    reported_path: &str,
) -> Result<[i16; 64], ZeexError> {
    let mut coeffs = [0_i16; 64];

    let dc_cat = reader.decode_huffman(dc_table, reported_path)?;
    if dc_cat > 15 {
        return Err(jpeg_dct_error(
            reported_path,
            "invalid JPEG DC magnitude category",
        ));
    }
    let dc_bits = reader.read_bits(dc_cat, reported_path)?;
    let dc_diff = i32::from(extend_magnitude(dc_bits, dc_cat)?);
    *prev_dc += dc_diff;
    let dc_i16 = i16::try_from(*prev_dc)
        .map_err(|_| jpeg_dct_error(reported_path, "JPEG DC coefficient out of i16 range"))?;
    if let Some(first) = coeffs.first_mut() {
        *first = dc_i16;
    }

    let mut zz_idx = 1_usize;
    while zz_idx < 64 {
        let rs = reader.decode_huffman(ac_table, reported_path)?;
        let run = usize::from(rs >> 4);
        let size = rs & 0x0F;
        if size == 0 {
            if run == 15 {
                zz_idx += 16;
            } else {
                break;
            }
        } else {
            zz_idx += run;
            if zz_idx >= 64 {
                return Err(jpeg_dct_error(
                    reported_path,
                    "JPEG AC run length exceeds 8x8 block boundary",
                ));
            }
            let ac_bits = reader.read_bits(size, reported_path)?;
            let ac_val = extend_magnitude(ac_bits, size)?;
            if let Some(slot) = coeffs.get_mut(zz_idx) {
                *slot = ac_val;
            }
            zz_idx += 1;
        }
    }

    Ok(coeffs)
}

#[allow(clippy::too_many_arguments)]
fn decode_baseline_scan_into_planes(
    scan_slice: &[u8],
    frame: &FrameHeader,
    selectors: &[ScanComponentSelector],
    dc_tables: &[Option<HuffmanDecodeTable>; 4],
    ac_tables: &[Option<HuffmanDecodeTable>; 4],
    restart_interval: u16,
    planes: &mut [CompactBlockPlane],
    remaining_budget: &mut usize,
    reported_path: &str,
) -> Result<(bool, usize, u8), ZeexError> {
    for sel in selectors {
        let dc_present = dc_tables
            .get(usize::from(sel.dc_table_id))
            .is_some_and(Option::is_some);
        let ac_present = ac_tables
            .get(usize::from(sel.ac_table_id))
            .is_some_and(Option::is_some);
        if !dc_present || !ac_present {
            return Err(jpeg_dct_error(
                reported_path,
                "JPEG scan references undefined Huffman table",
            ));
        }
    }

    let mut reader = ScanBitReader::new(scan_slice);
    let restart_every = usize::from(restart_interval);

    let fits = if let [single] = selectors {
        decode_non_interleaved_scan(
            &mut reader,
            *single,
            dc_tables,
            ac_tables,
            restart_every,
            planes,
            remaining_budget,
            reported_path,
        )?
    } else {
        decode_interleaved_scan(
            &mut reader,
            frame,
            selectors,
            dc_tables,
            ac_tables,
            restart_every,
            planes,
            remaining_budget,
            reported_path,
        )?
    };
    if !fits {
        return Ok((false, 0, 0));
    }

    let trailing_marker = reader.finish_scan_marker(reported_path)?;
    Ok((true, reader.pos, trailing_marker))
}

#[allow(clippy::too_many_arguments)]
fn decode_interleaved_scan(
    reader: &mut ScanBitReader<'_>,
    frame: &FrameHeader,
    selectors: &[ScanComponentSelector],
    dc_tables: &[Option<HuffmanDecodeTable>; 4],
    ac_tables: &[Option<HuffmanDecodeTable>; 4],
    restart_every: usize,
    planes: &mut [CompactBlockPlane],
    remaining_budget: &mut usize,
    reported_path: &str,
) -> Result<bool, ZeexError> {
    let (max_h, max_v) = frame_max_sampling(frame);
    let mcu_cols = usize::from(frame.width) / (usize::from(max_h) * 8);
    let mcu_rows = usize::from(frame.height) / (usize::from(max_v) * 8);

    let mut prev_dc = [0_i32; 4];
    let total_mcus = mcu_cols * mcu_rows;
    let mut mcus_decoded = 0_usize;
    let mut restart_seq = 0_u8;

    for mcu_y in 0..mcu_rows {
        for mcu_x in 0..mcu_cols {
            for sel in selectors {
                let comp = frame.components.get(sel.frame_comp_index).ok_or_else(|| {
                    ZeexError::Internal {
                        detail: String::from("component index out of bounds during scan decode"),
                    }
                })?;
                let dc_table = dc_tables
                    .get(usize::from(sel.dc_table_id))
                    .and_then(Option::as_ref)
                    .ok_or_else(|| {
                        jpeg_dct_error(reported_path, "missing DC Huffman table during scan")
                    })?;
                let ac_table = ac_tables
                    .get(usize::from(sel.ac_table_id))
                    .and_then(Option::as_ref)
                    .ok_or_else(|| {
                        jpeg_dct_error(reported_path, "missing AC Huffman table during scan")
                    })?;

                let (eff_h, eff_v) = effective_sampling(&frame.components, *comp);
                for sub_y in 0..usize::from(eff_v) {
                    for sub_x in 0..usize::from(eff_h) {
                        let dc_acc = prev_dc.get_mut(sel.frame_comp_index).ok_or_else(|| {
                            ZeexError::Internal {
                                detail: String::from("DC predictor index out of bounds"),
                            }
                        })?;
                        let coeffs = decode_single_dct_block(
                            reader,
                            dc_table,
                            ac_table,
                            dc_acc,
                            reported_path,
                        )?;
                        let block_col = mcu_x * usize::from(eff_h) + sub_x;
                        let block_row = mcu_y * usize::from(eff_v) + sub_y;
                        let plane = planes.get_mut(sel.frame_comp_index).ok_or_else(|| {
                            ZeexError::Internal {
                                detail: String::from("component block plane index out of bounds"),
                            }
                        })?;
                        if !plane.store_block(block_col, block_row, &coeffs, remaining_budget)? {
                            return Ok(false);
                        }
                    }
                }
            }

            mcus_decoded += 1;
            if restart_every > 0
                && mcus_decoded.is_multiple_of(restart_every)
                && mcus_decoded < total_mcus
            {
                reader.consume_restart_marker(restart_seq, reported_path)?;
                restart_seq = restart_seq.wrapping_add(1) & 7;
                prev_dc = [0_i32; 4];
            }
        }
    }

    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn decode_non_interleaved_scan(
    reader: &mut ScanBitReader<'_>,
    selector: ScanComponentSelector,
    dc_tables: &[Option<HuffmanDecodeTable>; 4],
    ac_tables: &[Option<HuffmanDecodeTable>; 4],
    restart_every: usize,
    planes: &mut [CompactBlockPlane],
    remaining_budget: &mut usize,
    reported_path: &str,
) -> Result<bool, ZeexError> {
    let dc_table = dc_tables
        .get(usize::from(selector.dc_table_id))
        .and_then(Option::as_ref)
        .ok_or_else(|| jpeg_dct_error(reported_path, "missing DC Huffman table during scan"))?;
    let ac_table = ac_tables
        .get(usize::from(selector.ac_table_id))
        .and_then(Option::as_ref)
        .ok_or_else(|| jpeg_dct_error(reported_path, "missing AC Huffman table during scan"))?;
    let plane = planes
        .get_mut(selector.frame_comp_index)
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("component block plane index out of bounds"),
        })?;

    let width_blocks = plane.width_blocks;
    let height_blocks = plane.height_blocks;
    let total_blocks = width_blocks * height_blocks;
    let mut prev_dc = 0_i32;
    let mut blocks_decoded = 0_usize;
    let mut restart_seq = 0_u8;

    for block_row in 0..height_blocks {
        for block_col in 0..width_blocks {
            let coeffs =
                decode_single_dct_block(reader, dc_table, ac_table, &mut prev_dc, reported_path)?;
            if !plane.store_block(block_col, block_row, &coeffs, remaining_budget)? {
                return Ok(false);
            }
            blocks_decoded += 1;
            if restart_every > 0
                && blocks_decoded.is_multiple_of(restart_every)
                && blocks_decoded < total_blocks
            {
                reader.consume_restart_marker(restart_seq, reported_path)?;
                restart_seq = restart_seq.wrapping_add(1) & 7;
                prev_dc = 0;
            }
        }
    }

    Ok(true)
}

fn transform_natural_dct_block(src: &[i16; 64], transform: ExifOrientation) -> [i16; 64] {
    let mut out_zigzag = [0_i16; 64];
    for (zz_idx, &nat_idx) in ZIGZAG_TO_NATURAL.iter().enumerate() {
        let out_v = nat_idx / 8;
        let out_u = nat_idx % 8;
        let (src_v, src_u, negate) = match transform {
            ExifOrientation::Normal => (out_v, out_u, false),
            ExifOrientation::FlipHorizontal => (out_v, out_u, (out_u & 1) == 1),
            ExifOrientation::Rotate180 => (out_v, out_u, ((out_u + out_v) & 1) == 1),
            ExifOrientation::FlipVertical => (out_v, out_u, (out_v & 1) == 1),
            ExifOrientation::Transpose => (out_u, out_v, false),
            ExifOrientation::Rotate90Cw => (out_u, out_v, (out_u & 1) == 1),
            ExifOrientation::Transverse => (out_u, out_v, ((out_u + out_v) & 1) == 1),
            ExifOrientation::Rotate270Cw => (out_u, out_v, (out_v & 1) == 1),
        };
        let raw_val = src.get(src_v * 8 + src_u).copied().unwrap_or(0);
        let transformed_val = if negate {
            raw_val.wrapping_neg()
        } else {
            raw_val
        };
        if let Some(slot) = out_zigzag.get_mut(zz_idx) {
            *slot = transformed_val;
        }
    }
    out_zigzag
}

fn map_output_block_to_source(
    out_col: usize,
    out_row: usize,
    src_cols: usize,
    src_rows: usize,
    transform: ExifOrientation,
) -> (usize, usize) {
    match transform {
        ExifOrientation::Normal => (out_col, out_row),
        ExifOrientation::FlipHorizontal => (src_cols - 1 - out_col, out_row),
        ExifOrientation::Rotate180 => (src_cols - 1 - out_col, src_rows - 1 - out_row),
        ExifOrientation::FlipVertical => (out_col, src_rows - 1 - out_row),
        ExifOrientation::Transpose => (out_row, out_col),
        ExifOrientation::Rotate90Cw => (out_row, src_rows - 1 - out_col),
        ExifOrientation::Transverse => (src_cols - 1 - out_row, src_rows - 1 - out_col),
        ExifOrientation::Rotate270Cw => (src_cols - 1 - out_row, out_col),
    }
}

fn encode_single_dct_block(
    writer: &mut ScanBitWriter,
    zigzag_block: &[i16; 64],
    prev_dc: &mut i32,
    dc_enc: &HuffmanEncodeTable,
    ac_enc: &HuffmanEncodeTable,
) -> bool {
    let dc_val = i32::from(zigzag_block.first().copied().unwrap_or(0));
    let dc_diff = dc_val - *prev_dc;
    *prev_dc = dc_val;

    let (dc_cat, dc_bits) = encode_magnitude(dc_diff);
    let Some((dc_code, dc_code_len)) = dc_enc.lookup(dc_cat) else {
        return false;
    };
    writer.write_bits(u32::from(dc_code), dc_code_len);
    writer.write_bits(dc_bits, dc_cat);

    let mut zero_run = 0_u8;
    for zz_idx in 1..64_usize {
        let ac_val = i32::from(zigzag_block.get(zz_idx).copied().unwrap_or(0));
        if ac_val == 0 {
            zero_run += 1;
            continue;
        }
        while zero_run >= 16 {
            let Some((zrl_code, zrl_len)) = ac_enc.lookup(0xF0) else {
                return false;
            };
            writer.write_bits(u32::from(zrl_code), zrl_len);
            zero_run -= 16;
        }
        let (ac_cat, ac_bits) = encode_magnitude(ac_val);
        let symbol = (zero_run << 4) | ac_cat;
        let Some((ac_code, ac_code_len)) = ac_enc.lookup(symbol) else {
            return false;
        };
        writer.write_bits(u32::from(ac_code), ac_code_len);
        writer.write_bits(ac_bits, ac_cat);
        zero_run = 0;
    }
    if zero_run > 0 {
        let Some((eob_code, eob_len)) = ac_enc.lookup(0x00) else {
            return false;
        };
        writer.write_bits(u32::from(eob_code), eob_len);
    }
    true
}

fn encode_transformed_scan(
    out_width: u16,
    out_height: u16,
    out_components: &[FrameComponent],
    planes: &[CompactBlockPlane],
    transform: ExifOrientation,
    estimated_capacity: usize,
) -> Result<Option<Vec<u8>>, ZeexError> {
    let mut out_max_h = 1_u8;
    let mut out_max_v = 1_u8;
    if out_components.len() > 1 {
        for comp in out_components {
            out_max_h = out_max_h.max(comp.h_samp);
            out_max_v = out_max_v.max(comp.v_samp);
        }
    }
    let out_mcu_cols = usize::from(out_width) / (usize::from(out_max_h) * 8);
    let out_mcu_rows = usize::from(out_height) / (usize::from(out_max_v) * 8);

    let dc_lum_enc = HuffmanEncodeTable::from_spec(&ANNEX_K_DC_LUM_BITS, &ANNEX_K_DC_LUM_VALS);
    let dc_chr_enc = HuffmanEncodeTable::from_spec(&ANNEX_K_DC_CHR_BITS, &ANNEX_K_DC_CHR_VALS);
    let ac_lum_enc = HuffmanEncodeTable::from_spec(&ANNEX_K_AC_LUM_BITS, &ANNEX_K_AC_LUM_VALS);
    let ac_chr_enc = HuffmanEncodeTable::from_spec(&ANNEX_K_AC_CHR_BITS, &ANNEX_K_AC_CHR_VALS);

    let mut writer = ScanBitWriter::new(estimated_capacity);
    let mut prev_dc = [0_i32; 4];

    for mcu_y in 0..out_mcu_rows {
        for mcu_x in 0..out_mcu_cols {
            for (comp_idx, &comp) in out_components.iter().enumerate() {
                let plane = planes.get(comp_idx).ok_or_else(|| ZeexError::Internal {
                    detail: String::from("missing component plane during lossless JPEG encode"),
                })?;
                let (dc_enc, ac_enc) = if comp_idx == 0 {
                    (&dc_lum_enc, &ac_lum_enc)
                } else {
                    (&dc_chr_enc, &ac_chr_enc)
                };
                let (eff_h, eff_v) = effective_sampling(out_components, comp);

                for sub_y in 0..usize::from(eff_v) {
                    for sub_x in 0..usize::from(eff_h) {
                        let out_col = mcu_x * usize::from(eff_h) + sub_x;
                        let out_row = mcu_y * usize::from(eff_v) + sub_y;
                        let (src_col, src_row) = map_output_block_to_source(
                            out_col,
                            out_row,
                            plane.width_blocks,
                            plane.height_blocks,
                            transform,
                        );
                        let natural_block = plane.load_natural_block(src_col, src_row)?;
                        let zigzag_block = transform_natural_dct_block(&natural_block, transform);
                        let prev =
                            prev_dc
                                .get_mut(comp_idx)
                                .ok_or_else(|| ZeexError::Internal {
                                    detail: String::from("DC encoder state out of bounds"),
                                })?;
                        if !encode_single_dct_block(
                            &mut writer,
                            &zigzag_block,
                            prev,
                            dc_enc,
                            ac_enc,
                        ) {
                            return Ok(None);
                        }
                    }
                }
            }
        }
    }

    Ok(Some(writer.finish()))
}

fn encode_transformed_jpeg(
    frame: &FrameHeader,
    quant_tables: &[Option<QuantTable>; 4],
    preserved_segments: &[PreservedSegment],
    planes: &[CompactBlockPlane],
    transform: ExifOrientation,
    estimated_capacity: usize,
    reported_path: &str,
) -> Result<Option<Vec<u8>>, ZeexError> {
    let swaps = transform.swaps_dimensions();
    let (out_width, out_height) = if swaps {
        (frame.height, frame.width)
    } else {
        (frame.width, frame.height)
    };

    let out_components: Vec<FrameComponent> = frame
        .components
        .iter()
        .map(|comp| FrameComponent {
            id: comp.id,
            h_samp: if swaps { comp.v_samp } else { comp.h_samp },
            v_samp: if swaps { comp.h_samp } else { comp.v_samp },
            quant_table_id: comp.quant_table_id,
        })
        .collect();

    let Some(entropy_bytes) = encode_transformed_scan(
        out_width,
        out_height,
        &out_components,
        planes,
        transform,
        estimated_capacity,
    )?
    else {
        return Ok(None);
    };

    let mut out = Vec::with_capacity(entropy_bytes.len().saturating_add(1024));
    out.extend_from_slice(&[MARKER_PREFIX, MARKER_SOI]);

    for segment in preserved_segments {
        if segment.marker == MARKER_APP1 && is_exif_app1_payload(&segment.payload) {
            let normalized = if parse_exif_orientation_from_app1(&segment.payload).is_some() {
                update_exif_app1_orientation(&segment.payload, ExifOrientation::Normal)
                    .unwrap_or_else(|| build_minimal_exif_app1_payload(ExifOrientation::Normal))
            } else {
                segment.payload.clone()
            };
            write_segment(&mut out, MARKER_APP1, &normalized)?;
        } else {
            write_segment(&mut out, segment.marker, &segment.payload)?;
        }
    }

    let mut used_qt = [false; 4];
    for comp in &out_components {
        if let Some(flag) = used_qt.get_mut(usize::from(comp.quant_table_id)) {
            *flag = true;
        }
    }
    let mut has_16bit_qt = false;
    for (qt_id, &is_used) in used_qt.iter().enumerate() {
        if !is_used {
            continue;
        }
        let qt = quant_tables
            .get(qt_id)
            .and_then(Option::as_ref)
            .ok_or_else(|| {
                jpeg_dct_error(reported_path, "JPEG component references missing DQT table")
            })?;
        let final_qt = if swaps { qt.transposed() } else { qt.clone() };
        if final_qt.is_16bit {
            has_16bit_qt = true;
        }
        write_dqt_segment(&mut out, u8::try_from(qt_id).unwrap_or(0), &final_qt)?;
    }

    let sof_marker = if has_16bit_qt || frame.sof_marker == MARKER_SOF1 {
        MARKER_SOF1
    } else {
        MARKER_SOF0
    };
    write_sof_segment(&mut out, sof_marker, out_width, out_height, &out_components)?;

    write_dht_segment(&mut out, 0x00, &ANNEX_K_DC_LUM_BITS, &ANNEX_K_DC_LUM_VALS)?;
    write_dht_segment(&mut out, 0x10, &ANNEX_K_AC_LUM_BITS, &ANNEX_K_AC_LUM_VALS)?;
    if out_components.len() > 1 {
        write_dht_segment(&mut out, 0x01, &ANNEX_K_DC_CHR_BITS, &ANNEX_K_DC_CHR_VALS)?;
        write_dht_segment(&mut out, 0x11, &ANNEX_K_AC_CHR_BITS, &ANNEX_K_AC_CHR_VALS)?;
    }

    write_sos_segment(&mut out, &out_components)?;
    out.extend_from_slice(&entropy_bytes);
    out.extend_from_slice(&[MARKER_PREFIX, MARKER_EOI]);

    Ok(Some(out))
}

fn write_segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) -> Result<(), ZeexError> {
    let seg_len =
        u16::try_from(payload.len().saturating_add(2)).map_err(|_| ZeexError::Internal {
            detail: String::from("JPEG segment payload exceeds 65533 bytes"),
        })?;
    out.push(MARKER_PREFIX);
    out.push(marker);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

fn write_dqt_segment(out: &mut Vec<u8>, table_id: u8, qt: &QuantTable) -> Result<(), ZeexError> {
    let mut payload = Vec::with_capacity(if qt.is_16bit { 129 } else { 65 });
    let header_byte = if qt.is_16bit {
        0x10 | (table_id & 0x0F)
    } else {
        table_id & 0x0F
    };
    payload.push(header_byte);
    if qt.is_16bit {
        for &val in &qt.values_zigzag {
            payload.extend_from_slice(&val.to_be_bytes());
        }
    } else {
        for &val in &qt.values_zigzag {
            payload.push(u8::try_from(val.min(255)).unwrap_or(255));
        }
    }
    write_segment(out, MARKER_DQT, &payload)
}

fn write_sof_segment(
    out: &mut Vec<u8>,
    sof_marker: u8,
    width: u16,
    height: u16,
    components: &[FrameComponent],
) -> Result<(), ZeexError> {
    let mut payload = Vec::with_capacity(6 + components.len() * 3);
    payload.push(8);
    payload.extend_from_slice(&height.to_be_bytes());
    payload.extend_from_slice(&width.to_be_bytes());
    payload.push(u8::try_from(components.len()).unwrap_or(0));
    for comp in components {
        payload.push(comp.id);
        payload.push((comp.h_samp << 4) | (comp.v_samp & 0x0F));
        payload.push(comp.quant_table_id);
    }
    write_segment(out, sof_marker, &payload)
}

fn write_dht_segment(
    out: &mut Vec<u8>,
    class_and_id: u8,
    counts: &[u8; 16],
    symbols: &[u8],
) -> Result<(), ZeexError> {
    let mut payload = Vec::with_capacity(1 + 16 + symbols.len());
    payload.push(class_and_id);
    payload.extend_from_slice(counts);
    payload.extend_from_slice(symbols);
    write_segment(out, MARKER_DHT, &payload)
}

fn write_sos_segment(out: &mut Vec<u8>, components: &[FrameComponent]) -> Result<(), ZeexError> {
    let mut payload = Vec::with_capacity(1 + components.len() * 2 + 3);
    payload.push(u8::try_from(components.len()).unwrap_or(0));
    for (idx, comp) in components.iter().enumerate() {
        payload.push(comp.id);
        let table_pair = if idx == 0 { 0x00 } else { 0x11 };
        payload.push(table_pair);
    }
    payload.push(0);
    payload.push(63);
    payload.push(0);
    write_segment(out, MARKER_SOS, &payload)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn unzigzag_to_natural(zigzag: &[i16; 64]) -> [i16; 64] {
        let mut natural = [0_i16; 64];
        for (zz_idx, &nat_idx) in ZIGZAG_TO_NATURAL.iter().enumerate() {
            if let Some(&val) = zigzag.get(zz_idx)
                && let Some(slot) = natural.get_mut(nat_idx)
            {
                *slot = val;
            }
        }
        natural
    }

    #[test]
    fn annex_k_huffman_tables_satisfy_kraft_bound_and_cover_baseline_alphabet() {
        let dc_tables = [
            (&ANNEX_K_DC_LUM_BITS, ANNEX_K_DC_LUM_VALS.as_slice()),
            (&ANNEX_K_DC_CHR_BITS, ANNEX_K_DC_CHR_VALS.as_slice()),
        ];
        for (counts, vals) in dc_tables {
            let mut kraft = 0_u32;
            for (idx, &count) in counts.iter().enumerate() {
                kraft += u32::from(count) << (15 - idx);
            }
            assert!(kraft < 65_536);
            let enc = HuffmanEncodeTable::from_spec(counts, vals);
            for cat in 0..=11_u8 {
                assert!(enc.lookup(cat).is_some());
            }
        }

        let ac_tables = [
            (&ANNEX_K_AC_LUM_BITS, ANNEX_K_AC_LUM_VALS.as_slice()),
            (&ANNEX_K_AC_CHR_BITS, ANNEX_K_AC_CHR_VALS.as_slice()),
        ];
        for (counts, vals) in ac_tables {
            let mut kraft = 0_u32;
            for (idx, &count) in counts.iter().enumerate() {
                kraft += u32::from(count) << (15 - idx);
            }
            assert!(kraft < 65_536);
            let unique: BTreeSet<u8> = vals.iter().copied().collect();
            assert_eq!(unique.len(), 162);
            let enc = HuffmanEncodeTable::from_spec(counts, vals);
            assert!(enc.lookup(0x00).is_some());
            assert!(enc.lookup(0xF0).is_some());
            for run in 0..=15_u8 {
                for size in 1..=10_u8 {
                    assert!(enc.lookup((run << 4) | size).is_some());
                }
            }
        }
    }

    #[test]
    fn dct_block_and_quant_table_rotations_are_exact_inverses() {
        let mut original = [0_i16; 64];
        for (idx, slot) in original.iter_mut().enumerate() {
            let signed = i16::try_from(idx).unwrap_or(0) * 13 - 400;
            *slot = signed;
        }

        let cw1 = unzigzag_to_natural(&transform_natural_dct_block(
            &original,
            ExifOrientation::Rotate90Cw,
        ));
        let back = unzigzag_to_natural(&transform_natural_dct_block(
            &cw1,
            ExifOrientation::Rotate270Cw,
        ));
        assert_eq!(back, original);

        let mut four_cw = original;
        for _ in 0..4 {
            four_cw = unzigzag_to_natural(&transform_natural_dct_block(
                &four_cw,
                ExifOrientation::Rotate90Cw,
            ));
        }
        assert_eq!(four_cw, original);

        let mut qt_vals = [0_u16; 64];
        for (idx, slot) in qt_vals.iter_mut().enumerate() {
            *slot = u16::try_from(idx + 1).unwrap_or(1);
        }
        let qt = QuantTable {
            is_16bit: false,
            values_zigzag: qt_vals,
        };
        assert_ne!(qt.transposed().values_zigzag, qt.values_zigzag);
        assert_eq!(qt.transposed().transposed().values_zigzag, qt.values_zigzag);
    }
}
