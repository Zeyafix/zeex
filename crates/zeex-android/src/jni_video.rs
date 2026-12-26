use std::fmt;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use jni::objects::{GlobalRef, JByteArray, JClass, JValue, JValueOwned};
use jni::{JNIEnv, JavaVM};
use zeex_core::{DecodedVideoThumbnail, MAX_THUMBNAIL_RGBA_BYTES, VideoThumbnailProvider};

const EXTRACTOR_CLASS_NAME: &str = "com/zeex/app/AndroidVideoThumbnailExtractor";
const EXTRACTOR_METHOD_NAME: &str = "extractPacked";
const EXTRACTOR_METHOD_SIG: &str = "(Ljava/lang/String;I)[B";
const PACKED_HEADER_BYTES: usize = 8;

static VIDEO_PROVIDER: OnceLock<Arc<dyn VideoThumbnailProvider>> = OnceLock::new();

struct JniVideoThumbnailProvider {
    vm: JavaVM,
    extractor_class: GlobalRef,
}

impl fmt::Debug for JniVideoThumbnailProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JniVideoThumbnailProvider")
            .finish_non_exhaustive()
    }
}

impl VideoThumbnailProvider for JniVideoThumbnailProvider {
    fn extract_thumbnail(
        &self,
        resolved_path: &Path,
        max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail> {
        let path_str = resolved_path.to_str()?;
        let max_dim = i32::try_from(max_dimension).ok()?;
        let mut env = self.vm.attach_current_thread().ok()?;
        let jpath = env.new_string(path_str).ok()?;
        let class: &JClass<'_> = self.extractor_class.as_obj().into();
        let result = env.call_static_method(
            class,
            EXTRACTOR_METHOD_NAME,
            EXTRACTOR_METHOD_SIG,
            &[JValue::Object(&jpath), JValue::Int(max_dim)],
        );
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return None;
        }
        let JValueOwned::Object(obj) = result.ok()? else {
            return None;
        };
        if obj.is_null() {
            return None;
        }
        let array = JByteArray::from(obj);
        let raw = env.convert_byte_array(array).ok()?;
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return None;
        }
        parse_packed_video_thumbnail(&raw, max_dimension)
    }
}

pub(crate) fn register_from_env(env: &mut JNIEnv<'_>) {
    if VIDEO_PROVIDER.get().is_some() {
        return;
    }
    let Ok(vm) = env.get_java_vm() else {
        return;
    };
    let Ok(class) = env.find_class(EXTRACTOR_CLASS_NAME) else {
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        return;
    };
    let Ok(extractor_class) = env.new_global_ref(class) else {
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        return;
    };
    let provider: Arc<dyn VideoThumbnailProvider> = Arc::new(JniVideoThumbnailProvider {
        vm,
        extractor_class,
    });
    let _ = VIDEO_PROVIDER.set(provider);
}

pub(crate) fn current_provider() -> Option<Arc<dyn VideoThumbnailProvider>> {
    VIDEO_PROVIDER.get().cloned()
}

pub(crate) fn parse_packed_video_thumbnail(
    bytes: &[u8],
    max_dimension: u32,
) -> Option<DecodedVideoThumbnail> {
    let width_bytes: [u8; 4] = bytes.get(0..4)?.try_into().ok()?;
    let height_bytes: [u8; 4] = bytes.get(4..8)?.try_into().ok()?;
    let width = u32::from_be_bytes(width_bytes);
    let height = u32::from_be_bytes(height_bytes);
    if width == 0 || height == 0 || width > max_dimension || height > max_dimension {
        return None;
    }
    let expected = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    if expected > MAX_THUMBNAIL_RGBA_BYTES {
        return None;
    }
    let rgba = bytes.get(PACKED_HEADER_BYTES..)?;
    if rgba.len() != expected {
        return None;
    }
    Some(DecodedVideoThumbnail {
        width,
        height,
        rgba_bytes: rgba.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::parse_packed_video_thumbnail;

    #[test]
    fn parses_valid_packed_video_thumbnail_and_rejects_malformed_payloads() {
        let mut packed = Vec::new();
        packed.extend_from_slice(&4_u32.to_be_bytes());
        packed.extend_from_slice(&2_u32.to_be_bytes());
        packed.extend_from_slice(&[0xAB_u8; 4 * 2 * 4]);
        let parsed = parse_packed_video_thumbnail(&packed, 96);
        assert!(parsed.is_some());
        if let Some(thumb) = parsed {
            assert_eq!(thumb.width, 4);
            assert_eq!(thumb.height, 2);
            assert_eq!(thumb.rgba_bytes.len(), 32);
        }

        assert!(parse_packed_video_thumbnail(&packed, 3).is_none());
        assert!(parse_packed_video_thumbnail(&[0_u8; 4], 96).is_none());
        assert!(parse_packed_video_thumbnail(packed.get(..12).unwrap_or(&[]), 96).is_none());

        let mut zero_dims = Vec::new();
        zero_dims.extend_from_slice(&0_u32.to_be_bytes());
        zero_dims.extend_from_slice(&4_u32.to_be_bytes());
        assert!(parse_packed_video_thumbnail(&zero_dims, 96).is_none());
    }
}
