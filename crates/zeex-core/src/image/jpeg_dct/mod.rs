mod bitstream;
mod decoder;
mod encoder;
mod markers;
mod transform;

use crate::contracts::ZeexError;
use crate::image::ExifOrientation;

use decoder::{ScanDecodeTables, decode_baseline_scan_into_planes};
use encoder::encode_transformed_jpeg;
use markers::{
    MARKER_APP0, MARKER_APP15, MARKER_COM, PreservedSegment, effective_sampling, jpeg_dct_error,
    parse_sos_selectors,
};
use transform::CompactBlockPlane;

pub(in crate::image) use bitstream::{HuffmanDecodeTable, ScanBitReader, extend_magnitude};
pub(in crate::image) use markers::{
    FrameHeader, MARKER_APP14, MARKER_DHT, MARKER_DQT, MARKER_DRI, MARKER_SOF1, QuantTable,
    ScanComponentSelector, parse_dht_segment, parse_dqt_segment, parse_sof_segment, read_marker_at,
    read_segment_payload,
};
pub(in crate::image) use transform::ZIGZAG_TO_NATURAL;

pub(crate) use markers::{
    JPEG_SOI_SIGNATURE, MARKER_APP1, MARKER_DAC, MARKER_EOI, MARKER_PREFIX, MARKER_SOF0,
    MARKER_SOF2, MARKER_SOI, MARKER_SOS, is_standalone_marker, is_unsupported_sof_coding_marker,
    rewrite_jpeg_exif_orientation,
};

#[derive(Debug)]
pub(crate) enum DctTransformOutcome {
    Transformed {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
    FallbackToExif,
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
    const fn new(max_memory_bytes: usize) -> Self {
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
        let (mcu_cols, mcu_rows) = frame.mcu_grid();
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
            for spec in parse_dht_segment(payload, reported_path)? {
                let table = HuffmanDecodeTable::from_dht(spec.counts, spec.symbols, reported_path)?;
                if spec.table_class == 0 {
                    if let Some(slot) = state.dc_tables.get_mut(spec.table_id) {
                        *slot = Some(table);
                    }
                } else if let Some(slot) = state.ac_tables.get_mut(spec.table_id) {
                    *slot = Some(table);
                }
            }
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
        m if is_unsupported_sof_coding_marker(m) => {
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
    if !frame.is_mcu_aligned() {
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
    let tables = ScanDecodeTables {
        dc_tables: &state.dc_tables,
        ac_tables: &state.ac_tables,
        restart_interval: state.restart_interval,
    };
    let decoded = decode_baseline_scan_into_planes(
        scan_slice,
        &frame,
        &selectors,
        &tables,
        planes,
        &mut state.remaining_memory_budget,
        reported_path,
    )?;
    if !decoded.fits_budget {
        return Ok(MarkerStep::FallbackToExif);
    }
    for sel in &selectors {
        if let Some(flag) = state.decoded_components.get_mut(sel.frame_comp_index) {
            *flag = true;
        }
    }
    *pos = pos.saturating_add(decoded.consumed_bytes);
    state.pending_marker = Some(decoded.trailing_marker);
    Ok(MarkerStep::Continue)
}

pub(crate) fn try_lossless_dct_transform(
    jpeg_bytes: &[u8],
    transform: ExifOrientation,
    max_memory_bytes: usize,
    reported_path: &str,
) -> Result<DctTransformOutcome, ZeexError> {
    if jpeg_bytes.get(0..2) != Some(&JPEG_SOI_SIGNATURE) {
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
        if is_standalone_marker(marker) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use markers::write_segment;

    #[test]
    fn rejects_invalid_and_unsupported_markers_and_falls_back_on_sof2() -> Result<(), ZeexError> {
        assert!(matches!(
            try_lossless_dct_transform(b"not-jpeg", ExifOrientation::Rotate90Cw, 1024, "a.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));

        let nested_soi = [MARKER_PREFIX, MARKER_SOI, MARKER_PREFIX, MARKER_SOI];
        assert!(matches!(
            try_lossless_dct_transform(&nested_soi, ExifOrientation::Rotate90Cw, 1024, "a.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));

        let missing_eoi = [MARKER_PREFIX, MARKER_SOI];
        assert!(matches!(
            try_lossless_dct_transform(&missing_eoi, ExifOrientation::Rotate90Cw, 1024, "a.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));

        let mut dac_jpeg = JPEG_SOI_SIGNATURE.to_vec();
        write_segment(&mut dac_jpeg, MARKER_DAC, &[0x00, 0x01])?;
        dac_jpeg.extend_from_slice(&[MARKER_PREFIX, MARKER_EOI]);
        assert!(matches!(
            try_lossless_dct_transform(&dac_jpeg, ExifOrientation::Rotate90Cw, 1024, "dac.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));

        let mut lossless_sof3 = JPEG_SOI_SIGNATURE.to_vec();
        write_segment(&mut lossless_sof3, 0xC3, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0])?;
        lossless_sof3.extend_from_slice(&[MARKER_PREFIX, MARKER_EOI]);
        assert!(matches!(
            try_lossless_dct_transform(
                &lossless_sof3,
                ExifOrientation::Rotate90Cw,
                1024,
                "sof3.jpg"
            ),
            Err(ZeexError::InvalidImageData { .. })
        ));

        let mut progressive = JPEG_SOI_SIGNATURE.to_vec();
        write_segment(
            &mut progressive,
            MARKER_SOF2,
            &[8, 0, 8, 0, 8, 1, 1, 0x11, 0],
        )?;
        progressive.extend_from_slice(&[MARKER_PREFIX, MARKER_EOI]);
        assert!(matches!(
            try_lossless_dct_transform(
                &progressive,
                ExifOrientation::Rotate90Cw,
                1024,
                "prog.jpg"
            )?,
            DctTransformOutcome::FallbackToExif
        ));
        Ok(())
    }
}
