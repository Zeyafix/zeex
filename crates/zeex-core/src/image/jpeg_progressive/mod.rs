mod render;
mod scans;

use std::io::Read;

use crate::contracts::ZeexError;
use crate::image::jpeg_codec::JpegHeaderInfo;
use crate::image::jpeg_dct::{
    FrameHeader, HuffmanDecodeTable, JPEG_SOI_SIGNATURE, MARKER_APP14, MARKER_DAC, MARKER_DHT,
    MARKER_DQT, MARKER_DRI, MARKER_EOI, MARKER_PREFIX, MARKER_SOF0, MARKER_SOF1, MARKER_SOF2,
    MARKER_SOI, MARKER_SOS, QuantTable, ScanBitReader, ScanComponentSelector, is_standalone_marker,
    is_unsupported_sof_coding_marker, parse_dht_segment, parse_dqt_segment, parse_sof_segment,
    read_marker_at, read_segment_payload,
};
use crate::image::map_fs_error;

use render::{
    VerticalResampler, combine_planes_and_orient_rgba, compact_quant_table, determine_color_space,
    idct_block_to_strip, resample_row_horizontal,
};
use scans::{
    build_zz_to_compact, decode_component_ac_first_scan, decode_component_ac_refine_scan,
    decode_dc_scans,
};

const MAX_PROGRESSIVE_SCANS: usize = 512;

#[derive(Debug, Clone)]
pub(super) struct ProgressiveScan {
    pub(super) selectors: Vec<ScanComponentSelector>,
    pub(super) ss: u8,
    pub(super) se: u8,
    pub(super) ah: u8,
    pub(super) al: u8,
    pub(super) restart_interval: u16,
    pub(super) dc_tables: [Option<HuffmanDecodeTable>; 4],
    pub(super) ac_tables: [Option<HuffmanDecodeTable>; 4],
    pub(super) entropy_start: usize,
}

#[derive(Debug)]
pub(super) struct ParsedProgressiveJpeg {
    pub(super) frame: FrameHeader,
    pub(super) quant_tables: [Option<QuantTable>; 4],
    pub(super) adobe_transform: Option<u8>,
    pub(super) scans: Vec<ProgressiveScan>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ComponentGrid {
    pub(super) comp_w: usize,
    pub(super) comp_h: usize,
    pub(super) blocks_x: usize,
    pub(super) blocks_y: usize,
}

pub(super) fn prog_error(reported_path: &str, detail: impl Into<String>) -> ZeexError {
    ZeexError::InvalidImageData {
        path: reported_path.to_owned(),
        reason: detail.into(),
    }
}

fn prog_memory_error(reported_path: &str, required_bytes: u64, limit_bytes: u64) -> ZeexError {
    ZeexError::ImageMemoryLimitExceeded {
        path: reported_path.to_owned(),
        required_bytes,
        limit_bytes,
    }
}

fn desired_dct_order(width: u32, height: u32, pre_w: u32, pre_h: u32) -> usize {
    for k in [1_u32, 2, 4, 8] {
        let scaled_w = width.saturating_mul(k).div_ceil(8);
        let scaled_h = height.saturating_mul(k).div_ceil(8);
        if scaled_w >= pre_w && scaled_h >= pre_h {
            return usize::try_from(k).unwrap_or(8);
        }
    }
    8
}

fn estimate_working_bytes(
    header: &JpegHeaderInfo,
    pre_w: u32,
    pre_h: u32,
    k: usize,
    compressed_len: u64,
) -> u64 {
    let dc_bytes = header.total_blocks.saturating_mul(2);
    let coeff_bytes = if k <= 1 {
        0
    } else {
        let k_u64 = u64::try_from(k).unwrap_or(8);
        header
            .max_component_blocks
            .saturating_mul(k_u64.saturating_mul(k_u64))
            .saturating_mul(2)
    };
    let mask_bytes = if k <= 1 || k >= 8 {
        0
    } else {
        header.max_component_blocks.saturating_mul(8)
    };
    let planes_bytes = u64::from(pre_w)
        .saturating_mul(u64::from(pre_h))
        .saturating_mul(u64::from(header.component_count));
    compressed_len
        .saturating_add(dc_bytes)
        .saturating_add(coeff_bytes)
        .saturating_add(mask_bytes)
        .saturating_add(planes_bytes)
}

fn select_dct_order(
    header: &JpegHeaderInfo,
    pre_w: u32,
    pre_h: u32,
    compressed_len: u64,
    max_decode_bytes: usize,
    reported_path: &str,
) -> Result<usize, ZeexError> {
    let limit_u64 = u64::try_from(max_decode_bytes).unwrap_or(u64::MAX);
    let desired = desired_dct_order(header.width, header.height, pre_w, pre_h);
    for candidate in [8_usize, 4, 2, 1] {
        if candidate > desired {
            continue;
        }
        let est = estimate_working_bytes(header, pre_w, pre_h, candidate, compressed_len);
        if est <= limit_u64 {
            return Ok(candidate);
        }
    }
    let min_required = estimate_working_bytes(header, pre_w, pre_h, 1, compressed_len);
    Err(prog_memory_error(reported_path, min_required, limit_u64))
}

fn read_bounded_jpeg<R: Read>(
    source: R,
    max_bytes: usize,
    reported_path: &str,
) -> Result<Vec<u8>, ZeexError> {
    let limit_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    source
        .take(limit_u64.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| map_fs_error(reported_path, &error))?;
    let actual_u64 = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if actual_u64 > limit_u64 {
        return Err(prog_memory_error(reported_path, actual_u64, limit_u64));
    }
    Ok(bytes)
}

fn parse_progressive_sos_header(
    payload: &[u8],
    frame: &FrameHeader,
    reported_path: &str,
) -> Result<(Vec<ScanComponentSelector>, u8, u8, u8, u8), ZeexError> {
    let comp_count = usize::from(
        payload
            .first()
            .copied()
            .ok_or_else(|| prog_error(reported_path, "empty JPEG SOS header"))?,
    );
    if comp_count == 0
        || comp_count > frame.components.len()
        || payload.len() != 1 + comp_count * 2 + 3
    {
        return Err(prog_error(reported_path, "invalid JPEG SOS header length"));
    }

    let mut selectors = Vec::with_capacity(comp_count);
    for idx in 0..comp_count {
        let base = 1 + idx * 2;
        let entry = payload
            .get(base..base + 2)
            .ok_or_else(|| prog_error(reported_path, "truncated SOS component selector"))?;
        let [comp_id, table_ids]: [u8; 2] = entry
            .try_into()
            .map_err(|_| prog_error(reported_path, "invalid SOS component selector"))?;
        let dc_table_id = table_ids >> 4;
        let ac_table_id = table_ids & 0x0F;
        if dc_table_id >= 4 || ac_table_id >= 4 {
            return Err(prog_error(
                reported_path,
                "invalid SOS Huffman table selector",
            ));
        }
        let frame_comp_index = frame
            .components
            .iter()
            .position(|comp| comp.id == comp_id)
            .ok_or_else(|| prog_error(reported_path, "SOS references unknown frame component"))?;
        if selectors
            .iter()
            .any(|existing: &ScanComponentSelector| existing.frame_comp_index == frame_comp_index)
        {
            return Err(prog_error(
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
        .ok_or_else(|| prog_error(reported_path, "truncated SOS spectral selector"))?;
    let [ss, se, ah_al]: [u8; 3] = spectral
        .try_into()
        .map_err(|_| prog_error(reported_path, "invalid SOS spectral selector"))?;
    let ah = ah_al >> 4;
    let al = ah_al & 0x0F;
    if ss > se || se > 63 || ah > 13 || al > 13 {
        return Err(prog_error(
            reported_path,
            "invalid progressive JPEG spectral or approximation parameters",
        ));
    }
    if ss == 0 && se != 0 {
        return Err(prog_error(
            reported_path,
            "progressive JPEG DC scan cannot include AC coefficients",
        ));
    }
    if ss > 0 && selectors.len() != 1 {
        return Err(prog_error(
            reported_path,
            "progressive JPEG AC scan must contain exactly one component",
        ));
    }
    if ah > 0 && ah != al.saturating_add(1) {
        return Err(prog_error(
            reported_path,
            "invalid progressive JPEG successive approximation bit shift",
        ));
    }

    Ok((selectors, ss, se, ah, al))
}

fn skip_entropy_scan(bytes: &[u8], start: usize) -> usize {
    let mut pos = start;
    while pos < bytes.len() {
        let Some(&byte) = bytes.get(pos) else {
            break;
        };
        if byte != MARKER_PREFIX {
            pos += 1;
            continue;
        }
        let mut next_pos = pos + 1;
        while bytes.get(next_pos) == Some(&MARKER_PREFIX) {
            next_pos += 1;
        }
        let Some(&marker) = bytes.get(next_pos) else {
            return bytes.len();
        };
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) {
            pos = next_pos + 1;
            continue;
        }
        return pos;
    }
    bytes.len()
}

#[allow(clippy::too_many_arguments)]
fn build_progressive_scan(
    bytes: &[u8],
    payload: &[u8],
    frame: &FrameHeader,
    dc_tables: &[Option<HuffmanDecodeTable>; 4],
    ac_tables: &[Option<HuffmanDecodeTable>; 4],
    restart_interval: u16,
    entropy_start: usize,
    reported_path: &str,
) -> Result<(ProgressiveScan, usize), ZeexError> {
    let (selectors, ss, se, ah, al) = parse_progressive_sos_header(payload, frame, reported_path)?;
    let mut selected_dc: [Option<HuffmanDecodeTable>; 4] = [None, None, None, None];
    let mut selected_ac_huff: [Option<HuffmanDecodeTable>; 4] = [None, None, None, None];
    for sel in &selectors {
        if ss == 0 && ah == 0 {
            let id = usize::from(sel.dc_table_id);
            if let Some(table) = dc_tables.get(id).and_then(Option::as_ref)
                && let Some(slot) = selected_dc.get_mut(id)
            {
                *slot = Some(table.clone());
            }
        }
        if ss > 0 {
            let id = usize::from(sel.ac_table_id);
            if let Some(table) = ac_tables.get(id).and_then(Option::as_ref)
                && let Some(slot) = selected_ac_huff.get_mut(id)
            {
                *slot = Some(table.clone());
            }
        }
    }
    let entropy_end = skip_entropy_scan(bytes, entropy_start);
    let scan = ProgressiveScan {
        selectors,
        ss,
        se,
        ah,
        al,
        restart_interval,
        dc_tables: selected_dc,
        ac_tables: selected_ac_huff,
        entropy_start,
    };
    Ok((scan, entropy_end))
}

fn apply_dht_segment(
    payload: &[u8],
    dc_tables: &mut [Option<HuffmanDecodeTable>; 4],
    ac_tables: &mut [Option<HuffmanDecodeTable>; 4],
    reported_path: &str,
) -> Result<(), ZeexError> {
    for spec in parse_dht_segment(payload, reported_path)? {
        let table = HuffmanDecodeTable::from_dht(spec.counts, spec.symbols, reported_path)?;
        let target_tables = if spec.table_class == 0 {
            &mut *dc_tables
        } else {
            &mut *ac_tables
        };
        if let Some(slot) = target_tables.get_mut(spec.table_id) {
            *slot = Some(table);
        }
    }
    Ok(())
}

fn parse_adobe_transform(payload: &[u8]) -> Option<u8> {
    if payload.get(0..5) == Some(b"Adobe") {
        payload.get(11).copied()
    } else {
        None
    }
}

fn parse_progressive_structure(
    bytes: &[u8],
    reported_path: &str,
) -> Result<ParsedProgressiveJpeg, ZeexError> {
    if bytes.get(0..2) != Some(&JPEG_SOI_SIGNATURE) {
        return Err(prog_error(reported_path, "invalid JPEG SOI marker"));
    }

    let mut quant_tables: [Option<QuantTable>; 4] = [None, None, None, None];
    let mut dc_tables: [Option<HuffmanDecodeTable>; 4] = [None, None, None, None];
    let mut ac_tables: [Option<HuffmanDecodeTable>; 4] = [None, None, None, None];
    let mut restart_interval = 0_u16;
    let mut adobe_transform: Option<u8> = None;
    let mut frame_header: Option<FrameHeader> = None;
    let mut scans = Vec::new();

    let mut pos = 2_usize;
    while pos < bytes.len() {
        let Some(marker) = read_marker_at(bytes, &mut pos, reported_path)? else {
            break;
        };
        if marker == MARKER_EOI {
            break;
        }
        if is_standalone_marker(marker) {
            continue;
        }
        if marker == MARKER_SOI {
            return Err(prog_error(reported_path, "unexpected nested JPEG SOI"));
        }

        let payload = read_segment_payload(bytes, &mut pos, reported_path)?;
        match marker {
            MARKER_DQT => parse_dqt_segment(payload, &mut quant_tables, reported_path)?,
            MARKER_DHT => {
                apply_dht_segment(payload, &mut dc_tables, &mut ac_tables, reported_path)?;
            }
            MARKER_DRI => {
                let [hi, lo] = payload
                    .try_into()
                    .map_err(|_| prog_error(reported_path, "invalid JPEG DRI segment length"))?;
                restart_interval = u16::from_be_bytes([hi, lo]);
            }
            MARKER_APP14 => {
                if let Some(transform) = parse_adobe_transform(payload) {
                    adobe_transform = Some(transform);
                }
            }
            MARKER_SOF0 | MARKER_SOF1 | MARKER_SOF2 => {
                if frame_header.is_some() {
                    return Err(prog_error(reported_path, "duplicate JPEG SOF marker"));
                }
                frame_header = Some(parse_sof_segment(marker, payload, reported_path)?);
            }
            m if m == MARKER_DAC || is_unsupported_sof_coding_marker(m) => {
                return Err(prog_error(reported_path, "unsupported JPEG coding process"));
            }
            MARKER_SOS => {
                if scans.len() >= MAX_PROGRESSIVE_SCANS {
                    return Err(prog_error(
                        reported_path,
                        "progressive JPEG scan count exceeds safety limit",
                    ));
                }
                let frame = frame_header
                    .as_ref()
                    .ok_or_else(|| prog_error(reported_path, "JPEG SOS encountered before SOF"))?;
                let (scan, entropy_end) = build_progressive_scan(
                    bytes,
                    payload,
                    frame,
                    &dc_tables,
                    &ac_tables,
                    restart_interval,
                    pos,
                    reported_path,
                )?;
                scans.push(scan);
                pos = entropy_end;
            }
            _ => {}
        }
    }

    let frame = frame_header.ok_or_else(|| {
        prog_error(
            reported_path,
            "missing JPEG SOF header in progressive stream",
        )
    })?;
    if scans.is_empty() {
        return Err(prog_error(
            reported_path,
            "progressive JPEG contains no SOS scan data",
        ));
    }
    Ok(ParsedProgressiveJpeg {
        frame,
        quant_tables,
        adobe_transform,
        scans,
    })
}

fn component_grids(frame: &FrameHeader) -> Vec<ComponentGrid> {
    let (max_h, max_v) = frame.max_sampling();
    let max_horiz = usize::from(max_h);
    let max_vert = usize::from(max_v);
    let width = usize::from(frame.width);
    let height = usize::from(frame.height);

    frame
        .components
        .iter()
        .map(|comp| {
            let comp_w = width
                .saturating_mul(usize::from(comp.h_samp))
                .div_ceil(max_horiz);
            let comp_h = height
                .saturating_mul(usize::from(comp.v_samp))
                .div_ceil(max_vert);
            ComponentGrid {
                comp_w,
                comp_h,
                blocks_x: comp_w.div_ceil(8),
                blocks_y: comp_h.div_ceil(8),
            }
        })
        .collect()
}

fn decode_component_ac_scans(
    bytes: &[u8],
    parsed: &ParsedProgressiveJpeg,
    comp_idx: usize,
    total_blocks: usize,
    k: usize,
    coeffs: &mut [i16],
    reported_path: &str,
) -> Result<(), ZeexError> {
    let k_sq = k * k;
    let (zz_map, max_kept_zz) = build_zz_to_compact(k);
    let mut has_overlapping_refine = false;
    let mut active_se = max_kept_zz;
    for scan in &parsed.scans {
        if scan.ss > 0
            && scan
                .selectors
                .first()
                .is_some_and(|sel| sel.frame_comp_index == comp_idx)
            && scan.ss <= max_kept_zz
            && scan.ah > 0
        {
            has_overlapping_refine = true;
            active_se = active_se.max(scan.se);
        }
    }

    let mut nonzero_mask = if has_overlapping_refine && k < 8 {
        Some(vec![0_u64; total_blocks])
    } else {
        None
    };

    for scan in &parsed.scans {
        if scan.ss == 0 || scan.ss > active_se {
            continue;
        }
        if scan
            .selectors
            .first()
            .is_none_or(|sel| sel.frame_comp_index != comp_idx)
        {
            continue;
        }
        let scan_slice = bytes
            .get(scan.entropy_start..)
            .ok_or_else(|| prog_error(reported_path, "missing JPEG AC scan payload"))?;
        let mut reader = ScanBitReader::new(scan_slice);
        if scan.ah == 0 {
            decode_component_ac_first_scan(
                &mut reader,
                scan,
                total_blocks,
                k_sq,
                &zz_map,
                coeffs,
                nonzero_mask.as_deref_mut(),
                reported_path,
            )?;
        } else {
            decode_component_ac_refine_scan(
                &mut reader,
                scan,
                total_blocks,
                k_sq,
                &zz_map,
                coeffs,
                nonzero_mask.as_deref_mut(),
                reported_path,
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_single_component_plane(
    bytes: &[u8],
    parsed: &ParsedProgressiveJpeg,
    comp_idx: usize,
    grid: ComponentGrid,
    dc_plane: Vec<i16>,
    k: usize,
    pre_w: usize,
    pre_h: usize,
    reported_path: &str,
) -> Result<Vec<u8>, ZeexError> {
    let comp = parsed
        .frame
        .components
        .get(comp_idx)
        .ok_or_else(|| prog_error(reported_path, "JPEG component index out of bounds"))?;
    let qt = parsed
        .quant_tables
        .get(usize::from(comp.quant_table_id))
        .and_then(Option::as_ref)
        .ok_or_else(|| prog_error(reported_path, "missing JPEG quantization table"))?;

    let k_sq = k * k;
    let total_blocks = grid.blocks_x.saturating_mul(grid.blocks_y);
    let mut coeffs = if k == 1 {
        dc_plane
    } else {
        let mut buf = vec![0_i16; total_blocks.saturating_mul(k_sq)];
        for (block_idx, &dc_val) in dc_plane.iter().enumerate() {
            if let Some(slot) = buf.get_mut(block_idx * k_sq) {
                *slot = dc_val;
            }
        }
        drop(dc_plane);
        buf
    };

    if k > 1 {
        decode_component_ac_scans(
            bytes,
            parsed,
            comp_idx,
            total_blocks,
            k,
            &mut coeffs,
            reported_path,
        )?;
    }

    let qt_compact = compact_quant_table(qt, k);
    let scaled_w = grid.comp_w.saturating_mul(k).div_ceil(8).max(1);
    let scaled_h = grid.comp_h.saturating_mul(k).div_ceil(8).max(1);
    let mut strip = vec![0_u8; scaled_w.saturating_mul(k)];
    let mut hrow = vec![0_u8; pre_w];
    let mut resampler = VerticalResampler::new(scaled_h, pre_w, pre_h);

    for by in 0..grid.blocks_y {
        let block_row_base = by * grid.blocks_x;
        for bx in 0..grid.blocks_x {
            let off = (block_row_base + bx) * k_sq;
            if let Some(block_slice) = coeffs.get(off..off + k_sq) {
                idct_block_to_strip(block_slice, &qt_compact, k, bx, scaled_w, &mut strip);
            }
        }
        let strip_start_y = by * k;
        for local_y in 0..k {
            let sy = strip_start_y + local_y;
            if sy >= scaled_h {
                break;
            }
            let row_off = local_y * scaled_w;
            if let Some(src_row) = strip.get(row_off..row_off + scaled_w) {
                resample_row_horizontal(src_row, &mut hrow);
                resampler.push_row(sy, &hrow);
            }
        }
    }

    Ok(resampler.finish())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_progressive_jpeg_preview<R: Read>(
    source: R,
    reported_path: &str,
    header: &JpegHeaderInfo,
    pre_w: u32,
    pre_h: u32,
    target_w: u32,
    target_h: u32,
    max_decode_bytes: usize,
) -> Result<(u32, u32, Vec<u8>), ZeexError> {
    let _ = select_dct_order(header, pre_w, pre_h, 0, max_decode_bytes, reported_path)?;
    let bytes = read_bounded_jpeg(source, max_decode_bytes, reported_path)?;
    let compressed_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let k = select_dct_order(
        header,
        pre_w,
        pre_h,
        compressed_len,
        max_decode_bytes,
        reported_path,
    )?;

    let parsed = parse_progressive_structure(&bytes, reported_path)?;
    if u32::from(parsed.frame.width) != header.width
        || u32::from(parsed.frame.height) != header.height
    {
        return Err(prog_error(
            reported_path,
            "progressive JPEG frame dimensions changed during decode",
        ));
    }

    let grids = component_grids(&parsed.frame);
    let dc_planes = decode_dc_scans(&bytes, &parsed, &grids, reported_path)?;

    let pre_width = usize::try_from(pre_w).map_err(|_| ZeexError::Internal {
        detail: String::from("preview width exceeds addressable memory"),
    })?;
    let pre_height = usize::try_from(pre_h).map_err(|_| ZeexError::Internal {
        detail: String::from("preview height exceeds addressable memory"),
    })?;
    let target_width = usize::try_from(target_w).map_err(|_| ZeexError::Internal {
        detail: String::from("target preview width exceeds addressable memory"),
    })?;
    let target_height = usize::try_from(target_h).map_err(|_| ZeexError::Internal {
        detail: String::from("target preview height exceeds addressable memory"),
    })?;

    let color_space = determine_color_space(&parsed.frame, parsed.adobe_transform);
    let mut decoded_planes = Vec::with_capacity(grids.len());
    for (comp_idx, dc_plane) in dc_planes.into_iter().enumerate() {
        let grid = grids
            .get(comp_idx)
            .copied()
            .ok_or_else(|| prog_error(reported_path, "missing JPEG component grid"))?;
        let plane = decode_single_component_plane(
            &bytes,
            &parsed,
            comp_idx,
            grid,
            dc_plane,
            k,
            pre_width,
            pre_height,
            reported_path,
        )?;
        decoded_planes.push(plane);
    }
    drop(parsed);
    drop(bytes);

    let rgba = combine_planes_and_orient_rgba(
        &decoded_planes,
        color_space,
        pre_width,
        pre_height,
        target_width,
        target_height,
        header.orientation,
    )?;

    Ok((target_w, target_h, rgba))
}
