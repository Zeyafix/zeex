use crate::contracts::ZeexError;
use crate::image::ExifOrientation;
use crate::image::exif::{
    build_minimal_exif_app1_payload, is_exif_app1_payload, parse_exif_orientation_from_app1,
    update_exif_app1_orientation,
};

use super::bitstream::{HuffmanEncodeTable, ScanBitWriter, encode_magnitude};
use super::markers::{
    FrameComponent, FrameHeader, JPEG_SOI_SIGNATURE, MARKER_APP1, MARKER_DHT, MARKER_DQT,
    MARKER_EOI, MARKER_PREFIX, MARKER_SOF0, MARKER_SOF1, MARKER_SOS, PreservedSegment, QuantTable,
    effective_sampling, jpeg_dct_error, write_segment,
};
use super::transform::{
    CompactBlockPlane, map_output_block_to_source, transform_natural_dct_block,
    transpose_quant_table,
};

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

pub(super) fn encode_transformed_jpeg(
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
    out.extend_from_slice(&JPEG_SOI_SIGNATURE);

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
        let final_qt = if swaps {
            transpose_quant_table(qt)
        } else {
            qt.clone()
        };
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
                            plane.width_blocks(),
                            plane.height_blocks(),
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

#[inline]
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
}
