use std::io::{Read, Seek, SeekFrom};

use crate::image::thumbnail::{ElementaryVideoFrame, VideoElementaryCodec};

const MAX_RIFF_CHUNKS: usize = 256;
const MAX_RIFF_SEGMENTS: usize = 4;
const MAX_MOVI_SCAN_CHUNKS: usize = 512;
const MAX_IDX1_BYTES: usize = 512 * 1024;
const MAX_AVI_EXTRADATA_BYTES: usize = 64 * 1024;
pub(crate) const MAX_AVI_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MAX_AVI_DIMENSION: u32 = 16_384;
const AVIIF_KEYFRAME: u32 = 0x0000_0010;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AviVideoCodec {
    Mjpeg,
    RawRgb { bit_count: u16, top_down: bool },
    Elementary(VideoElementaryCodec),
}

#[derive(Debug, Clone)]
pub(crate) struct AviStreamHeader {
    pub(crate) stream_index: u8,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) codec: AviVideoCodec,
    pub(crate) extradata: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct FrameSpan {
    data_start: u64,
    size: usize,
}

#[derive(Debug, Default)]
struct AviContainerIndex {
    stream: Option<AviStreamHeader>,
    movi_ranges: Vec<(u64, u64)>,
    idx1_range: Option<(u64, u64)>,
}

#[derive(Debug)]
pub(crate) enum DemuxedAviVideo {
    Mjpeg {
        frame_bytes: Vec<u8>,
    },
    RawRgb {
        width: u32,
        height: u32,
        bit_count: u16,
        top_down: bool,
        frame_bytes: Vec<u8>,
    },
}

pub(crate) fn demux_avi_self_contained<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
) -> Option<DemuxedAviVideo> {
    let index = parse_avi_container(reader, file_len)?;
    let stream = index.stream.as_ref()?;
    match stream.codec {
        AviVideoCodec::Mjpeg => {
            let spans = select_candidate_spans(reader, file_len, &index, stream.stream_index, true);
            for span in spans {
                if let Some(frame_bytes) = read_frame_span(reader, span) {
                    return Some(DemuxedAviVideo::Mjpeg { frame_bytes });
                }
            }
            None
        }
        AviVideoCodec::RawRgb {
            bit_count,
            top_down,
        } => {
            let spans = select_candidate_spans(reader, file_len, &index, stream.stream_index, true);
            for span in spans {
                if let Some(frame_bytes) = read_frame_span(reader, span) {
                    return Some(DemuxedAviVideo::RawRgb {
                        width: stream.width,
                        height: stream.height,
                        bit_count,
                        top_down,
                        frame_bytes,
                    });
                }
            }
            None
        }
        AviVideoCodec::Elementary(_) => None,
    }
}

pub(crate) fn demux_avi_elementary<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
) -> Option<Vec<ElementaryVideoFrame>> {
    let index = parse_avi_container(reader, file_len)?;
    let stream = index.stream.as_ref()?;
    let AviVideoCodec::Elementary(codec) = stream.codec else {
        return None;
    };
    let spans = select_candidate_spans(reader, file_len, &index, stream.stream_index, false);
    if spans.is_empty() {
        return None;
    }

    let first_span = *spans.first()?;
    let first_bytes = read_frame_span(reader, first_span)?;
    let (config, first_payload) = prepare_elementary_config(codec, &stream.extradata, &first_bytes);

    let mut candidates = Vec::new();
    if let Some(&rep_span) = spans.get(1)
        && rep_span.data_start != first_span.data_start
        && let Some(rep_bytes) = read_frame_span(reader, rep_span)
    {
        let (_, rep_payload) = prepare_elementary_config(codec, &stream.extradata, &rep_bytes);
        if !rep_payload.is_empty() {
            candidates.push(ElementaryVideoFrame {
                codec,
                width: stream.width,
                height: stream.height,
                codec_config: config.clone(),
                frame_bytes: rep_payload,
            });
        }
    }
    if !first_payload.is_empty() {
        candidates.push(ElementaryVideoFrame {
            codec,
            width: stream.width,
            height: stream.height,
            codec_config: config,
            frame_bytes: first_payload,
        });
    }
    (!candidates.is_empty()).then_some(candidates)
}

fn parse_avi_container<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<AviContainerIndex> {
    if file_len < 12 {
        return None;
    }
    let mut index = AviContainerIndex::default();
    let mut riff_pos = 0_u64;
    let mut segments = 0_usize;

    while riff_pos.saturating_add(12) <= file_len && segments < MAX_RIFF_SEGMENTS {
        segments += 1;
        reader.seek(SeekFrom::Start(riff_pos)).ok()?;
        let mut header = [0_u8; 12];
        reader.read_exact(&mut header).ok()?;
        if &header[0..4] != b"RIFF" {
            break;
        }
        let riff_type = [header[8], header[9], header[10], header[11]];
        if segments == 1 && &riff_type != b"AVI " {
            return None;
        }
        if segments > 1 && &riff_type != b"AVIX" {
            break;
        }
        let riff_size = u64::from(u32::from_le_bytes([
            header[4], header[5], header[6], header[7],
        ]));
        let riff_end = riff_pos
            .saturating_add(8)
            .saturating_add(riff_size)
            .min(file_len);
        let next_riff = riff_pos
            .saturating_add(8)
            .saturating_add(riff_size.saturating_add(riff_size & 1));

        parse_riff_children(reader, riff_pos.saturating_add(12), riff_end, &mut index);
        index.stream.as_ref()?;
        if next_riff <= riff_pos {
            break;
        }
        riff_pos = next_riff;
    }

    index.stream.as_ref()?;
    Some(index)
}

fn parse_riff_children<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    index: &mut AviContainerIndex,
) {
    let mut pos = start;
    let mut steps = 0_usize;
    while pos.saturating_add(8) <= end && steps < MAX_RIFF_CHUNKS {
        steps += 1;
        if reader.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let mut chunk = [0_u8; 8];
        if reader.read_exact(&mut chunk).is_err() {
            break;
        }
        let id = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let data_start = pos.saturating_add(8);
        let data_end = data_start.saturating_add(size).min(end);
        let next_pos = data_start.saturating_add(size.saturating_add(size & 1));
        if &id == b"LIST" && size >= 4 {
            let mut list_type = [0_u8; 4];
            if reader.read_exact(&mut list_type).is_ok() {
                if &list_type == b"hdrl" && index.stream.is_none() {
                    index.stream = parse_hdrl(reader, data_start.saturating_add(4), data_end);
                } else if &list_type == b"movi" {
                    index.movi_ranges.push((data_start, data_end));
                }
            }
        } else if &id == b"idx1" && index.idx1_range.is_none() {
            index.idx1_range = Some((data_start, data_end));
        }
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }
}

fn parse_hdrl<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<AviStreamHeader> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut avih_dims: Option<(u32, u32)> = None;
    let mut stream_index: u8 = 0;

    while pos.saturating_add(8) <= end && steps < MAX_RIFF_CHUNKS {
        steps += 1;
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut chunk = [0_u8; 8];
        reader.read_exact(&mut chunk).ok()?;
        let id = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let data_start = pos.saturating_add(8);
        let data_end = data_start.saturating_add(size).min(end);
        let next_pos = data_start.saturating_add(size.saturating_add(size & 1));

        if &id == b"avih" && size >= 40 {
            let mut buf = [0_u8; 40];
            if reader.read_exact(&mut buf).is_ok() {
                let w = u32::from_le_bytes([buf[32], buf[33], buf[34], buf[35]]);
                let h = u32::from_le_bytes([buf[36], buf[37], buf[38], buf[39]]);
                if (1..=MAX_AVI_DIMENSION).contains(&w) && (1..=MAX_AVI_DIMENSION).contains(&h) {
                    avih_dims = Some((w, h));
                }
            }
        } else if &id == b"LIST" && size >= 4 {
            let mut list_type = [0_u8; 4];
            if reader.read_exact(&mut list_type).is_ok() && &list_type == b"strl" {
                let current_idx = stream_index;
                stream_index = stream_index.saturating_add(1);
                if current_idx < 100
                    && let Some(parsed) = parse_strl_video(
                        reader,
                        data_start.saturating_add(4),
                        data_end,
                        current_idx,
                        avih_dims,
                    )
                {
                    return Some(parsed);
                }
            }
        }
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }
    None
}

struct BitmapInfoHeader {
    width: u32,
    height: u32,
    bit_count: u16,
    top_down: bool,
    compression: [u8; 4],
    extradata: Vec<u8>,
}

fn parse_strl_video<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    stream_index: u8,
    avih_dims: Option<(u32, u32)>,
) -> Option<AviStreamHeader> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut is_video = false;
    let mut strh_handler = [0_u8; 4];
    let mut strf: Option<BitmapInfoHeader> = None;

    while pos.saturating_add(8) <= end && steps < MAX_RIFF_CHUNKS {
        steps += 1;
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut chunk = [0_u8; 8];
        reader.read_exact(&mut chunk).ok()?;
        let id = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let data_start = pos.saturating_add(8);
        let data_end = data_start.saturating_add(size).min(end);
        let next_pos = data_start.saturating_add(size.saturating_add(size & 1));

        if &id == b"strh" && size >= 8 {
            let mut buf = [0_u8; 8];
            if reader.read_exact(&mut buf).is_ok() {
                if &buf[0..4] != b"vids" {
                    return None;
                }
                is_video = true;
                strh_handler = [buf[4], buf[5], buf[6], buf[7]];
            }
        } else if &id == b"strf" && is_video && size >= 40 {
            strf = parse_bitmap_info_header(reader, data_start, data_end);
        }
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }

    if !is_video {
        return None;
    }
    let bih = strf?;
    let (width, height) = if (1..=MAX_AVI_DIMENSION).contains(&bih.width)
        && (1..=MAX_AVI_DIMENSION).contains(&bih.height)
    {
        (bih.width, bih.height)
    } else {
        avih_dims?
    };
    let codec = classify_avi_codec(bih.compression, strh_handler, bih.bit_count, bih.top_down)?;
    Some(AviStreamHeader {
        stream_index,
        width,
        height,
        codec,
        extradata: bih.extradata,
    })
}

fn parse_bitmap_info_header<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> Option<BitmapInfoHeader> {
    let available = end.checked_sub(start)?;
    if available < 40 {
        return None;
    }
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut bih = [0_u8; 40];
    reader.read_exact(&mut bih).ok()?;
    let bi_width = i32::from_le_bytes([bih[4], bih[5], bih[6], bih[7]]);
    let bi_height = i32::from_le_bytes([bih[8], bih[9], bih[10], bih[11]]);
    let bit_count = u16::from_le_bytes([bih[14], bih[15]]);
    let compression = [bih[16], bih[17], bih[18], bih[19]];
    let width = bi_width.unsigned_abs();
    let height = bi_height.unsigned_abs();
    let top_down = bi_height < 0;

    let extra_len = usize::try_from(available.saturating_sub(40))
        .ok()
        .unwrap_or(0)
        .min(MAX_AVI_EXTRADATA_BYTES);
    let mut extradata = vec![0_u8; extra_len];
    if extra_len > 0 && reader.read_exact(&mut extradata).is_err() {
        extradata.clear();
    }
    Some(BitmapInfoHeader {
        width,
        height,
        bit_count,
        top_down,
        compression,
        extradata,
    })
}

pub(crate) fn classify_avi_codec(
    compression: [u8; 4],
    handler: [u8; 4],
    bit_count: u16,
    top_down: bool,
) -> Option<AviVideoCodec> {
    let comp_upper = upper_fourcc(compression);
    let handler_upper = upper_fourcc(handler);
    if let Some(codec) = match_fourcc(comp_upper, bit_count, top_down) {
        return Some(codec);
    }
    if compression == [0, 0, 0, 0] || compression == *b"    " {
        if let Some(codec) = match_fourcc(handler_upper, bit_count, top_down) {
            return Some(codec);
        }
        if matches!(bit_count, 16 | 24 | 32) {
            return Some(AviVideoCodec::RawRgb {
                bit_count,
                top_down,
            });
        }
    }
    match_fourcc(handler_upper, bit_count, top_down)
}

fn upper_fourcc(fourcc: [u8; 4]) -> [u8; 4] {
    [
        fourcc[0].to_ascii_uppercase(),
        fourcc[1].to_ascii_uppercase(),
        fourcc[2].to_ascii_uppercase(),
        fourcc[3].to_ascii_uppercase(),
    ]
}

fn match_fourcc(fourcc: [u8; 4], bit_count: u16, top_down: bool) -> Option<AviVideoCodec> {
    match &fourcc {
        b"MJPG" | b"JPEG" | b"DMJP" | b"IJPG" | b"AVRN" | b"GPJM" | b"LJPG" => {
            Some(AviVideoCodec::Mjpeg)
        }
        b"DIB " | b"RGB " if matches!(bit_count, 16 | 24 | 32) => Some(AviVideoCodec::RawRgb {
            bit_count,
            top_down,
        }),
        b"XVID" | b"DIVX" | b"DX50" | b"FMP4" | b"MP4V" | b"3IV2" | b"RMP4" | b"UMP4" | b"SEDG"
        | b"BLZ0" | b"WV1F" | b"DM4V" | b"DXGM" => {
            Some(AviVideoCodec::Elementary(VideoElementaryCodec::Mpeg4))
        }
        b"H264" | b"AVC1" | b"X264" | b"VSSH" | b"DAVC" | b"H26L" => {
            Some(AviVideoCodec::Elementary(VideoElementaryCodec::Avc))
        }
        b"HEVC" | b"H265" | b"HVC1" | b"HEV1" => {
            Some(AviVideoCodec::Elementary(VideoElementaryCodec::Hevc))
        }
        b"H263" | b"S263" | b"M263" | b"U263" | b"I263" => {
            Some(AviVideoCodec::Elementary(VideoElementaryCodec::H263))
        }
        b"VP80" => Some(AviVideoCodec::Elementary(VideoElementaryCodec::Vp8)),
        b"VP90" => Some(AviVideoCodec::Elementary(VideoElementaryCodec::Vp9)),
        _ => None,
    }
}

fn stream_chunk_matches(chunk_id: [u8; 4], stream_index: u8) -> bool {
    let tens = b'0' + (stream_index / 10);
    let ones = b'0' + (stream_index % 10);
    if chunk_id[0] != tens || chunk_id[1] != ones {
        return false;
    }
    let kind = [
        chunk_id[2].to_ascii_lowercase(),
        chunk_id[3].to_ascii_lowercase(),
    ];
    &kind == b"dc" || &kind == b"db"
}

fn select_candidate_spans<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    index: &AviContainerIndex,
    stream_index: u8,
    prefer_representative_first: bool,
) -> Vec<FrameSpan> {
    let mut spans = Vec::new();
    if let (Some(idx1_range), Some(&(movi_data_start, _))) =
        (index.idx1_range, index.movi_ranges.first())
    {
        spans = spans_from_idx1(
            reader,
            file_len,
            idx1_range,
            movi_data_start,
            stream_index,
            prefer_representative_first,
        );
    }
    if spans.is_empty() {
        for &(movi_start, movi_end) in &index.movi_ranges {
            if let Some(span) = scan_movi_first_frame(
                reader,
                movi_start.saturating_add(4),
                movi_end,
                stream_index,
                0,
            ) {
                spans.push(span);
                break;
            }
        }
    }
    spans
}

fn spans_from_idx1<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    idx1_range: (u64, u64),
    movi_data_start: u64,
    stream_index: u8,
    prefer_representative_first: bool,
) -> Vec<FrameSpan> {
    let (start, end) = idx1_range;
    let raw_len = end.saturating_sub(start);
    let read_len = usize::try_from(raw_len)
        .ok()
        .unwrap_or(MAX_IDX1_BYTES)
        .min(MAX_IDX1_BYTES);
    let entry_count = read_len / 16;
    if entry_count == 0 {
        return Vec::new();
    }
    if reader.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = vec![0_u8; entry_count * 16];
    if reader.read_exact(&mut buf).is_err() {
        return Vec::new();
    }

    let mut keyframes: Vec<([u8; 4], u64, usize)> = Vec::new();
    let mut any_frames: Vec<([u8; 4], u64, usize)> = Vec::new();
    for entry in buf.as_chunks::<16>().0 {
        let chunk_id = [entry[0], entry[1], entry[2], entry[3]];
        if !stream_chunk_matches(chunk_id, stream_index) {
            continue;
        }
        let flags = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
        let offset = u64::from(u32::from_le_bytes([
            entry[8], entry[9], entry[10], entry[11],
        ]));
        let size = usize::try_from(u32::from_le_bytes([
            entry[12], entry[13], entry[14], entry[15],
        ]))
        .unwrap_or(0);
        if size == 0 || size > MAX_AVI_FRAME_BYTES {
            continue;
        }
        if any_frames.len() < 4 {
            any_frames.push((chunk_id, offset, size));
        }
        if (flags & AVIIF_KEYFRAME) != 0 {
            keyframes.push((chunk_id, offset, size));
        }
    }

    let chosen = if keyframes.is_empty() {
        any_frames
    } else {
        keyframes
    };
    let Some(&first_entry) = chosen.first() else {
        return Vec::new();
    };
    let rep_idx = if chosen.len() >= 5 {
        (chosen.len() / 10).clamp(1, chosen.len() - 1)
    } else {
        0
    };
    let rep_entry = chosen.get(rep_idx).copied();

    let first_span = resolve_idx1_span(reader, file_len, movi_data_start, first_entry);
    let rep_span = rep_entry
        .filter(|e| e.1 != first_entry.1)
        .and_then(|e| resolve_idx1_span(reader, file_len, movi_data_start, e));

    let mut out = Vec::new();
    if prefer_representative_first {
        if let Some(rep) = rep_span {
            out.push(rep);
        }
        if let Some(first) = first_span {
            out.push(first);
        }
    } else {
        if let Some(first) = first_span {
            out.push(first);
        }
        if let Some(rep) = rep_span {
            out.push(rep);
        }
    }
    out
}

fn resolve_idx1_span<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    movi_data_start: u64,
    entry: ([u8; 4], u64, usize),
) -> Option<FrameSpan> {
    let (expected_id, raw_offset, size) = entry;
    let size_u64 = u64::try_from(size).ok()?;
    for candidate_chunk_start in [movi_data_start.checked_add(raw_offset), Some(raw_offset)] {
        let Some(chunk_start) = candidate_chunk_start else {
            continue;
        };
        let data_start = chunk_start.checked_add(8)?;
        if data_start.checked_add(size_u64)? > file_len {
            continue;
        }
        if reader.seek(SeekFrom::Start(chunk_start)).is_err() {
            continue;
        }
        let mut head = [0_u8; 8];
        if reader.read_exact(&mut head).is_err() {
            continue;
        }
        if head[0..4] == expected_id {
            return Some(FrameSpan { data_start, size });
        }
    }
    None
}

fn scan_movi_first_frame<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    stream_index: u8,
    depth: u8,
) -> Option<FrameSpan> {
    if depth > 2 {
        return None;
    }
    let mut pos = start;
    let mut steps = 0_usize;
    while pos.saturating_add(8) <= end && steps < MAX_MOVI_SCAN_CHUNKS {
        steps += 1;
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut chunk = [0_u8; 8];
        reader.read_exact(&mut chunk).ok()?;
        let id = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let data_start = pos.checked_add(8)?;
        let data_end = data_start.saturating_add(size).min(end);
        let next_pos = data_start.saturating_add(size.saturating_add(size & 1));

        if &id == b"LIST" && size >= 4 {
            let mut list_type = [0_u8; 4];
            if reader.read_exact(&mut list_type).is_ok()
                && &list_type == b"rec "
                && let Some(found) = scan_movi_first_frame(
                    reader,
                    data_start.saturating_add(4),
                    data_end,
                    stream_index,
                    depth + 1,
                )
            {
                return Some(found);
            }
        } else if stream_chunk_matches(id, stream_index)
            && size > 0
            && let Ok(size_usize) = usize::try_from(size)
            && size_usize <= MAX_AVI_FRAME_BYTES
            && data_start.saturating_add(size) <= end
        {
            return Some(FrameSpan {
                data_start,
                size: size_usize,
            });
        }
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }
    None
}

fn read_frame_span<R: Read + Seek>(reader: &mut R, span: FrameSpan) -> Option<Vec<u8>> {
    if span.size == 0 || span.size > MAX_AVI_FRAME_BYTES {
        return None;
    }
    reader.seek(SeekFrom::Start(span.data_start)).ok()?;
    let mut buf = vec![0_u8; span.size];
    reader.read_exact(&mut buf).ok()?;
    Some(buf)
}

pub(crate) fn prepare_elementary_config(
    codec: VideoElementaryCodec,
    extradata: &[u8],
    frame_bytes: &[u8],
) -> (Vec<u8>, Vec<u8>) {
    match codec {
        VideoElementaryCodec::Mpeg4 => prepare_mpeg4_frame(extradata, frame_bytes),
        VideoElementaryCodec::Avc => prepare_avc_frame(extradata, frame_bytes),
        VideoElementaryCodec::Hevc => prepare_hevc_frame(extradata, frame_bytes),
        VideoElementaryCodec::H263 | VideoElementaryCodec::Vp8 | VideoElementaryCodec::Vp9 => {
            (extradata.to_vec(), frame_bytes.to_vec())
        }
    }
}

fn find_start_code_3(data: &[u8], start: usize, code_byte: u8) -> Option<usize> {
    if data.len() < start.saturating_add(4) {
        return None;
    }
    let last = data.len() - 4;
    for idx in start..=last {
        if data.get(idx..idx + 4) == Some(&[0x00, 0x00, 0x01, code_byte]) {
            return Some(idx);
        }
    }
    None
}

fn prepare_mpeg4_frame(extradata: &[u8], frame_bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    if let Some(vop_pos) = find_start_code_3(frame_bytes, 0, 0xB6) {
        let in_band_config = frame_bytes.get(..vop_pos).unwrap_or_default();
        let config = if in_band_config.is_empty() {
            extradata.to_vec()
        } else {
            in_band_config.to_vec()
        };
        let payload = frame_bytes.get(vop_pos..).unwrap_or(frame_bytes).to_vec();
        return (config, payload);
    }
    (extradata.to_vec(), frame_bytes.to_vec())
}

fn is_annexb(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1])
}

fn split_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut positions: Vec<(usize, usize)> = Vec::new();
    let mut i = 0_usize;
    while i + 3 <= data.len() {
        if data.get(i..i + 4) == Some(&[0, 0, 0, 1]) {
            positions.push((i, i + 4));
            i += 4;
        } else if data.get(i..i + 3) == Some(&[0, 0, 1]) {
            positions.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(positions.len());
    for (idx, &(_, nal_start)) in positions.iter().enumerate() {
        let nal_end = positions
            .get(idx + 1)
            .map_or(data.len(), |&(next_start, _)| next_start);
        if let Some(nal) = data.get(nal_start..nal_end)
            && !nal.is_empty()
        {
            nals.push(nal);
        }
    }
    nals
}

fn parse_avcc_extradata(extradata: &[u8]) -> Option<(Vec<u8>, usize)> {
    if extradata.len() < 7 || *extradata.first()? != 1 {
        return None;
    }
    let nal_len_size = usize::from((*extradata.get(4)? & 0x03) + 1);
    let sps_count = usize::from(*extradata.get(5)? & 0x1F);
    let mut offset = 6_usize;
    let mut config = Vec::new();
    for _ in 0..sps_count {
        let len = usize::from(u16::from_be_bytes(
            extradata.get(offset..offset + 2)?.try_into().ok()?,
        ));
        offset += 2;
        let sps = extradata.get(offset..offset + len)?;
        config.extend_from_slice(&[0, 0, 0, 1]);
        config.extend_from_slice(sps);
        offset += len;
    }
    let picture_param_count = usize::from(*extradata.get(offset)?);
    offset += 1;
    for _ in 0..picture_param_count {
        let len = usize::from(u16::from_be_bytes(
            extradata.get(offset..offset + 2)?.try_into().ok()?,
        ));
        offset += 2;
        let pps = extradata.get(offset..offset + len)?;
        config.extend_from_slice(&[0, 0, 0, 1]);
        config.extend_from_slice(pps);
        offset += len;
    }
    (!config.is_empty()).then_some((config, nal_len_size))
}

fn length_prefixed_to_annexb(data: &[u8], nal_len_size: usize) -> Option<Vec<u8>> {
    if !matches!(nal_len_size, 1 | 2 | 4) {
        return None;
    }
    let mut offset = 0_usize;
    let mut out = Vec::with_capacity(data.len().saturating_add(16));
    while offset.checked_add(nal_len_size)? <= data.len() {
        let len = match nal_len_size {
            1 => usize::from(*data.get(offset)?),
            2 => usize::from(u16::from_be_bytes(
                data.get(offset..offset + 2)?.try_into().ok()?,
            )),
            4 => usize::try_from(u32::from_be_bytes(
                data.get(offset..offset + 4)?.try_into().ok()?,
            ))
            .ok()?,
            _ => return None,
        };
        offset += nal_len_size;
        if len == 0 || offset.checked_add(len)? > data.len() {
            return None;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(data.get(offset..offset + len)?);
        offset += len;
    }
    (!out.is_empty()).then_some(out)
}

fn prepare_avc_frame(extradata: &[u8], frame_bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    if !is_annexb(frame_bytes)
        && let Some((config, nal_len_size)) = parse_avcc_extradata(extradata)
        && let Some(converted) = length_prefixed_to_annexb(frame_bytes, nal_len_size)
    {
        return (config, converted);
    }
    let mut config = Vec::new();
    let mut payload = Vec::new();
    if is_annexb(extradata) {
        for nal in split_annexb_nals(extradata) {
            if let Some(&first) = nal.first()
                && matches!(first & 0x1F, 7 | 8)
            {
                config.extend_from_slice(&[0, 0, 0, 1]);
                config.extend_from_slice(nal);
            }
        }
    }
    if is_annexb(frame_bytes) {
        for nal in split_annexb_nals(frame_bytes) {
            let nal_type = nal.first().map_or(0, |&b| b & 0x1F);
            if matches!(nal_type, 7 | 8) {
                if config.is_empty() || !is_annexb(extradata) {
                    config.extend_from_slice(&[0, 0, 0, 1]);
                    config.extend_from_slice(nal);
                }
            } else {
                payload.extend_from_slice(&[0, 0, 0, 1]);
                payload.extend_from_slice(nal);
            }
        }
    }
    if payload.is_empty() {
        payload.extend_from_slice(frame_bytes);
    }
    (config, payload)
}

fn prepare_hevc_frame(extradata: &[u8], frame_bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut config = Vec::new();
    let mut payload = Vec::new();
    if is_annexb(extradata) {
        config.extend_from_slice(extradata);
    }
    if is_annexb(frame_bytes) {
        for nal in split_annexb_nals(frame_bytes) {
            let nal_type = nal.first().map_or(0, |&b| (b >> 1) & 0x3F);
            if matches!(nal_type, 32..=34) {
                if !is_annexb(extradata) {
                    config.extend_from_slice(&[0, 0, 0, 1]);
                    config.extend_from_slice(nal);
                }
            } else {
                payload.extend_from_slice(&[0, 0, 0, 1]);
                payload.extend_from_slice(nal);
            }
        }
    }
    if payload.is_empty() {
        payload.extend_from_slice(frame_bytes);
    }
    (config, payload)
}
