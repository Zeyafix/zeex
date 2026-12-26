use crate::contracts::ZeexError;

use super::bitstream::{HuffmanDecodeTable, ScanBitReader, extend_magnitude};
use super::markers::{FrameHeader, ScanComponentSelector, effective_sampling, jpeg_dct_error};
use super::transform::CompactBlockPlane;

pub(super) struct ScanDecodeTables<'a> {
    pub(super) dc_tables: &'a [Option<HuffmanDecodeTable>; 4],
    pub(super) ac_tables: &'a [Option<HuffmanDecodeTable>; 4],
    pub(super) restart_interval: u16,
}

pub(super) struct DecodedScan {
    pub(super) fits_budget: bool,
    pub(super) consumed_bytes: usize,
    pub(super) trailing_marker: u8,
}

pub(super) fn decode_baseline_scan_into_planes(
    scan_slice: &[u8],
    frame: &FrameHeader,
    selectors: &[ScanComponentSelector],
    tables: &ScanDecodeTables<'_>,
    planes: &mut [CompactBlockPlane],
    remaining_budget: &mut usize,
    reported_path: &str,
) -> Result<DecodedScan, ZeexError> {
    for sel in selectors {
        let dc_present = tables
            .dc_tables
            .get(usize::from(sel.dc_table_id))
            .is_some_and(Option::is_some);
        let ac_present = tables
            .ac_tables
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

    let fits = if let [single] = selectors {
        decode_non_interleaved_scan(
            &mut reader,
            *single,
            tables,
            planes,
            remaining_budget,
            reported_path,
        )?
    } else {
        decode_interleaved_scan(
            &mut reader,
            frame,
            selectors,
            tables,
            planes,
            remaining_budget,
            reported_path,
        )?
    };
    if !fits {
        return Ok(DecodedScan {
            fits_budget: false,
            consumed_bytes: 0,
            trailing_marker: 0,
        });
    }

    let trailing_marker = reader.finish_scan_marker(reported_path)?;
    Ok(DecodedScan {
        fits_budget: true,
        consumed_bytes: reader.position(),
        trailing_marker,
    })
}

fn decode_interleaved_scan(
    reader: &mut ScanBitReader<'_>,
    frame: &FrameHeader,
    selectors: &[ScanComponentSelector],
    tables: &ScanDecodeTables<'_>,
    planes: &mut [CompactBlockPlane],
    remaining_budget: &mut usize,
    reported_path: &str,
) -> Result<bool, ZeexError> {
    let (mcu_cols, mcu_rows) = frame.mcu_grid();
    let restart_every = usize::from(tables.restart_interval);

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
                let dc_table = tables
                    .dc_tables
                    .get(usize::from(sel.dc_table_id))
                    .and_then(Option::as_ref)
                    .ok_or_else(|| {
                        jpeg_dct_error(reported_path, "missing DC Huffman table during scan")
                    })?;
                let ac_table = tables
                    .ac_tables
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

fn decode_non_interleaved_scan(
    reader: &mut ScanBitReader<'_>,
    selector: ScanComponentSelector,
    tables: &ScanDecodeTables<'_>,
    planes: &mut [CompactBlockPlane],
    remaining_budget: &mut usize,
    reported_path: &str,
) -> Result<bool, ZeexError> {
    let dc_table = tables
        .dc_tables
        .get(usize::from(selector.dc_table_id))
        .and_then(Option::as_ref)
        .ok_or_else(|| jpeg_dct_error(reported_path, "missing DC Huffman table during scan"))?;
    let ac_table = tables
        .ac_tables
        .get(usize::from(selector.ac_table_id))
        .and_then(Option::as_ref)
        .ok_or_else(|| jpeg_dct_error(reported_path, "missing AC Huffman table during scan"))?;
    let plane = planes
        .get_mut(selector.frame_comp_index)
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("component block plane index out of bounds"),
        })?;

    let width_blocks = plane.width_blocks();
    let height_blocks = plane.height_blocks();
    let total_blocks = width_blocks * height_blocks;
    let restart_every = usize::from(tables.restart_interval);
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

#[inline]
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
