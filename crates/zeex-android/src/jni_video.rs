use std::fmt;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use jni::objects::{Global, JByteArray, JClass, JLongArray, JValue, JValueOwned};
use jni::signature::MethodSignature;
use jni::strings::JNIStr;
use jni::{Env, JavaVM, jni_sig, jni_str};
use zeex_core::{
    AudioDetails, DecodedVideoThumbnail, ElementaryVideoFrame, ImageDimensions,
    MAX_THUMBNAIL_RGBA_BYTES, ThumbnailEncoderProvider, VideoDetails, VideoThumbnailProvider,
};

const EXTRACTOR_CLASS_NAME: &JNIStr = jni_str!("com/zeex/app/AndroidVideoThumbnailExtractor");
const EXTRACTOR_METHOD_NAME: &JNIStr = jni_str!("extractPacked");
const EXTRACTOR_METHOD_SIG: MethodSignature<'static, 'static> = jni_sig!("(Ljava/lang/String;I)[B");
const ELEMENTARY_DECODE_METHOD_NAME: &JNIStr = jni_str!("decodeElementaryFramePacked");
const ELEMENTARY_DECODE_METHOD_SIG: MethodSignature<'static, 'static> =
    jni_sig!("(Ljava/lang/String;[I[B[B)[B");
const METADATA_METHOD_NAME: &JNIStr = jni_str!("extractMetadata");
const METADATA_METHOD_SIG: MethodSignature<'static, 'static> = jni_sig!("(Ljava/lang/String;)[J");
const AUDIO_BITRATE_METHOD_NAME: &JNIStr = jni_str!("extractAudioBitrateKbps");
const AUDIO_BITRATE_METHOD_SIG: MethodSignature<'static, 'static> =
    jni_sig!("(Ljava/lang/String;)J");
const WEBP_ENCODE_METHOD_NAME: &JNIStr = jni_str!("encodeWebpLossy");
const WEBP_ENCODE_METHOD_SIG: MethodSignature<'static, 'static> = jni_sig!("(II[BI)[B");
const PACKED_HEADER_BYTES: usize = 8;

static VIDEO_PROVIDER: OnceLock<Arc<dyn VideoThumbnailProvider>> = OnceLock::new();
static THUMBNAIL_ENCODER: OnceLock<Arc<dyn ThumbnailEncoderProvider>> = OnceLock::new();

struct JniVideoThumbnailProvider {
    vm: JavaVM,
    extractor_class: Global<JClass<'static>>,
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
        let raw = self
            .vm
            .attach_current_thread(|env| -> jni::errors::Result<Option<Vec<u8>>> {
                let Ok(jpath) = env.new_string(path_str) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let result = env.call_static_method(
                    &self.extractor_class,
                    EXTRACTOR_METHOD_NAME,
                    &EXTRACTOR_METHOD_SIG,
                    &[JValue::Object(&jpath), JValue::Int(max_dim)],
                );
                if env.exception_check() {
                    env.exception_clear();
                    return Ok(None);
                }
                let Ok(JValueOwned::Object(obj)) = result else {
                    return Ok(None);
                };
                if obj.is_null() {
                    return Ok(None);
                }
                let Ok(array) = env.cast_local::<JByteArray>(obj) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let converted = env.convert_byte_array(&array);
                if env.exception_check() {
                    env.exception_clear();
                    return Ok(None);
                }
                Ok(converted.ok())
            })
            .ok()
            .flatten()?;
        parse_packed_video_thumbnail(&raw, max_dimension)
    }

    fn decode_video_frame(
        &self,
        frame: &ElementaryVideoFrame,
        max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail> {
        let jw = i32::try_from(frame.width).ok()?;
        let jh = i32::try_from(frame.height).ok()?;
        let max_dim = i32::try_from(max_dimension).ok()?;
        let mime = frame.codec.mime_type();
        let dims = [jw, jh, max_dim];
        let raw = self
            .vm
            .attach_current_thread(|env| -> jni::errors::Result<Option<Vec<u8>>> {
                let Ok(jmime) = env.new_string(mime) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let Ok(jdims) = env.new_int_array(3) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                if jdims.set_region(env, 0, &dims).is_err() {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                }
                let Ok(jconfig) = env.byte_array_from_slice(&frame.codec_config) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let Ok(jframe) = env.byte_array_from_slice(&frame.frame_bytes) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let result = env.call_static_method(
                    &self.extractor_class,
                    ELEMENTARY_DECODE_METHOD_NAME,
                    &ELEMENTARY_DECODE_METHOD_SIG,
                    &[
                        JValue::Object(&jmime),
                        JValue::Object(&jdims),
                        JValue::Object(&jconfig),
                        JValue::Object(&jframe),
                    ],
                );
                if env.exception_check() {
                    env.exception_clear();
                    return Ok(None);
                }
                let Ok(JValueOwned::Object(obj)) = result else {
                    return Ok(None);
                };
                if obj.is_null() {
                    return Ok(None);
                }
                let Ok(array) = env.cast_local::<JByteArray>(obj) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let converted = env.convert_byte_array(&array);
                if env.exception_check() {
                    env.exception_clear();
                    return Ok(None);
                }
                Ok(converted.ok())
            })
            .ok()
            .flatten()?;
        parse_packed_video_thumbnail(&raw, max_dimension)
    }

    fn extract_metadata(&self, resolved_path: &Path) -> Option<VideoDetails> {
        let path_str = resolved_path.to_str()?;
        let raw = self
            .vm
            .attach_current_thread(|env| -> jni::errors::Result<Option<[i64; 3]>> {
                let Ok(jpath) = env.new_string(path_str) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let result = env.call_static_method(
                    &self.extractor_class,
                    METADATA_METHOD_NAME,
                    &METADATA_METHOD_SIG,
                    &[JValue::Object(&jpath)],
                );
                if env.exception_check() {
                    env.exception_clear();
                    return Ok(None);
                }
                let Ok(JValueOwned::Object(obj)) = result else {
                    return Ok(None);
                };
                if obj.is_null() {
                    return Ok(None);
                }
                let Ok(array) = env.cast_local::<JLongArray>(obj) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let mut values = [0_i64; 3];
                if array.get_region(env, 0, &mut values).is_err() {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                }
                if env.exception_check() {
                    env.exception_clear();
                    return Ok(None);
                }
                Ok(Some(values))
            })
            .ok()
            .flatten()?;
        parse_packed_video_metadata(&raw)
    }

    fn extract_audio_metadata(&self, resolved_path: &Path) -> Option<AudioDetails> {
        let path_str = resolved_path.to_str()?;
        let raw_kbps = self
            .vm
            .attach_current_thread(|env| -> jni::errors::Result<Option<i64>> {
                let Ok(jpath) = env.new_string(path_str) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let result = env.call_static_method(
                    &self.extractor_class,
                    AUDIO_BITRATE_METHOD_NAME,
                    &AUDIO_BITRATE_METHOD_SIG,
                    &[JValue::Object(&jpath)],
                );
                if env.exception_check() {
                    env.exception_clear();
                    return Ok(None);
                }
                let Ok(JValueOwned::Long(kbps)) = result else {
                    return Ok(None);
                };
                Ok(Some(kbps))
            })
            .ok()
            .flatten()?;
        parse_audio_bitrate_kbps(raw_kbps)
    }
}

struct JniThumbnailEncoderProvider {
    vm: JavaVM,
    extractor_class: Global<JClass<'static>>,
}

impl fmt::Debug for JniThumbnailEncoderProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JniThumbnailEncoderProvider")
            .finish_non_exhaustive()
    }
}

impl ThumbnailEncoderProvider for JniThumbnailEncoderProvider {
    fn encode_lossy_webp(
        &self,
        width: u32,
        height: u32,
        rgba_bytes: &[u8],
        quality: u8,
    ) -> Option<Vec<u8>> {
        let jw = i32::try_from(width).ok()?;
        let jh = i32::try_from(height).ok()?;
        let jq = i32::from(quality);
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<Option<Vec<u8>>> {
                let Ok(jrgba) = env.byte_array_from_slice(rgba_bytes) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let result = env.call_static_method(
                    &self.extractor_class,
                    WEBP_ENCODE_METHOD_NAME,
                    &WEBP_ENCODE_METHOD_SIG,
                    &[
                        JValue::Int(jw),
                        JValue::Int(jh),
                        JValue::Object(&jrgba),
                        JValue::Int(jq),
                    ],
                );
                if env.exception_check() {
                    env.exception_clear();
                    return Ok(None);
                }
                let Ok(JValueOwned::Object(obj)) = result else {
                    return Ok(None);
                };
                if obj.is_null() {
                    return Ok(None);
                }
                let Ok(array) = env.cast_local::<JByteArray>(obj) else {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return Ok(None);
                };
                let encoded = env.convert_byte_array(&array);
                if env.exception_check() {
                    env.exception_clear();
                    return Ok(None);
                }
                Ok(encoded.ok())
            })
            .ok()
            .flatten()
    }
}

pub(crate) fn register_from_env(env: &mut Env<'_>) {
    if VIDEO_PROVIDER.get().is_some() && THUMBNAIL_ENCODER.get().is_some() {
        return;
    }
    let Ok(vm) = env.get_java_vm() else {
        return;
    };
    let Ok(vm_encoder) = env.get_java_vm() else {
        return;
    };
    let Ok(class) = env.find_class(EXTRACTOR_CLASS_NAME) else {
        if env.exception_check() {
            env.exception_clear();
        }
        return;
    };
    let Ok(extractor_class) = env.new_global_ref(&class) else {
        if env.exception_check() {
            env.exception_clear();
        }
        return;
    };
    let Ok(encoder_class) = env.new_global_ref(class) else {
        if env.exception_check() {
            env.exception_clear();
        }
        return;
    };
    let provider: Arc<dyn VideoThumbnailProvider> = Arc::new(JniVideoThumbnailProvider {
        vm,
        extractor_class,
    });
    let _ = VIDEO_PROVIDER.set(provider);
    let encoder: Arc<dyn ThumbnailEncoderProvider> = Arc::new(JniThumbnailEncoderProvider {
        vm: vm_encoder,
        extractor_class: encoder_class,
    });
    let _ = THUMBNAIL_ENCODER.set(encoder);
}

pub(crate) fn current_provider() -> Option<Arc<dyn VideoThumbnailProvider>> {
    VIDEO_PROVIDER.get().cloned()
}

pub(crate) fn current_thumbnail_encoder() -> Option<Arc<dyn ThumbnailEncoderProvider>> {
    THUMBNAIL_ENCODER.get().cloned()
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

pub(crate) fn parse_audio_bitrate_kbps(raw_kbps: i64) -> Option<AudioDetails> {
    let kbps = u32::try_from(raw_kbps).ok().filter(|&v| v > 0)?;
    Some(AudioDetails {
        bitrate_kbps: Some(kbps),
    })
}

pub(crate) fn parse_packed_video_metadata(values: &[i64]) -> Option<VideoDetails> {
    let raw_w = *values.first()?;
    let raw_h = *values.get(1)?;
    let raw_dur = *values.get(2)?;
    let dimensions = match (u32::try_from(raw_w).ok(), u32::try_from(raw_h).ok()) {
        (Some(width), Some(height)) if width > 0 && height > 0 => {
            Some(ImageDimensions { width, height })
        }
        _ => None,
    };
    let duration_ms = u64::try_from(raw_dur).ok().filter(|&ms| ms > 0);
    (dimensions.is_some() || duration_ms.is_some()).then_some(VideoDetails {
        dimensions,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        parse_audio_bitrate_kbps, parse_packed_video_metadata, parse_packed_video_thumbnail,
    };
    use zeex_core::{AudioDetails, ImageDimensions, VideoDetails};

    #[test]
    fn parses_audio_bitrate_kbps_and_rejects_non_positive_values() {
        assert_eq!(
            parse_audio_bitrate_kbps(320),
            Some(AudioDetails {
                bitrate_kbps: Some(320),
            })
        );
        assert_eq!(parse_audio_bitrate_kbps(0), None);
        assert_eq!(parse_audio_bitrate_kbps(-1), None);
    }

    #[test]
    fn parses_packed_video_metadata_and_handles_missing_fields() {
        assert_eq!(
            parse_packed_video_metadata(&[1080, 1920, 42_000]),
            Some(VideoDetails {
                dimensions: Some(ImageDimensions {
                    width: 1080,
                    height: 1920,
                }),
                duration_ms: Some(42_000),
            })
        );
        assert_eq!(
            parse_packed_video_metadata(&[0, 0, 5_000]),
            Some(VideoDetails {
                dimensions: None,
                duration_ms: Some(5_000),
            })
        );
        assert_eq!(
            parse_packed_video_metadata(&[1920, 1080, -1]),
            Some(VideoDetails {
                dimensions: Some(ImageDimensions {
                    width: 1920,
                    height: 1080,
                }),
                duration_ms: None,
            })
        );
        assert_eq!(
            parse_packed_video_metadata(&[1920, 1080, 0]),
            Some(VideoDetails {
                dimensions: Some(ImageDimensions {
                    width: 1920,
                    height: 1080,
                }),
                duration_ms: None,
            })
        );
        assert_eq!(parse_packed_video_metadata(&[0, 0, 0]), None);
        assert_eq!(parse_packed_video_metadata(&[0, 0, -1]), None);
        assert_eq!(parse_packed_video_metadata(&[1920]), None);
    }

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
