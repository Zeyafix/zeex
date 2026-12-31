use std::io::{Read, Seek, SeekFrom};

use crate::fs::{ImageDimensions, VideoDetails};

use super::isobmff_frag::{MvexInfo, TrackTiming, parse_fragmented_duration_ms, parse_mvex};

pub(super) const MAX_BOX_STEPS: usize = 512;
pub(super) const MAX_SMALL_PAYLOAD_BYTES: usize = 256 * 1024;
const MAX_ELST_ENTRIES: usize = 4_096;
const INDETERMINATE_U32_SIGNED: u32 = 0x7FFF_FFFF;
const INDETERMINATE_U64_SIGNED: u64 = 0x7FFF_FFFF_FFFF_FFFF;

#[derive(Debug, Clone, Copy)]
pub(super) struct BoxHeader {
    pub(super) fourcc: [u8; 4],
    pub(super) payload_start: u64,
    pub(super) box_end: u64,
}

pub(super) fn read_box_header<R: Read + Seek>(
    reader: &mut R,
    pos: u64,
    parent_end: u64,
) -> Option<BoxHeader> {
    if pos.checked_add(8)? > parent_end {
        return None;
    }
    reader.seek(SeekFrom::Start(pos)).ok()?;
    let mut header = [0_u8; 8];
    reader.read_exact(&mut header).ok()?;
    let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let fourcc = [header[4], header[5], header[6], header[7]];
    let (payload_start, box_end) = match size32 {
        0 => (pos.checked_add(8)?, parent_end),
        1 => {
            if pos.checked_add(16)? > parent_end {
                return None;
            }
            let mut ext = [0_u8; 8];
            reader.read_exact(&mut ext).ok()?;
            let size64 = u64::from_be_bytes(ext);
            if size64 < 16 {
                return None;
            }
            (
                pos.checked_add(16)?,
                pos.checked_add(size64)?.min(parent_end),
            )
        }
        n if n >= 8 => (
            pos.checked_add(8)?,
            pos.checked_add(u64::from(n))?.min(parent_end),
        ),
        _ => return None,
    };
    if box_end < payload_start {
        return None;
    }
    Some(BoxHeader {
        fourcc,
        payload_start,
        box_end,
    })
}

fn is_valid_isobmff_top_box(fourcc: [u8; 4]) -> bool {
    matches!(
        &fourcc,
        b"ftyp"
            | b"moov"
            | b"mdat"
            | b"free"
            | b"skip"
            | b"wide"
            | b"pnot"
            | b"pdin"
            | b"meta"
            | b"uuid"
            | b"styp"
            | b"moof"
            | b"sidx"
            | b"mfra"
            | b"junk"
    )
}

pub(super) fn read_bounded_payload<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    max_len: usize,
) -> Option<Vec<u8>> {
    let len = usize::try_from(end.checked_sub(start)?).ok()?;
    if len > max_len {
        return None;
    }
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0_u8; len];
    reader.read_exact(&mut buf).ok()?;
    Some(buf)
}

pub(super) fn sanitize_duration_u32(raw: u32) -> Option<u64> {
    if raw == 0 || raw == u32::MAX || raw == INDETERMINATE_U32_SIGNED {
        None
    } else {
        Some(u64::from(raw))
    }
}

pub(super) fn sanitize_duration_u64(raw: u64) -> Option<u64> {
    if raw == 0 || raw == u64::MAX || raw == INDETERMINATE_U64_SIGNED {
        None
    } else {
        Some(raw)
    }
}

pub(super) fn ticks_to_ms(ticks: u64, timescale: u32) -> Option<u64> {
    if ticks == 0 || timescale == 0 {
        return None;
    }
    let ms = u128::from(ticks)
        .saturating_mul(1_000)
        .saturating_add(u128::from(timescale) / 2)
        / u128::from(timescale);
    u64::try_from(ms.max(1)).ok()
}

pub(super) fn parse_isobmff<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<VideoDetails> {
    let mut pos = 0_u64;
    let mut steps = 0_usize;
    while pos < file_len && steps < MAX_BOX_STEPS {
        steps += 1;
        let header = read_box_header(reader, pos, file_len)?;
        if steps == 1 && !is_valid_isobmff_top_box(header.fourcc) {
            return None;
        }
        if &header.fourcc == b"moov" {
            return parse_moov_and_fragments(reader, header, file_len);
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }
    None
}

struct MvhdInfo {
    timescale: u32,
    duration_ticks: Option<u64>,
}

struct TkhdInfo {
    track_id: u32,
    enabled: bool,
    duration_ticks: Option<u64>,
    width: u32,
    height: u32,
    swapped: bool,
}

#[derive(Debug, Clone, Copy)]
struct ElstEntry {
    segment_duration: u64,
    indeterminate: bool,
    media_time: i64,
    rate_fixed: i32,
}

#[derive(Debug, Clone, Copy)]
struct SttsInfo {
    sample_count: u64,
    total_duration_ticks: Option<u64>,
}

struct MdiaInfo {
    handler: Option<[u8; 4]>,
    timescale: u32,
    duration_ticks: Option<u64>,
    stsd_dimensions: Option<(u32, u32)>,
    stts: Option<SttsInfo>,
}

struct ParsedTrack {
    track_id: u32,
    enabled: bool,
    handler: [u8; 4],
    dimensions: Option<ImageDimensions>,
    tkhd_duration_ticks: Option<u64>,
    mdhd_timescale: u32,
    mdhd_duration_ticks: Option<u64>,
    stts: Option<SttsInfo>,
    elst: Option<Vec<ElstEntry>>,
}

impl ParsedTrack {
    fn is_video(&self) -> bool {
        &self.handler == b"vide"
    }

    fn is_playable(&self) -> bool {
        &self.handler == b"vide" || &self.handler == b"soun"
    }

    fn is_single_frame_still(&self) -> bool {
        self.stts.is_some_and(|stts| stts.sample_count == 1)
    }

    fn media_duration_ticks(&self) -> Option<u64> {
        self.mdhd_duration_ticks
            .or_else(|| self.stts.and_then(|stts| stts.total_duration_ticks))
    }

    fn elst_duration_ms(&self, movie_timescale: u32) -> Option<u64> {
        let entries = self.elst.as_deref()?;
        compute_elst_duration_ms(
            entries,
            movie_timescale,
            self.mdhd_timescale,
            self.media_duration_ticks(),
        )
    }

    fn effective_duration_ms(&self, movie_timescale: u32) -> Option<u64> {
        if let Some(elst_ms) = self.elst_duration_ms(movie_timescale) {
            return Some(elst_ms);
        }
        let media_ms = self
            .media_duration_ticks()
            .and_then(|ticks| ticks_to_ms(ticks, self.mdhd_timescale));
        let tkhd_ms = self
            .tkhd_duration_ticks
            .and_then(|ticks| ticks_to_ms(ticks, movie_timescale));
        media_ms.or(tkhd_ms)
    }
}

fn parse_moov_and_fragments<R: Read + Seek>(
    reader: &mut R,
    moov_header: BoxHeader,
    file_len: u64,
) -> Option<VideoDetails> {
    let mut pos = moov_header.payload_start;
    let end = moov_header.box_end;
    let mut steps = 0_usize;
    let mut mvhd: Option<MvhdInfo> = None;
    let mut tracks: Vec<ParsedTrack> = Vec::new();
    let mut mvex = MvexInfo::default();

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        match &header.fourcc {
            b"mvhd" if mvhd.is_none() => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) {
                    mvhd = parse_mvhd(&payload);
                }
            }
            b"trak" => {
                if let Some(track) = parse_trak(reader, header.payload_start, header.box_end) {
                    tracks.push(track);
                }
            }
            b"mvex" if !mvex.has_mvex => {
                mvex = parse_mvex(reader, header.payload_start, header.box_end);
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    let movie_timescale = mvhd.as_ref().map_or(0, |info| info.timescale);
    let mvhd_duration_ms = mvhd.as_ref().and_then(|info| {
        info.duration_ticks
            .and_then(|d| ticks_to_ms(d, info.timescale))
    });
    let video_dims =
        select_primary_video_track(&tracks, movie_timescale).and_then(|track| track.dimensions);
    let moov_duration_ms = resolve_moov_duration_ms(&tracks, movie_timescale, mvhd_duration_ms);

    let fragment_header_ms = mvex
        .mehd_duration_ticks
        .and_then(|ticks| ticks_to_ms(ticks, movie_timescale));

    let duration_ms = if let Some(mehd_ms) = fragment_header_ms {
        Some(mehd_ms)
    } else if mvex.has_mvex || moov_duration_ms.is_none() {
        let track_timings = build_track_timings(&tracks);
        let frag_ms = parse_fragmented_duration_ms(
            reader,
            file_len,
            moov_header.box_end,
            &track_timings,
            &mvex.trex_default_durations,
        );
        match (frag_ms, moov_duration_ms) {
            (Some(f), Some(m)) => Some(f.max(m)),
            (Some(f), None) => Some(f),
            (None, m) => m,
        }
    } else {
        moov_duration_ms
    };

    if video_dims.is_none() && duration_ms.is_none() {
        return None;
    }
    Some(VideoDetails {
        dimensions: video_dims,
        duration_ms,
    })
}

fn select_primary_video_track(
    tracks: &[ParsedTrack],
    movie_timescale: u32,
) -> Option<&ParsedTrack> {
    tracks.iter().filter(|t| t.is_video()).max_by_key(|track| {
        (
            track.enabled,
            !track.is_single_frame_still(),
            track.dimensions.is_some(),
            track.effective_duration_ms(movie_timescale).unwrap_or(0),
        )
    })
}

fn resolve_moov_duration_ms(
    tracks: &[ParsedTrack],
    movie_timescale: u32,
    mvhd_duration_ms: Option<u64>,
) -> Option<u64> {
    let any_enabled_playable = tracks.iter().any(|t| t.is_playable() && t.enabled);
    let any_multi_frame_video = tracks.iter().any(|t| {
        t.is_video() && (!any_enabled_playable || t.enabled) && !t.is_single_frame_still()
    });

    let mut max_playable_ms: Option<u64> = None;
    for track in tracks {
        if !track.is_playable() {
            continue;
        }
        if any_enabled_playable && !track.enabled {
            continue;
        }
        if any_multi_frame_video && track.is_video() && track.is_single_frame_still() {
            continue;
        }
        if let Some(dur_ms) = track.effective_duration_ms(movie_timescale) {
            max_playable_ms = Some(max_playable_ms.map_or(dur_ms, |prev| prev.max(dur_ms)));
        }
    }

    max_playable_ms.or(mvhd_duration_ms)
}

fn build_track_timings(tracks: &[ParsedTrack]) -> Vec<TrackTiming> {
    let any_enabled_playable = tracks.iter().any(|t| t.is_playable() && t.enabled);
    tracks
        .iter()
        .filter(|t| t.mdhd_timescale > 0)
        .map(|t| TrackTiming {
            track_id: t.track_id,
            timescale: t.mdhd_timescale,
            base_media_ticks: t.media_duration_ticks().unwrap_or(0),
            playable: t.is_playable() && (!any_enabled_playable || t.enabled),
        })
        .collect()
}

fn compute_elst_duration_ms(
    entries: &[ElstEntry],
    movie_timescale: u32,
    mdhd_timescale: u32,
    media_duration_ticks: Option<u64>,
) -> Option<u64> {
    if entries.is_empty() || movie_timescale == 0 {
        return None;
    }
    let mut total_movie_ticks = 0_u128;
    let mut extra_ns = 0_u128;
    let mut has_media_entry = false;

    for entry in entries {
        if entry.indeterminate {
            return None;
        }
        if entry.media_time >= 0 {
            has_media_entry = true;
        }
        if entry.segment_duration > 0 {
            total_movie_ticks =
                total_movie_ticks.checked_add(u128::from(entry.segment_duration))?;
        } else if entry.media_time >= 0 {
            let total_media = media_duration_ticks?;
            if mdhd_timescale == 0 || entry.rate_fixed <= 0 {
                return None;
            }
            let start_tick = u64::try_from(entry.media_time).ok()?;
            let rem_media = total_media.saturating_sub(start_tick);
            if rem_media == 0 {
                return None;
            }
            let rate = u128::from(u32::try_from(entry.rate_fixed).ok()?);
            let denom = u128::from(mdhd_timescale).checked_mul(rate)?;
            let numer = u128::from(rem_media)
                .checked_mul(1_000_000_000)?
                .checked_mul(65_536)?;
            let seg_ns = numer.checked_add(denom / 2)? / denom;
            extra_ns = extra_ns.checked_add(seg_ns)?;
        }
    }

    if !has_media_entry || (total_movie_ticks == 0 && extra_ns == 0) {
        return None;
    }

    let ts = u128::from(movie_timescale);
    let movie_ns = total_movie_ticks
        .checked_mul(1_000_000_000)?
        .checked_add(ts / 2)?
        / ts;
    let total_ns = movie_ns.checked_add(extra_ns)?;
    let ms = total_ns.checked_add(500_000)? / 1_000_000;
    u64::try_from(ms.max(1)).ok()
}

fn parse_mvhd(payload: &[u8]) -> Option<MvhdInfo> {
    let version = *payload.first()?;
    let (timescale, duration_ticks) = match version {
        0 => {
            let ts = u32::from_be_bytes(payload.get(12..16)?.try_into().ok()?);
            let dur = u32::from_be_bytes(payload.get(16..20)?.try_into().ok()?);
            (ts, sanitize_duration_u32(dur))
        }
        1 => {
            let ts = u32::from_be_bytes(payload.get(20..24)?.try_into().ok()?);
            let dur = u64::from_be_bytes(payload.get(24..32)?.try_into().ok()?);
            (ts, sanitize_duration_u64(dur))
        }
        _ => return None,
    };
    if timescale == 0 {
        return None;
    }
    Some(MvhdInfo {
        timescale,
        duration_ticks,
    })
}

fn parse_tkhd(payload: &[u8]) -> Option<TkhdInfo> {
    let version = *payload.first()?;
    let flags = u32::from_be_bytes([0, *payload.get(1)?, *payload.get(2)?, *payload.get(3)?]);
    let enabled = (flags & 0x00_0001) != 0;
    let (track_id, duration_ticks, matrix_offset) = match version {
        0 => {
            let tid = u32::from_be_bytes(payload.get(12..16)?.try_into().ok()?);
            let dur = u32::from_be_bytes(payload.get(20..24)?.try_into().ok()?);
            (tid, sanitize_duration_u32(dur), 40_usize)
        }
        1 => {
            let tid = u32::from_be_bytes(payload.get(20..24)?.try_into().ok()?);
            let dur = u64::from_be_bytes(payload.get(28..36)?.try_into().ok()?);
            (tid, sanitize_duration_u64(dur), 52_usize)
        }
        _ => return None,
    };
    let width_offset = matrix_offset + 36;
    let height_offset = width_offset + 4;
    let matrix_bytes = payload.get(matrix_offset..width_offset)?;
    let a = i32::from_be_bytes(matrix_bytes.get(0..4)?.try_into().ok()?);
    let b = i32::from_be_bytes(matrix_bytes.get(4..8)?.try_into().ok()?);
    let c = i32::from_be_bytes(matrix_bytes.get(12..16)?.try_into().ok()?);
    let d = i32::from_be_bytes(matrix_bytes.get(16..20)?.try_into().ok()?);
    let swapped = b.unsigned_abs() > a.unsigned_abs() && c.unsigned_abs() > d.unsigned_abs();
    let raw_w = u32::from_be_bytes(payload.get(width_offset..height_offset)?.try_into().ok()?);
    let raw_h = u32::from_be_bytes(
        payload
            .get(height_offset..height_offset + 4)?
            .try_into()
            .ok()?,
    );
    let width = u32::try_from((u64::from(raw_w).saturating_add(0x8000)) >> 16).ok()?;
    let height = u32::try_from((u64::from(raw_h).saturating_add(0x8000)) >> 16).ok()?;
    Some(TkhdInfo {
        track_id,
        enabled,
        duration_ticks,
        width,
        height,
        swapped,
    })
}

fn parse_trak<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<ParsedTrack> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut tkhd: Option<TkhdInfo> = None;
    let mut mdia: Option<MdiaInfo> = None;
    let mut elst: Option<Vec<ElstEntry>> = None;

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        match &header.fourcc {
            b"tkhd" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) {
                    tkhd = parse_tkhd(&payload);
                }
            }
            b"edts" => {
                elst = parse_edts_elst(reader, header.payload_start, header.box_end);
            }
            b"mdia" => {
                mdia = Some(parse_mdia(reader, header.payload_start, header.box_end));
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    let mdia = mdia?;
    let handler = mdia.handler?;
    let swapped = tkhd.as_ref().is_some_and(|t| t.swapped);
    let raw_dims = tkhd
        .as_ref()
        .filter(|t| t.width > 0 && t.height > 0)
        .map(|t| (t.width, t.height))
        .or(mdia.stsd_dimensions);
    let dimensions = raw_dims.map(|(w, h)| {
        if swapped {
            ImageDimensions {
                width: h,
                height: w,
            }
        } else {
            ImageDimensions {
                width: w,
                height: h,
            }
        }
    });
    Some(ParsedTrack {
        track_id: tkhd.as_ref().map_or(0, |t| t.track_id),
        enabled: tkhd.as_ref().is_some_and(|t| t.enabled),
        handler,
        dimensions,
        tkhd_duration_ticks: tkhd.and_then(|t| t.duration_ticks),
        mdhd_timescale: mdia.timescale,
        mdhd_duration_ticks: mdia.duration_ticks,
        stts: mdia.stts,
        elst,
    })
}

fn parse_edts_elst<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<Vec<ElstEntry>> {
    let mut pos = start;
    let mut steps = 0_usize;
    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let header = read_box_header(reader, pos, end)?;
        if &header.fourcc == b"elst" {
            let payload = read_bounded_payload(
                reader,
                header.payload_start,
                header.box_end,
                MAX_SMALL_PAYLOAD_BYTES,
            )?;
            return parse_elst_payload(&payload);
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }
    None
}

fn parse_elst_payload(payload: &[u8]) -> Option<Vec<ElstEntry>> {
    let version = *payload.first()?;
    let count = usize::try_from(u32::from_be_bytes(payload.get(4..8)?.try_into().ok()?)).ok()?;
    if count == 0 || count > MAX_ELST_ENTRIES {
        return None;
    }
    let entry_size = match version {
        0 => 12_usize,
        1 => 20_usize,
        _ => return None,
    };
    let needed = 8_usize.checked_add(count.checked_mul(entry_size)?)?;
    if needed > payload.len() {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    let mut offset = 8_usize;
    for _ in 0..count {
        let entry = match version {
            0 => {
                let raw_dur = u32::from_be_bytes(payload.get(offset..offset + 4)?.try_into().ok()?);
                let media_time =
                    i32::from_be_bytes(payload.get(offset + 4..offset + 8)?.try_into().ok()?);
                let rate_fixed =
                    i32::from_be_bytes(payload.get(offset + 8..offset + 12)?.try_into().ok()?);
                ElstEntry {
                    segment_duration: u64::from(raw_dur),
                    indeterminate: raw_dur == u32::MAX || raw_dur == INDETERMINATE_U32_SIGNED,
                    media_time: i64::from(media_time),
                    rate_fixed,
                }
            }
            1 => {
                let raw_dur = u64::from_be_bytes(payload.get(offset..offset + 8)?.try_into().ok()?);
                let media_time =
                    i64::from_be_bytes(payload.get(offset + 8..offset + 16)?.try_into().ok()?);
                let rate_fixed =
                    i32::from_be_bytes(payload.get(offset + 16..offset + 20)?.try_into().ok()?);
                ElstEntry {
                    segment_duration: raw_dur,
                    indeterminate: raw_dur == u64::MAX || raw_dur == INDETERMINATE_U64_SIGNED,
                    media_time,
                    rate_fixed,
                }
            }
            _ => return None,
        };
        entries.push(entry);
        offset += entry_size;
    }
    Some(entries)
}

fn parse_mdia<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> MdiaInfo {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut handler: Option<[u8; 4]> = None;
    let mut timescale = 0_u32;
    let mut duration_ticks: Option<u64> = None;
    let mut stsd_dimensions: Option<(u32, u32)> = None;
    let mut stts: Option<SttsInfo> = None;

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        match &header.fourcc {
            b"hdlr" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) && let Some(subtype) = payload.get(8..12)
                    && let Ok(fourcc) = <[u8; 4]>::try_from(subtype)
                {
                    handler = Some(fourcc);
                }
            }
            b"mdhd" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) && let Some(parsed) = parse_mvhd(&payload)
                {
                    timescale = parsed.timescale;
                    duration_ticks = parsed.duration_ticks;
                }
            }
            b"minf" => {
                let (dims, parsed_stts) =
                    parse_minf_stbl(reader, header.payload_start, header.box_end);
                stsd_dimensions = dims;
                stts = parsed_stts;
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    MdiaInfo {
        handler,
        timescale,
        duration_ticks,
        stsd_dimensions,
        stts,
    }
}

fn parse_minf_stbl<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> (Option<(u32, u32)>, Option<SttsInfo>) {
    let mut pos = start;
    let mut steps = 0_usize;
    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        if &header.fourcc == b"stbl" {
            return parse_stbl(reader, header.payload_start, header.box_end);
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }
    (None, None)
}

fn parse_stbl<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> (Option<(u32, u32)>, Option<SttsInfo>) {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut stsd_dims: Option<(u32, u32)> = None;
    let mut stts: Option<SttsInfo> = None;

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        match &header.fourcc {
            b"stsd" if stsd_dims.is_none() => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) {
                    stsd_dims = parse_stsd_dimensions(&payload);
                }
            }
            b"stts" if stts.is_none() => {
                stts = parse_stts(reader, header.payload_start, header.box_end);
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    (stsd_dims, stts)
}

fn parse_stsd_dimensions(payload: &[u8]) -> Option<(u32, u32)> {
    let count = u32::from_be_bytes(payload.get(4..8)?.try_into().ok()?);
    if count == 0 {
        return None;
    }
    let width = u16::from_be_bytes(payload.get(40..42)?.try_into().ok()?);
    let height = u16::from_be_bytes(payload.get(42..44)?.try_into().ok()?);
    (width > 0 && height > 0).then_some((u32::from(width), u32::from(height)))
}

fn parse_stts<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<SttsInfo> {
    let len = end.checked_sub(start)?;
    if len < 8 {
        return None;
    }
    if usize::try_from(len).is_err_and(|_| true)
        || usize::try_from(len).is_ok_and(|l| l > MAX_SMALL_PAYLOAD_BYTES)
    {
        reader.seek(SeekFrom::Start(start)).ok()?;
        let mut head = [0_u8; 8];
        reader.read_exact(&mut head).ok()?;
        let entry_count = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
        return (entry_count > 1).then_some(SttsInfo {
            sample_count: u64::from(entry_count),
            total_duration_ticks: None,
        });
    }
    let payload = read_bounded_payload(reader, start, end, MAX_SMALL_PAYLOAD_BYTES)?;
    let entry_count =
        usize::try_from(u32::from_be_bytes(payload.get(4..8)?.try_into().ok()?)).ok()?;
    let needed = 8_usize.checked_add(entry_count.checked_mul(8)?)?;
    if needed > payload.len() {
        return None;
    }
    let mut sample_count = 0_u64;
    let mut total_ticks = 0_u64;
    let mut offset = 8_usize;
    for _ in 0..entry_count {
        let count = u32::from_be_bytes(payload.get(offset..offset + 4)?.try_into().ok()?);
        let delta = u32::from_be_bytes(payload.get(offset + 4..offset + 8)?.try_into().ok()?);
        sample_count = sample_count.saturating_add(u64::from(count));
        total_ticks = total_ticks.saturating_add(u64::from(count).saturating_mul(u64::from(delta)));
        offset += 8;
    }
    Some(SttsInfo {
        sample_count,
        total_duration_ticks: (total_ticks > 0).then_some(total_ticks),
    })
}
