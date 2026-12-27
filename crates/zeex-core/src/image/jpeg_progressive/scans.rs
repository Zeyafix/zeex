use crate::contracts::ZeexError;
use crate::image::jpeg_dct::{
    FrameHeader, ScanBitReader, ScanComponentSelector, ZIGZAG_TO_NATURAL, extend_magnitude,
};

use super::{ComponentGrid, ParsedProgressiveJpeg, ProgressiveScan, prog_error};

pub(super) fn decode_dc_scans(
    bytes: &[u8],
    parsed: &ParsedProgressiveJpeg,
    grids: &[ComponentGrid],
    reported_path: &str,
) -> Result<Vec<Vec<i16>>, ZeexError> {
    let mut dc_planes: Vec<Vec<i16>> = grids
        .iter()
        .map(|g| vec![0_i16; g.blocks_x.saturating_mul(g.blocks_y)])
        .collect();
    let mut saw_dc = vec![false; grids.len()];

    let (max_h, max_v) = parsed.frame.max_sampling();
    let mcu_cols = usize::from(parsed.frame.width).div_ceil(usize::from(max_h) * 8);
    let mcu_rows = usize::from(parsed.frame.height).div_ceil(usize::from(max_v) * 8);

    for scan in &parsed.scans {
        if scan.ss != 0 {
            continue;
        }
        let scan_slice = bytes
            .get(scan.entropy_start..)
            .ok_or_else(|| prog_error(reported_path, "missing JPEG DC scan payload"))?;
        let mut reader = ScanBitReader::new(scan_slice);

        if scan.selectors.len() == 1 {
            let Some(&sel) = scan.selectors.first() else {
                continue;
            };
            let grid = grids
                .get(sel.frame_comp_index)
                .copied()
                .ok_or_else(|| prog_error(reported_path, "DC scan component out of bounds"))?;
            let plane = dc_planes
                .get_mut(sel.frame_comp_index)
                .ok_or_else(|| prog_error(reported_path, "DC plane out of bounds"))?;
            decode_non_interleaved_dc_scan(&mut reader, scan, sel, grid, plane, reported_path)?;
            if let Some(flag) = saw_dc.get_mut(sel.frame_comp_index) {
                *flag = true;
            }
        } else {
            decode_interleaved_dc_scan(
                &mut reader,
                scan,
                &parsed.frame,
                grids,
                mcu_cols,
                mcu_rows,
                &mut dc_planes,
                reported_path,
            )?;
            for sel in &scan.selectors {
                if let Some(flag) = saw_dc.get_mut(sel.frame_comp_index) {
                    *flag = true;
                }
            }
        }
    }

    if !saw_dc.into_iter().all(|flag| flag) {
        return Err(prog_error(
            reported_path,
            "progressive JPEG missing DC scan for one or more components",
        ));
    }

    Ok(dc_planes)
}

fn decode_non_interleaved_dc_scan(
    reader: &mut ScanBitReader<'_>,
    scan: &ProgressiveScan,
    sel: ScanComponentSelector,
    grid: ComponentGrid,
    plane: &mut [i16],
    reported_path: &str,
) -> Result<(), ZeexError> {
    let dc_table = if scan.ah == 0 {
        Some(
            scan.dc_tables
                .get(usize::from(sel.dc_table_id))
                .and_then(Option::as_ref)
                .ok_or_else(|| prog_error(reported_path, "missing DC Huffman table in scan"))?,
        )
    } else {
        None
    };

    let restart_every = usize::from(scan.restart_interval);
    let total_blocks = grid.blocks_x.saturating_mul(grid.blocks_y);
    let mut prev_dc = 0_i32;
    let mut restart_seq = 0_u8;

    for (block_idx, slot) in plane.iter_mut().enumerate() {
        if let Some(table) = dc_table {
            let dc_cat = reader.decode_huffman(table, reported_path)?;
            if dc_cat > 15 {
                return Err(prog_error(reported_path, "invalid JPEG DC category"));
            }
            let raw = reader.read_bits(dc_cat, reported_path)?;
            prev_dc += i32::from(extend_magnitude(raw, dc_cat)?);
            let shifted = prev_dc
                .checked_shl(u32::from(scan.al))
                .ok_or_else(|| prog_error(reported_path, "JPEG DC shift overflow"))?;
            *slot = i16::try_from(shifted)
                .map_err(|_| prog_error(reported_path, "JPEG DC coefficient out of i16 range"))?;
        } else {
            let bit = reader.read_bits(1, reported_path)?;
            if bit != 0 {
                let delta = 1_i16 << scan.al;
                *slot = slot.wrapping_add(delta);
            }
        }

        let decoded = block_idx + 1;
        if restart_every > 0 && decoded.is_multiple_of(restart_every) && decoded < total_blocks {
            reader.consume_restart_marker(restart_seq, reported_path)?;
            restart_seq = restart_seq.wrapping_add(1) & 7;
            prev_dc = 0;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_interleaved_dc_scan(
    reader: &mut ScanBitReader<'_>,
    scan: &ProgressiveScan,
    frame: &FrameHeader,
    grids: &[ComponentGrid],
    mcu_cols: usize,
    mcu_rows: usize,
    dc_planes: &mut [Vec<i16>],
    reported_path: &str,
) -> Result<(), ZeexError> {
    let restart_every = usize::from(scan.restart_interval);
    let total_mcus = mcu_cols.saturating_mul(mcu_rows);
    let mut prev_dc = [0_i32; 4];
    let mut mcus_decoded = 0_usize;
    let mut restart_seq = 0_u8;

    for mcu_y in 0..mcu_rows {
        for mcu_x in 0..mcu_cols {
            for sel in &scan.selectors {
                let comp = frame
                    .components
                    .get(sel.frame_comp_index)
                    .ok_or_else(|| prog_error(reported_path, "DC scan component out of bounds"))?;
                let grid = grids
                    .get(sel.frame_comp_index)
                    .copied()
                    .ok_or_else(|| prog_error(reported_path, "DC grid out of bounds"))?;
                let dc_table = if scan.ah == 0 {
                    Some(
                        scan.dc_tables
                            .get(usize::from(sel.dc_table_id))
                            .and_then(Option::as_ref)
                            .ok_or_else(|| {
                                prog_error(reported_path, "missing DC Huffman table in scan")
                            })?,
                    )
                } else {
                    None
                };

                let h_samp = usize::from(comp.h_samp);
                let v_samp = usize::from(comp.v_samp);
                for sub_y in 0..v_samp {
                    for sub_x in 0..h_samp {
                        let bx = mcu_x * h_samp + sub_x;
                        let by = mcu_y * v_samp + sub_y;
                        let target_idx = if bx < grid.blocks_x && by < grid.blocks_y {
                            Some(by * grid.blocks_x + bx)
                        } else {
                            None
                        };

                        if let Some(table) = dc_table {
                            let dc_cat = reader.decode_huffman(table, reported_path)?;
                            if dc_cat > 15 {
                                return Err(prog_error(reported_path, "invalid JPEG DC category"));
                            }
                            let raw = reader.read_bits(dc_cat, reported_path)?;
                            let acc = prev_dc
                                .get_mut(sel.frame_comp_index)
                                .ok_or_else(|| prog_error(reported_path, "DC predictor bounds"))?;
                            *acc += i32::from(extend_magnitude(raw, dc_cat)?);
                            let shifted = acc.checked_shl(u32::from(scan.al)).ok_or_else(|| {
                                prog_error(reported_path, "JPEG DC shift overflow")
                            })?;
                            let dc_val = i16::try_from(shifted).map_err(|_| {
                                prog_error(reported_path, "JPEG DC coefficient out of i16 range")
                            })?;
                            if let Some(idx) = target_idx
                                && let Some(plane) = dc_planes.get_mut(sel.frame_comp_index)
                                && let Some(slot) = plane.get_mut(idx)
                            {
                                *slot = dc_val;
                            }
                        } else {
                            let bit = reader.read_bits(1, reported_path)?;
                            if bit != 0
                                && let Some(idx) = target_idx
                                && let Some(plane) = dc_planes.get_mut(sel.frame_comp_index)
                                && let Some(slot) = plane.get_mut(idx)
                            {
                                let delta = 1_i16 << scan.al;
                                *slot = slot.wrapping_add(delta);
                            }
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

    Ok(())
}

pub(super) fn build_zz_to_compact(k: usize) -> ([u8; 64], u8) {
    let mut map = [255_u8; 64];
    let mut max_kept_zz = 0_u8;
    for (zz, &nat) in ZIGZAG_TO_NATURAL.iter().enumerate() {
        let row = nat / 8;
        let col = nat % 8;
        if row < k && col < k {
            let compact = row * k + col;
            if let (Some(slot), Ok(compact_u8), Ok(zz_u8)) =
                (map.get_mut(zz), u8::try_from(compact), u8::try_from(zz))
            {
                *slot = compact_u8;
                max_kept_zz = max_kept_zz.max(zz_u8);
            }
        }
    }
    (map, max_kept_zz)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn decode_component_ac_first_scan(
    reader: &mut ScanBitReader<'_>,
    scan: &ProgressiveScan,
    total_blocks: usize,
    k_sq: usize,
    zz_map: &[u8; 64],
    coeffs: &mut [i16],
    mut nonzero_mask: Option<&mut [u64]>,
    reported_path: &str,
) -> Result<(), ZeexError> {
    let Some(&sel) = scan.selectors.first() else {
        return Ok(());
    };
    let ac_table = scan
        .ac_tables
        .get(usize::from(sel.ac_table_id))
        .and_then(Option::as_ref)
        .ok_or_else(|| prog_error(reported_path, "missing AC Huffman table in scan"))?;

    let ss = usize::from(scan.ss);
    let se = usize::from(scan.se);
    let al = scan.al;
    let restart_every = usize::from(scan.restart_interval);
    let mut eobrun = 0_u32;
    let mut restart_seq = 0_u8;

    for block_idx in 0..total_blocks {
        if eobrun > 0 {
            eobrun -= 1;
        } else {
            let base = block_idx * k_sq;
            let mut zz = ss;
            while zz <= se {
                let rs = reader.decode_huffman(ac_table, reported_path)?;
                let run = usize::from(rs >> 4);
                let size = rs & 0x0F;
                if size == 0 {
                    if run == 15 {
                        zz += 16;
                    } else {
                        let extra =
                            reader.read_bits(u8::try_from(run).unwrap_or(0), reported_path)?;
                        eobrun = (1_u32 << run).saturating_add(extra).saturating_sub(1);
                        break;
                    }
                } else {
                    zz += run;
                    if zz > se {
                        return Err(prog_error(
                            reported_path,
                            "JPEG progressive AC run exceeded scan band",
                        ));
                    }
                    let raw = reader.read_bits(size, reported_path)?;
                    let val = extend_magnitude(raw, size)?.wrapping_shl(u32::from(al));
                    if val != 0 {
                        if let Some(masks) = nonzero_mask.as_deref_mut()
                            && let Some(mask_slot) = masks.get_mut(block_idx)
                        {
                            *mask_slot |= 1_u64 << zz;
                        }
                        if let Some(&compact) = zz_map.get(zz)
                            && compact != 255
                            && let Some(slot) = coeffs.get_mut(base + usize::from(compact))
                        {
                            *slot = val;
                        }
                    }
                    zz += 1;
                }
            }
        }

        let decoded = block_idx + 1;
        if restart_every > 0 && decoded.is_multiple_of(restart_every) && decoded < total_blocks {
            reader.consume_restart_marker(restart_seq, reported_path)?;
            restart_seq = restart_seq.wrapping_add(1) & 7;
            eobrun = 0;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn refine_nonzero_coeff(
    reader: &mut ScanBitReader<'_>,
    block_idx: usize,
    base: usize,
    zz: usize,
    p1: i16,
    zz_map: &[u8; 64],
    coeffs: &mut [i16],
    nonzero_mask: Option<&[u64]>,
    reported_path: &str,
) -> Result<bool, ZeexError> {
    let compact = zz_map.get(zz).copied().unwrap_or(255);
    let was_nonzero = if let Some(masks) = nonzero_mask {
        masks
            .get(block_idx)
            .is_some_and(|&bits| (bits & (1_u64 << zz)) != 0)
    } else if compact != 255 {
        coeffs
            .get(base + usize::from(compact))
            .is_some_and(|&v| v != 0)
    } else {
        false
    };
    if !was_nonzero {
        return Ok(false);
    }

    let bit = reader.read_bits(1, reported_path)?;
    if bit != 0
        && compact != 255
        && let Some(slot) = coeffs.get_mut(base + usize::from(compact))
    {
        let p1_u16 = u16::try_from(p1).unwrap_or(0);
        if (*slot).unsigned_abs() & p1_u16 == 0 {
            if *slot > 0 {
                *slot = slot.saturating_add(p1);
            } else if *slot < 0 {
                *slot = slot.saturating_sub(p1);
            }
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn decode_ac_refine_block(
    reader: &mut ScanBitReader<'_>,
    ac_table: &crate::image::jpeg_dct::HuffmanDecodeTable,
    block_idx: usize,
    base: usize,
    ss: usize,
    se: usize,
    p1: i16,
    zz_map: &[u8; 64],
    coeffs: &mut [i16],
    nonzero_mask: &mut Option<&mut [u64]>,
    eobrun: &mut u32,
    reported_path: &str,
) -> Result<(), ZeexError> {
    let m1 = -p1;
    let mut zz = ss;

    if *eobrun == 0 {
        while zz <= se {
            let rs = reader.decode_huffman(ac_table, reported_path)?;
            let mut run = usize::from(rs >> 4);
            let size = rs & 0x0F;
            let new_val = if size == 0 {
                if run == 15 {
                    None
                } else {
                    let extra = reader.read_bits(u8::try_from(run).unwrap_or(0), reported_path)?;
                    *eobrun = (1_u32 << run).saturating_add(extra);
                    break;
                }
            } else if size == 1 {
                let sign = reader.read_bits(1, reported_path)?;
                Some(if sign != 0 { p1 } else { m1 })
            } else {
                return Err(prog_error(
                    reported_path,
                    "invalid JPEG progressive AC refinement magnitude category",
                ));
            };

            loop {
                if zz > se {
                    return Err(prog_error(
                        reported_path,
                        "JPEG progressive AC refinement run exceeded scan band",
                    ));
                }
                if refine_nonzero_coeff(
                    reader,
                    block_idx,
                    base,
                    zz,
                    p1,
                    zz_map,
                    coeffs,
                    nonzero_mask.as_deref(),
                    reported_path,
                )? {
                    zz += 1;
                } else if run == 0 {
                    break;
                } else {
                    run -= 1;
                    zz += 1;
                }
            }

            if let Some(val) = new_val {
                if let Some(masks) = nonzero_mask.as_deref_mut()
                    && let Some(mask_slot) = masks.get_mut(block_idx)
                {
                    *mask_slot |= 1_u64 << zz;
                }
                if let Some(&compact) = zz_map.get(zz)
                    && compact != 255
                    && let Some(slot) = coeffs.get_mut(base + usize::from(compact))
                {
                    *slot = val;
                }
            }
            zz += 1;
        }
    }

    if *eobrun > 0 {
        while zz <= se {
            let _ = refine_nonzero_coeff(
                reader,
                block_idx,
                base,
                zz,
                p1,
                zz_map,
                coeffs,
                nonzero_mask.as_deref(),
                reported_path,
            )?;
            zz += 1;
        }
        *eobrun -= 1;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn decode_component_ac_refine_scan(
    reader: &mut ScanBitReader<'_>,
    scan: &ProgressiveScan,
    total_blocks: usize,
    k_sq: usize,
    zz_map: &[u8; 64],
    coeffs: &mut [i16],
    mut nonzero_mask: Option<&mut [u64]>,
    reported_path: &str,
) -> Result<(), ZeexError> {
    let Some(&sel) = scan.selectors.first() else {
        return Ok(());
    };
    let ac_table = scan
        .ac_tables
        .get(usize::from(sel.ac_table_id))
        .and_then(Option::as_ref)
        .ok_or_else(|| prog_error(reported_path, "missing AC Huffman table in refine scan"))?;

    let ss = usize::from(scan.ss);
    let se = usize::from(scan.se);
    let p1 = 1_i16 << scan.al;
    let restart_every = usize::from(scan.restart_interval);
    let mut eobrun = 0_u32;
    let mut restart_seq = 0_u8;

    for block_idx in 0..total_blocks {
        let base = block_idx * k_sq;
        decode_ac_refine_block(
            reader,
            ac_table,
            block_idx,
            base,
            ss,
            se,
            p1,
            zz_map,
            coeffs,
            &mut nonzero_mask,
            &mut eobrun,
            reported_path,
        )?;

        let decoded = block_idx + 1;
        if restart_every > 0 && decoded.is_multiple_of(restart_every) && decoded < total_blocks {
            reader.consume_restart_marker(restart_seq, reported_path)?;
            restart_seq = restart_seq.wrapping_add(1) & 7;
            eobrun = 0;
        }
    }

    Ok(())
}
