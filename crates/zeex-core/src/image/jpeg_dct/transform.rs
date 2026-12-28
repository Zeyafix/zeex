use crate::contracts::ZeexError;
use crate::image::ExifOrientation;
use crate::image::transform::map_oriented_to_source;

use super::markers::QuantTable;

pub(in crate::image) const ZIGZAG_TO_NATURAL: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Debug)]
pub(super) struct CompactBlockPlane {
    width_blocks: usize,
    height_blocks: usize,
    dc: Vec<i16>,
    ac_offsets: Vec<u32>,
    ac_lengths: Vec<u8>,
    ac_data: Vec<u8>,
}

impl CompactBlockPlane {
    pub(super) fn try_new(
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

    pub(super) const fn width_blocks(&self) -> usize {
        self.width_blocks
    }

    pub(super) const fn height_blocks(&self) -> usize {
        self.height_blocks
    }

    #[inline]
    pub(super) fn store_block(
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

    #[inline]
    pub(super) fn load_natural_block(&self, bx: usize, by: usize) -> Result<[i16; 64], ZeexError> {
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

pub(super) fn transpose_quant_table(qt: &QuantTable) -> QuantTable {
    let mut natural = [0_u16; 64];
    for (zz_idx, &nat_idx) in ZIGZAG_TO_NATURAL.iter().enumerate() {
        if let Some(&val) = qt.values_zigzag.get(zz_idx)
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
    QuantTable {
        is_16bit: qt.is_16bit,
        values_zigzag: out_zigzag,
    }
}

#[inline]
pub(super) fn transform_natural_dct_block(
    src: &[i16; 64],
    transform: ExifOrientation,
) -> [i16; 64] {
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

#[inline]
pub(super) const fn map_output_block_to_source(
    out_col: usize,
    out_row: usize,
    src_cols: usize,
    src_rows: usize,
    transform: ExifOrientation,
) -> (usize, usize) {
    map_oriented_to_source(out_col, out_row, src_cols, src_rows, transform)
}

#[cfg(test)]
mod tests {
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

        for involution in [
            ExifOrientation::Normal,
            ExifOrientation::FlipHorizontal,
            ExifOrientation::Rotate180,
            ExifOrientation::FlipVertical,
            ExifOrientation::Transpose,
            ExifOrientation::Transverse,
        ] {
            let once = unzigzag_to_natural(&transform_natural_dct_block(&original, involution));
            let twice = unzigzag_to_natural(&transform_natural_dct_block(&once, involution));
            assert_eq!(twice, original);
        }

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
        let transposed = transpose_quant_table(&qt);
        assert_ne!(transposed.values_zigzag, qt.values_zigzag);
        assert_eq!(
            transpose_quant_table(&transposed).values_zigzag,
            qt.values_zigzag
        );
    }

    #[test]
    fn compact_block_plane_roundtrips_small_and_wide_ac_and_enforces_memory_budget()
    -> Result<(), ZeexError> {
        let mut tiny_budget = 6_usize;
        assert!(CompactBlockPlane::try_new(1, 1, &mut tiny_budget).is_none());

        let mut budget = 64_usize;
        let Some(mut plane) = CompactBlockPlane::try_new(2, 1, &mut budget) else {
            return Err(ZeexError::Internal {
                detail: String::from("expected plane allocation within budget"),
            });
        };
        let mut block = [0_i16; 64];
        if let Some(slot) = block.get_mut(0) {
            *slot = -312;
        }
        if let Some(slot) = block.get_mut(3) {
            *slot = 42;
        }
        if let Some(slot) = block.get_mut(27) {
            *slot = -1024;
        }
        assert!(plane.store_block(1, 0, &block, &mut budget)?);
        let loaded = plane.load_natural_block(1, 0)?;
        assert_eq!(loaded, unzigzag_to_natural(&block));

        let mut exhausted = 1_usize;
        assert!(!plane.store_block(0, 0, &block, &mut exhausted)?);
        Ok(())
    }
}
