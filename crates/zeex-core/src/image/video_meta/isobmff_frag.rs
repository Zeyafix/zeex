use std::io::{Read, Seek, SeekFrom};

use super::isobmff::{
    BoxHeader, MAX_BOX_STEPS, MAX_SMALL_PAYLOAD_BYTES, read_bounded_payload, read_box_header,
    sanitize_duration_u32, sanitize_duration_u64, ticks_to_ms,
};

const MAX_MFRA_BYTES: u64 = 1024 * 1024;
const MAX_MFRA_MOOF_CHECKS: usize = 8;
const MAX_TRAILING_MOOF_STEPS: usize = 64;

#[derive(Debug, Default)]
pub(super) struct MvexInfo {
    pub(super) has_mvex: bool,
    pub(super) mehd_duration_ticks: Option<u64>,
    pub(super) trex_default_durations: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TrackTiming {
    pub(super) track_id: u32,
    pub(super) timescale: u32,
    pub(super) base_media_ticks: u64,
    pub(super) playable: bool,
}

pub(super) fn parse_mvex<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> MvexInfo {
    let mut info = MvexInfo {
        has_mvex: true,
        mehd_duration_ticks: None,
        trex_default_durations: Vec::new(),
    };
    let mut pos = start;
    let mut steps = 0_usize;

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        match &header.fourcc {
            b"mehd" if info.mehd_duration_ticks.is_none() => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) {
                    info.mehd_duration_ticks = parse_mehd_ticks(&payload);
                }
            }
            b"trex" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) && let Some((track_id, default_dur)) = parse_trex(&payload)
                {
                    info.trex_default_durations.push((track_id, default_dur));
                }
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    info
}

fn parse_mehd_ticks(payload: &[u8]) -> Option<u64> {
    let version = *payload.first()?;
    match version {
        0 => {
            let dur = u32::from_be_bytes(payload.get(4..8)?.try_into().ok()?);
            sanitize_duration_u32(dur)
        }
        1 => {
            let dur = u64::from_be_bytes(payload.get(4..12)?.try_into().ok()?);
            sanitize_duration_u64(dur)
        }
        _ => None,
    }
}

fn parse_trex(payload: &[u8]) -> Option<(u32, u32)> {
    let track_id = u32::from_be_bytes(payload.get(4..8)?.try_into().ok()?);
    let default_duration = u32::from_be_bytes(payload.get(12..16)?.try_into().ok()?);
    Some((track_id, default_duration))
}

pub(super) fn parse_fragmented_duration_ms<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    after_moov_pos: u64,
    tracks: &[TrackTiming],
    trex_defaults: &[(u32, u32)],
) -> Option<u64> {
    if tracks.is_empty() {
        return None;
    }
    if let Some(ms) = parse_via_mfra(reader, file_len, tracks, trex_defaults) {
        return Some(ms);
    }
    scan_fragments_from(
        reader,
        after_moov_pos,
        file_len,
        tracks,
        trex_defaults,
        MAX_BOX_STEPS,
    )
}

fn parse_via_mfra<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    tracks: &[TrackTiming],
    trex_defaults: &[(u32, u32)],
) -> Option<u64> {
    if file_len < 16 {
        return None;
    }
    reader.seek(SeekFrom::Start(file_len - 16)).ok()?;
    let mut mfro = [0_u8; 16];
    reader.read_exact(&mut mfro).ok()?;
    let mfro_size = u32::from_be_bytes([mfro[0], mfro[1], mfro[2], mfro[3]]);
    if mfro_size != 16 || &mfro[4..8] != b"mfro" {
        return None;
    }
    let random_access_size =
        u64::from(u32::from_be_bytes([mfro[12], mfro[13], mfro[14], mfro[15]]));
    if random_access_size < 16
        || random_access_size > file_len
        || random_access_size > MAX_MFRA_BYTES
    {
        return None;
    }
    let mfra_start = file_len.checked_sub(random_access_size)?;
    let mfra_header = read_box_header(reader, mfra_start, file_len)?;
    if &mfra_header.fourcc != b"mfra" {
        return None;
    }

    let mut offsets: Vec<u64> = Vec::new();
    let mut pos = mfra_header.payload_start;
    let mut steps = 0_usize;
    while pos < mfra_header.box_end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, mfra_header.box_end) else {
            break;
        };
        if &header.fourcc == b"tfra"
            && let Some((track_id, moof_offset)) =
                parse_tfra_last_moof_offset(reader, header.payload_start, header.box_end)
            && tracks.iter().any(|t| t.playable && t.track_id == track_id)
            && !offsets.contains(&moof_offset)
            && offsets.len() < MAX_MFRA_MOOF_CHECKS
        {
            offsets.push(moof_offset);
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    if offsets.is_empty() {
        return None;
    }
    offsets.sort_unstable();

    let mut ends: Vec<(u32, u64)> = Vec::new();
    let mut max_checked_end = 0_u64;
    for moof_offset in offsets {
        if moof_offset >= mfra_start {
            continue;
        }
        let Some(header) = read_box_header(reader, moof_offset, mfra_start) else {
            continue;
        };
        if &header.fourcc != b"moof" {
            continue;
        }
        apply_moof_box(reader, header, tracks, trex_defaults, true, &mut ends);
        max_checked_end = max_checked_end.max(header.box_end);
    }

    if ends.is_empty() {
        return None;
    }

    if max_checked_end < mfra_start {
        let mut scan_pos = max_checked_end;
        let mut trail_steps = 0_usize;
        while scan_pos < mfra_start && trail_steps < MAX_TRAILING_MOOF_STEPS {
            trail_steps += 1;
            let header = read_box_header(reader, scan_pos, mfra_start)?;
            if &header.fourcc == b"moof" {
                apply_moof_box(reader, header, tracks, trex_defaults, false, &mut ends);
            }
            if header.box_end <= scan_pos {
                break;
            }
            scan_pos = header.box_end;
        }
        if scan_pos < mfra_start {
            return None;
        }
    }

    max_playable_end_ms(tracks, &ends)
}

fn parse_tfra_last_moof_offset<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> Option<(u32, u64)> {
    if start.checked_add(16)? > end {
        return None;
    }
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut head = [0_u8; 16];
    reader.read_exact(&mut head).ok()?;
    let version = head[0];
    if version > 1 {
        return None;
    }
    let track_id = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
    let lengths = u32::from_be_bytes([head[8], head[9], head[10], head[11]]);
    let count = u32::from_be_bytes([head[12], head[13], head[14], head[15]]);
    if count == 0 {
        return None;
    }
    let len_traf = u64::from(((lengths >> 4) & 0x3) + 1);
    let len_trun = u64::from(((lengths >> 2) & 0x3) + 1);
    let len_sample = u64::from((lengths & 0x3) + 1);
    let time_and_offset = if version == 1 { 16_u64 } else { 8_u64 };
    let entry_size = time_and_offset
        .checked_add(len_traf)?
        .checked_add(len_trun)?
        .checked_add(len_sample)?;
    let last_offset = start
        .checked_add(16)?
        .checked_add(u64::from(count - 1).checked_mul(entry_size)?)?;
    if last_offset.checked_add(entry_size)? > end {
        return None;
    }
    reader.seek(SeekFrom::Start(last_offset)).ok()?;
    let moof_offset = if version == 1 {
        let mut buf = [0_u8; 16];
        reader.read_exact(&mut buf).ok()?;
        u64::from_be_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ])
    } else {
        let mut buf = [0_u8; 8];
        reader.read_exact(&mut buf).ok()?;
        u64::from(u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]))
    };
    Some((track_id, moof_offset))
}

fn scan_fragments_from<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    file_len: u64,
    tracks: &[TrackTiming],
    trex_defaults: &[(u32, u32)],
    max_steps: usize,
) -> Option<u64> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut ends: Vec<(u32, u64)> = tracks
        .iter()
        .filter(|t| t.base_media_ticks > 0)
        .map(|t| (t.track_id, t.base_media_ticks))
        .collect();
    let mut saw_moof = false;
    let mut sidx_ms: Option<u64> = None;

    while pos < file_len && steps < max_steps {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, file_len) else {
            break;
        };
        match &header.fourcc {
            b"moof" => {
                saw_moof = true;
                apply_moof_box(reader, header, tracks, trex_defaults, false, &mut ends);
            }
            b"sidx" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) && let Some(dur_ms) = parse_sidx_duration_ms(&payload)
                {
                    sidx_ms = Some(sidx_ms.map_or(dur_ms, |prev| prev.saturating_add(dur_ms)));
                }
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    if pos < file_len {
        return None;
    }
    if saw_moof && let Some(ms) = max_playable_end_ms(tracks, &ends) {
        return Some(ms);
    }
    sidx_ms
}

fn parse_sidx_duration_ms(payload: &[u8]) -> Option<u64> {
    let version = *payload.first()?;
    let timescale = u32::from_be_bytes(payload.get(8..12)?.try_into().ok()?);
    if timescale == 0 {
        return None;
    }
    let count_offset = match version {
        0 => 22_usize,
        1 => 30_usize,
        _ => return None,
    };
    let count = usize::from(u16::from_be_bytes(
        payload
            .get(count_offset..count_offset + 2)?
            .try_into()
            .ok()?,
    ));
    if count == 0 {
        return None;
    }
    let mut total_ticks = 0_u64;
    let mut offset = count_offset + 2;
    for _ in 0..count {
        let entry = payload.get(offset..offset + 12)?;
        let sub_dur = u32::from_be_bytes(entry.get(4..8)?.try_into().ok()?);
        total_ticks = total_ticks.saturating_add(u64::from(sub_dur));
        offset += 12;
    }
    ticks_to_ms(total_ticks, timescale)
}

fn apply_moof_box<R: Read + Seek>(
    reader: &mut R,
    header: BoxHeader,
    tracks: &[TrackTiming],
    trex_defaults: &[(u32, u32)],
    require_tfdt: bool,
    ends: &mut Vec<(u32, u64)>,
) {
    let mut pos = header.payload_start;
    let mut steps = 0_usize;
    while pos < header.box_end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(child) = read_box_header(reader, pos, header.box_end) else {
            break;
        };
        if &child.fourcc == b"traf" {
            apply_traf_box(
                reader,
                child.payload_start,
                child.box_end,
                tracks,
                trex_defaults,
                require_tfdt,
                ends,
            );
        }
        if child.box_end <= pos {
            break;
        }
        pos = child.box_end;
    }
}

fn apply_traf_box<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    tracks: &[TrackTiming],
    trex_defaults: &[(u32, u32)],
    require_tfdt: bool,
    ends: &mut Vec<(u32, u64)>,
) {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut track_id: Option<u32> = None;
    let mut tfhd_default_dur: Option<u32> = None;
    let mut duration_is_empty = false;
    let mut tfdt_base: Option<u64> = None;
    let mut trun_ranges: Vec<(u64, u64)> = Vec::new();

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(child) = read_box_header(reader, pos, end) else {
            break;
        };
        match &child.fourcc {
            b"tfhd" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    child.payload_start,
                    child.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) && let Some(parsed) = parse_tfhd(&payload)
                {
                    track_id = Some(parsed.0);
                    tfhd_default_dur = parsed.1;
                    duration_is_empty = parsed.2;
                }
            }
            b"tfdt" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    child.payload_start,
                    child.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) {
                    tfdt_base = parse_tfdt(&payload);
                }
            }
            b"trun" => {
                trun_ranges.push((child.payload_start, child.box_end));
            }
            _ => {}
        }
        if child.box_end <= pos {
            break;
        }
        pos = child.box_end;
    }

    let Some(tid) = track_id else {
        return;
    };
    if !tracks.iter().any(|t| t.playable && t.track_id == tid) {
        return;
    }
    if require_tfdt && tfdt_base.is_none() {
        return;
    }

    let default_dur = tfhd_default_dur.or_else(|| {
        trex_defaults
            .iter()
            .find_map(|&(id, dur)| (id == tid && dur > 0).then_some(dur))
    });
    let mut fragment_ticks = 0_u64;
    if !duration_is_empty {
        for (trun_start, trun_end) in trun_ranges {
            if let Some(payload) =
                read_bounded_payload(reader, trun_start, trun_end, MAX_SMALL_PAYLOAD_BYTES)
                && let Some(ticks) = parse_trun_duration_ticks(&payload, default_dur)
            {
                fragment_ticks = fragment_ticks.saturating_add(ticks);
            }
        }
    }

    if let Some((_, existing)) = ends.iter_mut().find(|(id, _)| *id == tid) {
        let next_end = tfdt_base.map_or_else(
            || existing.saturating_add(fragment_ticks),
            |base| base.saturating_add(fragment_ticks),
        );
        if next_end > *existing {
            *existing = next_end;
        }
    } else if let Some(base) = tfdt_base {
        let next_end = base.saturating_add(fragment_ticks);
        if next_end > 0 {
            ends.push((tid, next_end));
        }
    } else if fragment_ticks > 0 {
        ends.push((tid, fragment_ticks));
    }
}

fn parse_tfhd(payload: &[u8]) -> Option<(u32, Option<u32>, bool)> {
    let flags = u32::from_be_bytes([0, *payload.get(1)?, *payload.get(2)?, *payload.get(3)?]);
    let track_id = u32::from_be_bytes(payload.get(4..8)?.try_into().ok()?);
    let mut offset = 8_usize;
    if (flags & 0x00_0001) != 0 {
        offset = offset.checked_add(8)?;
    }
    if (flags & 0x00_0002) != 0 {
        offset = offset.checked_add(4)?;
    }
    let default_duration = if (flags & 0x00_0008) != 0 {
        let dur = u32::from_be_bytes(payload.get(offset..offset + 4)?.try_into().ok()?);
        Some(dur)
    } else {
        None
    };
    let duration_is_empty = (flags & 0x01_0000) != 0;
    Some((track_id, default_duration, duration_is_empty))
}

fn parse_tfdt(payload: &[u8]) -> Option<u64> {
    let version = *payload.first()?;
    match version {
        0 => Some(u64::from(u32::from_be_bytes(
            payload.get(4..8)?.try_into().ok()?,
        ))),
        1 => Some(u64::from_be_bytes(payload.get(4..12)?.try_into().ok()?)),
        _ => None,
    }
}

fn parse_trun_duration_ticks(payload: &[u8], default_sample_duration: Option<u32>) -> Option<u64> {
    let flags = u32::from_be_bytes([0, *payload.get(1)?, *payload.get(2)?, *payload.get(3)?]);
    let sample_count = u32::from_be_bytes(payload.get(4..8)?.try_into().ok()?);
    let mut offset = 8_usize;
    if (flags & 0x00_0001) != 0 {
        offset = offset.checked_add(4)?;
    }
    if (flags & 0x00_0004) != 0 {
        offset = offset.checked_add(4)?;
    }
    let has_dur = (flags & 0x00_0100) != 0;
    if !has_dur {
        let per_sample = default_sample_duration?;
        return Some(u64::from(sample_count).saturating_mul(u64::from(per_sample)));
    }
    let has_size = (flags & 0x00_0200) != 0;
    let has_flags = (flags & 0x00_0400) != 0;
    let has_cts = (flags & 0x00_0800) != 0;
    let stride = 4_usize
        + if has_size { 4 } else { 0 }
        + if has_flags { 4 } else { 0 }
        + if has_cts { 4 } else { 0 };
    let count_usize = usize::try_from(sample_count).ok()?;
    let needed = offset.checked_add(count_usize.checked_mul(stride)?)?;
    if needed > payload.len() {
        return None;
    }
    let mut total = 0_u64;
    for _ in 0..count_usize {
        let dur = u32::from_be_bytes(payload.get(offset..offset + 4)?.try_into().ok()?);
        total = total.saturating_add(u64::from(dur));
        offset += stride;
    }
    Some(total)
}

fn max_playable_end_ms(tracks: &[TrackTiming], ends: &[(u32, u64)]) -> Option<u64> {
    let mut best: Option<u64> = None;
    for &(tid, end_ticks) in ends {
        if end_ticks == 0 {
            continue;
        }
        if let Some(track) = tracks.iter().find(|t| t.playable && t.track_id == tid)
            && let Some(ms) = ticks_to_ms(end_ticks, track.timescale)
        {
            best = Some(best.map_or(ms, |prev| prev.max(ms)));
        }
    }
    best
}
