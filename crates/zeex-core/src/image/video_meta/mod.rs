mod avi;
mod ebml;
mod isobmff;
mod isobmff_frag;

use std::io::{Read, Seek, SeekFrom};

use crate::fs::VideoDetails;
use crate::image::VideoFormat;

pub(crate) fn inspect_video_metadata_header_only<R: Read + Seek>(
    reader: &mut R,
    format: VideoFormat,
) -> Option<VideoDetails> {
    let file_len = reader.seek(SeekFrom::End(0)).ok()?;
    if file_len < 12 {
        return None;
    }
    reader.seek(SeekFrom::Start(0)).ok()?;
    let details = match format {
        VideoFormat::Mp4 | VideoFormat::Mov | VideoFormat::M4v | VideoFormat::ThreeGp => {
            isobmff::parse_isobmff(reader, file_len)
        }
        VideoFormat::Mkv | VideoFormat::Webm => ebml::parse_ebml(reader, file_len),
        VideoFormat::Avi => avi::parse_avi(reader, file_len),
    }?;
    (details.dimensions.is_some() || details.duration_ms.is_some()).then_some(details)
}
