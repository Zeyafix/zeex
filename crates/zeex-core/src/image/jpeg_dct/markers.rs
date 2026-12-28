use crate::contracts::ZeexError;
use crate::image::ExifOrientation;
use crate::image::exif::{
    build_minimal_exif_app1_payload, is_exif_app1_payload, update_exif_app1_orientation,
};

pub(crate) const MARKER_PREFIX: u8 = 0xFF;
pub(crate) const MARKER_SOI: u8 = 0xD8;
pub(crate) const MARKER_EOI: u8 = 0xD9;
pub(crate) const MARKER_SOS: u8 = 0xDA;
pub(in crate::image) const MARKER_DQT: u8 = 0xDB;
pub(in crate::image) const MARKER_DRI: u8 = 0xDD;
pub(in crate::image) const MARKER_DHT: u8 = 0xC4;
pub(crate) const MARKER_DAC: u8 = 0xCC;
pub(crate) const MARKER_SOF0: u8 = 0xC0;
pub(in crate::image) const MARKER_SOF1: u8 = 0xC1;
pub(crate) const MARKER_SOF2: u8 = 0xC2;
pub(super) const MARKER_APP0: u8 = 0xE0;
pub(crate) const MARKER_APP1: u8 = 0xE1;
pub(in crate::image) const MARKER_APP14: u8 = 0xEE;
pub(super) const MARKER_APP15: u8 = 0xEF;
pub(super) const MARKER_COM: u8 = 0xFE;
pub(super) const MARKER_RST0: u8 = 0xD0;
pub(super) const MARKER_RST7: u8 = 0xD7;
pub(super) const MARKER_TEM: u8 = 0x01;

pub(crate) const JPEG_SOI_SIGNATURE: [u8; 2] = [MARKER_PREFIX, MARKER_SOI];

#[must_use]
pub(super) const fn is_restart_marker(marker: u8) -> bool {
    marker >= MARKER_RST0 && marker <= MARKER_RST7
}

#[must_use]
pub(crate) const fn is_standalone_marker(marker: u8) -> bool {
    marker == MARKER_TEM || is_restart_marker(marker)
}

#[must_use]
pub(crate) const fn is_unsupported_sof_coding_marker(marker: u8) -> bool {
    matches!(marker, 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF)
}

pub(super) fn jpeg_dct_error(reported_path: &str, detail: impl Into<String>) -> ZeexError {
    ZeexError::InvalidImageData {
        path: reported_path.to_owned(),
        reason: detail.into(),
    }
}

#[derive(Debug, Clone)]
pub(in crate::image) struct QuantTable {
    pub(super) is_16bit: bool,
    pub(in crate::image) values_zigzag: [u16; 64],
}

#[derive(Debug, Clone)]
pub(in crate::image) struct ParsedDhtTable {
    pub(in crate::image) table_class: u8,
    pub(in crate::image) table_id: usize,
    pub(in crate::image) counts: [u8; 16],
    pub(in crate::image) symbols: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::image) struct FrameComponent {
    pub(in crate::image) id: u8,
    pub(in crate::image) h_samp: u8,
    pub(in crate::image) v_samp: u8,
    pub(in crate::image) quant_table_id: u8,
}

#[derive(Debug, Clone)]
pub(in crate::image) struct FrameHeader {
    pub(super) sof_marker: u8,
    pub(in crate::image) width: u16,
    pub(in crate::image) height: u16,
    pub(in crate::image) components: Vec<FrameComponent>,
}

impl FrameHeader {
    pub(in crate::image) fn max_sampling(&self) -> (u8, u8) {
        if self.components.len() == 1 {
            return (1, 1);
        }
        let mut max_h = 1_u8;
        let mut max_v = 1_u8;
        for comp in &self.components {
            max_h = max_h.max(comp.h_samp);
            max_v = max_v.max(comp.v_samp);
        }
        (max_h, max_v)
    }

    pub(super) fn is_mcu_aligned(&self) -> bool {
        let (max_h, max_v) = self.max_sampling();
        let mcu_w = u16::from(max_h) * 8;
        let mcu_h = u16::from(max_v) * 8;
        self.width.is_multiple_of(mcu_w) && self.height.is_multiple_of(mcu_h)
    }

    pub(super) fn mcu_grid(&self) -> (usize, usize) {
        let (max_h, max_v) = self.max_sampling();
        let mcu_cols = usize::from(self.width) / (usize::from(max_h) * 8);
        let mcu_rows = usize::from(self.height) / (usize::from(max_v) * 8);
        (mcu_cols, mcu_rows)
    }
}

pub(super) const fn effective_sampling(
    components: &[FrameComponent],
    comp: FrameComponent,
) -> (u8, u8) {
    if components.len() == 1 {
        (1, 1)
    } else {
        (comp.h_samp, comp.v_samp)
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::image) struct ScanComponentSelector {
    pub(in crate::image) frame_comp_index: usize,
    pub(in crate::image) dc_table_id: u8,
    pub(in crate::image) ac_table_id: u8,
}

#[derive(Debug, Clone)]
pub(super) struct PreservedSegment {
    pub(super) marker: u8,
    pub(super) payload: Vec<u8>,
}

pub(in crate::image) fn read_marker_at(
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

pub(in crate::image) fn read_segment_payload<'a>(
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

pub(super) fn write_segment(
    out: &mut Vec<u8>,
    marker: u8,
    payload: &[u8],
) -> Result<(), ZeexError> {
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

pub(in crate::image) fn parse_dqt_segment(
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

pub(in crate::image) fn parse_dht_segment(
    payload: &[u8],
    reported_path: &str,
) -> Result<Vec<ParsedDhtTable>, ZeexError> {
    let mut tables = Vec::new();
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

        tables.push(ParsedDhtTable {
            table_class,
            table_id,
            counts,
            symbols,
        });
    }
    Ok(tables)
}

pub(in crate::image) fn parse_sof_segment(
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

pub(super) fn parse_sos_selectors(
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

pub(crate) fn rewrite_jpeg_exif_orientation(
    jpeg_bytes: &[u8],
    new_orientation: ExifOrientation,
    reported_path: &str,
) -> Result<Vec<u8>, ZeexError> {
    if jpeg_bytes.get(0..2) != Some(&JPEG_SOI_SIGNATURE) {
        return Err(jpeg_dct_error(reported_path, "invalid JPEG SOI marker"));
    }

    let mut out = Vec::with_capacity(jpeg_bytes.len().saturating_add(64));
    out.extend_from_slice(&JPEG_SOI_SIGNATURE);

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

        if is_standalone_marker(marker) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::exif::parse_exif_orientation_from_app1;

    #[test]
    fn rejects_malformed_dqt_dht_sof_and_sos_segments() {
        let mut qts = [None, None, None, None];
        assert!(matches!(
            parse_dqt_segment(&[0x20], &mut qts, "bad.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));
        assert!(matches!(
            parse_dqt_segment(&[0x04], &mut qts, "bad.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));
        assert!(matches!(
            parse_dqt_segment(&[0x00, 1, 2, 3], &mut qts, "bad.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));

        assert!(matches!(
            parse_dht_segment(&[0x20], "bad.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));
        let mut overfull_dht = vec![0x00_u8];
        overfull_dht.extend_from_slice(&[20_u8; 16]);
        assert!(matches!(
            parse_dht_segment(&overfull_dht, "bad.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));

        assert!(matches!(
            parse_sof_segment(MARKER_SOF0, &[12, 0, 8, 0, 8, 1, 1, 0x11, 0], "bad.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));
        assert!(matches!(
            parse_sof_segment(
                MARKER_SOF0,
                &[8, 0, 8, 0, 8, 2, 1, 0x11, 0, 1, 0x11, 0],
                "bad.jpg"
            ),
            Err(ZeexError::InvalidImageData { .. })
        ));
        assert!(matches!(
            parse_sof_segment(MARKER_SOF0, &[8, 0, 8, 0, 8, 1, 1, 0x51, 0], "bad.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));

        let frame = FrameHeader {
            sof_marker: MARKER_SOF0,
            width: 16,
            height: 16,
            components: vec![FrameComponent {
                id: 1,
                h_samp: 1,
                v_samp: 1,
                quant_table_id: 0,
            }],
        };
        assert!(matches!(
            parse_sos_selectors(&[1, 1, 0x00, 1, 63, 0], &frame, "prog.jpg"),
            Ok(None)
        ));
        assert!(matches!(
            parse_sos_selectors(&[1, 9, 0x00, 0, 63, 0], &frame, "bad.jpg"),
            Err(ZeexError::InvalidImageData { .. })
        ));
    }

    #[test]
    fn rewrites_and_inserts_exif_orientation_after_app0_while_preserving_scan()
    -> Result<(), ZeexError> {
        let mut minimal_jpeg = Vec::new();
        minimal_jpeg.extend_from_slice(&JPEG_SOI_SIGNATURE);
        write_segment(
            &mut minimal_jpeg,
            MARKER_APP0,
            b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0",
        )?;
        write_segment(&mut minimal_jpeg, MARKER_SOS, &[1, 1, 0, 0, 63, 0])?;
        minimal_jpeg.extend_from_slice(&[0x12, 0x34, MARKER_PREFIX, MARKER_EOI]);

        let rewritten =
            rewrite_jpeg_exif_orientation(&minimal_jpeg, ExifOrientation::Rotate90Cw, "a.jpg")?;
        let mut pos = 2_usize;
        assert_eq!(
            read_marker_at(&rewritten, &mut pos, "a.jpg")?,
            Some(MARKER_APP0)
        );
        let _ = read_segment_payload(&rewritten, &mut pos, "a.jpg")?;
        assert_eq!(
            read_marker_at(&rewritten, &mut pos, "a.jpg")?,
            Some(MARKER_APP1)
        );
        let app1 = read_segment_payload(&rewritten, &mut pos, "a.jpg")?;
        assert_eq!(
            parse_exif_orientation_from_app1(app1),
            Some(ExifOrientation::Rotate90Cw)
        );
        assert_eq!(
            read_marker_at(&rewritten, &mut pos, "a.jpg")?,
            Some(MARKER_SOS)
        );

        let updated =
            rewrite_jpeg_exif_orientation(&rewritten, ExifOrientation::Rotate270Cw, "a.jpg")?;
        let mut pos2 = 2_usize;
        assert_eq!(
            read_marker_at(&updated, &mut pos2, "a.jpg")?,
            Some(MARKER_APP0)
        );
        let _ = read_segment_payload(&updated, &mut pos2, "a.jpg")?;
        assert_eq!(
            read_marker_at(&updated, &mut pos2, "a.jpg")?,
            Some(MARKER_APP1)
        );
        let app1_updated = read_segment_payload(&updated, &mut pos2, "a.jpg")?;
        assert_eq!(
            parse_exif_orientation_from_app1(app1_updated),
            Some(ExifOrientation::Rotate270Cw)
        );
        Ok(())
    }
}
