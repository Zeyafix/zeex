use crate::image::ExifOrientation;

pub(crate) const EXIF_APP1_PREFIX: &[u8; 6] = b"Exif\0\0";
const TIFF_MAGIC: u16 = 0x002A;
const TAG_ORIENTATION: u16 = 0x0112;
const TIFF_TYPE_SHORT: u16 = 3;
const MAX_APP1_PAYLOAD_BYTES: usize = 65_533;
const MAX_IFD_ENTRIES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TiffEndian {
    Little,
    Big,
}

impl TiffEndian {
    fn from_bytes(bytes: [u8; 2]) -> Option<Self> {
        match &bytes {
            b"II" => Some(Self::Little),
            b"MM" => Some(Self::Big),
            _ => None,
        }
    }

    fn read_u16(self, slice: &[u8]) -> Option<u16> {
        let arr: [u8; 2] = slice.get(..2)?.try_into().ok()?;
        Some(match self {
            Self::Little => u16::from_le_bytes(arr),
            Self::Big => u16::from_be_bytes(arr),
        })
    }

    fn read_u32(self, slice: &[u8]) -> Option<u32> {
        let arr: [u8; 4] = slice.get(..4)?.try_into().ok()?;
        Some(match self {
            Self::Little => u32::from_le_bytes(arr),
            Self::Big => u32::from_be_bytes(arr),
        })
    }

    fn write_u16(self, value: u16) -> [u8; 2] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }

    fn write_u32(self, value: u32) -> [u8; 4] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }
}

#[must_use]
pub(crate) fn is_exif_app1_payload(payload: &[u8]) -> bool {
    payload.starts_with(EXIF_APP1_PREFIX)
}

#[must_use]
pub(crate) fn parse_exif_orientation_from_app1(payload: &[u8]) -> Option<ExifOrientation> {
    let tiff = payload.strip_prefix(EXIF_APP1_PREFIX)?;
    parse_exif_orientation_from_tiff(tiff)
}

#[must_use]
pub(crate) fn parse_exif_orientation_from_tiff(tiff: &[u8]) -> Option<ExifOrientation> {
    let (endian, ifd0_offset) = parse_tiff_header(tiff)?;
    let entry_count = usize::from(endian.read_u16(tiff.get(ifd0_offset..)?)?);
    let capped_entries = entry_count.min(MAX_IFD_ENTRIES);
    let entries_start = ifd0_offset.checked_add(2)?;

    for index in 0..capped_entries {
        let entry_offset = entries_start.checked_add(index.checked_mul(12)?)?;
        let entry = tiff.get(entry_offset..entry_offset.checked_add(12)?)?;
        let tag = endian.read_u16(entry)?;
        if tag == TAG_ORIENTATION {
            let field_type = endian.read_u16(entry.get(2..)?)?;
            let count = endian.read_u32(entry.get(4..)?)?;
            if field_type == TIFF_TYPE_SHORT && count == 1 {
                let value = endian.read_u16(entry.get(8..)?)?;
                return ExifOrientation::from_exif_tag(value);
            }
            return None;
        }
    }

    None
}

#[must_use]
pub(crate) fn build_minimal_exif_app1_payload(orientation: ExifOrientation) -> Vec<u8> {
    let mut payload = Vec::with_capacity(32);
    payload.extend_from_slice(EXIF_APP1_PREFIX);
    payload.extend_from_slice(b"II");
    payload.extend_from_slice(&TIFF_MAGIC.to_le_bytes());
    payload.extend_from_slice(&8_u32.to_le_bytes());
    payload.extend_from_slice(&1_u16.to_le_bytes());
    payload.extend_from_slice(&TAG_ORIENTATION.to_le_bytes());
    payload.extend_from_slice(&TIFF_TYPE_SHORT.to_le_bytes());
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(&orientation.to_exif_tag().to_le_bytes());
    payload.extend_from_slice(&[0_u8, 0_u8]);
    payload.extend_from_slice(&0_u32.to_le_bytes());
    payload
}

#[must_use]
pub(crate) fn update_exif_app1_orientation(
    payload: &[u8],
    orientation: ExifOrientation,
) -> Option<Vec<u8>> {
    let tiff = payload.strip_prefix(EXIF_APP1_PREFIX)?;
    let (endian, ifd0_offset) = parse_tiff_header(tiff)?;
    let entry_count = usize::from(endian.read_u16(tiff.get(ifd0_offset..)?)?);
    if entry_count > MAX_IFD_ENTRIES {
        return None;
    }

    let entries_start = ifd0_offset.checked_add(2)?;
    let entries_byte_len = entry_count.checked_mul(12)?;
    let next_ifd_offset_pos = entries_start.checked_add(entries_byte_len)?;
    let next_ifd_end = next_ifd_offset_pos.checked_add(4)?;
    if next_ifd_end > tiff.len() {
        return None;
    }

    for index in 0..entry_count {
        let entry_offset = entries_start.checked_add(index.checked_mul(12)?)?;
        let entry = tiff.get(entry_offset..entry_offset.checked_add(12)?)?;
        let tag = endian.read_u16(entry)?;
        if tag == TAG_ORIENTATION {
            let field_type = endian.read_u16(entry.get(2..)?)?;
            let count = endian.read_u32(entry.get(4..)?)?;
            if field_type == TIFF_TYPE_SHORT && count == 1 {
                let mut updated = payload.to_vec();
                let value_pos = EXIF_APP1_PREFIX
                    .len()
                    .checked_add(entry_offset)?
                    .checked_add(8)?;
                let [byte_zero, byte_one] = endian.write_u16(orientation.to_exif_tag());
                let target = updated.get_mut(value_pos..value_pos.checked_add(4)?)?;
                target.copy_from_slice(&[byte_zero, byte_one, 0, 0]);
                return Some(updated);
            }
            return None;
        }
    }

    let new_entry_count = u16::try_from(entry_count.checked_add(1)?).ok()?;
    let mut relocated_tiff = tiff.to_vec();
    if relocated_tiff.len() % 2 != 0 {
        relocated_tiff.push(0);
    }
    let new_ifd0_offset = u32::try_from(relocated_tiff.len()).ok()?;

    let mut orientation_entry = [0_u8; 12];
    orientation_entry
        .get_mut(0..2)?
        .copy_from_slice(&endian.write_u16(TAG_ORIENTATION));
    orientation_entry
        .get_mut(2..4)?
        .copy_from_slice(&endian.write_u16(TIFF_TYPE_SHORT));
    orientation_entry
        .get_mut(4..8)?
        .copy_from_slice(&endian.write_u32(1));
    orientation_entry
        .get_mut(8..10)?
        .copy_from_slice(&endian.write_u16(orientation.to_exif_tag()));

    let mut raw_entries: Vec<(u16, [u8; 12])> = Vec::with_capacity(entry_count.checked_add(1)?);
    for index in 0..entry_count {
        let entry_offset = entries_start.checked_add(index.checked_mul(12)?)?;
        let slice = tiff.get(entry_offset..entry_offset.checked_add(12)?)?;
        let tag = endian.read_u16(slice)?;
        let entry_bytes: [u8; 12] = slice.try_into().ok()?;
        raw_entries.push((tag, entry_bytes));
    }
    raw_entries.push((TAG_ORIENTATION, orientation_entry));
    raw_entries.sort_by_key(|(tag, _)| *tag);

    let next_ifd_bytes = tiff.get(next_ifd_offset_pos..next_ifd_end)?;

    relocated_tiff.extend_from_slice(&endian.write_u16(new_entry_count));
    for (_, entry_bytes) in raw_entries {
        relocated_tiff.extend_from_slice(&entry_bytes);
    }
    relocated_tiff.extend_from_slice(next_ifd_bytes);

    relocated_tiff
        .get_mut(4..8)?
        .copy_from_slice(&endian.write_u32(new_ifd0_offset));

    let total_len = EXIF_APP1_PREFIX.len().checked_add(relocated_tiff.len())?;
    if total_len > MAX_APP1_PAYLOAD_BYTES {
        return None;
    }

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(EXIF_APP1_PREFIX);
    out.extend_from_slice(&relocated_tiff);
    Some(out)
}

fn parse_tiff_header(tiff: &[u8]) -> Option<(TiffEndian, usize)> {
    let endian_bytes: [u8; 2] = tiff.get(0..2)?.try_into().ok()?;
    let endian = TiffEndian::from_bytes(endian_bytes)?;
    let magic = endian.read_u16(tiff.get(2..4)?)?;
    if magic != TIFF_MAGIC {
        return None;
    }
    let ifd0_offset = usize::try_from(endian.read_u32(tiff.get(4..8)?)?).ok()?;
    if ifd0_offset < 8 || ifd0_offset.checked_add(2)? > tiff.len() {
        return None;
    }
    Some((endian, ifd0_offset))
}
