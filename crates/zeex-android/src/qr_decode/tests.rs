use qrcodegen::QrCodeEcc;

use super::matrix::{extract_codewords, version_spec};
use super::payload::decode_payload;
use super::reed_solomon::deinterleave_and_correct;
use super::test_support::{
    RenderSpec, encode_cli_qr, encode_windows_style_qr, encode_with_mask, qr_to_module_grid,
    render_qr_grayscale, render_transformed,
};
use super::{GrayscaleFrame, decode_grayscale, decode_matrix};

#[test]
fn decodes_windows_and_cli_pairing_payloads_across_rotations_skew_and_noise() {
    let payload = "zeex-pair://v1?challenge=qr-0123456789abcdef0123456789abcdef&nonce=fedcba9876543210fedcba9876543210";
    let cli_qr = encode_cli_qr(payload);
    let win_qr = encode_windows_style_qr(payload);
    assert!(cli_qr.is_some());
    assert!(win_qr.is_some());

    for qr in [cli_qr, win_qr].into_iter().flatten() {
        let (w, h, stride, pixels) = render_qr_grayscale(&qr, 6, 4, 32);
        let decoded = decode_grayscale(GrayscaleFrame {
            width: w,
            height: h,
            row_stride: stride,
            pixels: &pixels,
        });
        assert_eq!(decoded.as_deref(), Some(payload));

        for angle_deg in [0.0, 17.0, 90.0, 143.0, 180.0, 270.0, 325.0] {
            let frame = render_transformed(
                &qr,
                RenderSpec {
                    out_w: 480,
                    out_h: 480,
                    angle_deg,
                    persp_x: 0.0,
                    persp_y: 0.0,
                    lighting_gradient: false,
                    noise_seed: 0,
                },
            );
            let result = decode_grayscale(GrayscaleFrame {
                width: 480,
                height: 480,
                row_stride: 480,
                pixels: &frame,
            });
            assert_eq!(result.as_deref(), Some(payload), "angle={angle_deg}");
        }

        let skewed = render_transformed(
            &qr,
            RenderSpec {
                out_w: 560,
                out_h: 480,
                angle_deg: 14.0,
                persp_x: 0.24,
                persp_y: -0.18,
                lighting_gradient: true,
                noise_seed: 0x5eed_cafe,
            },
        );
        let decoded_skew = decode_grayscale(GrayscaleFrame {
            width: 560,
            height: 480,
            row_stride: 560,
            pixels: &skewed,
        });
        assert_eq!(decoded_skew.as_deref(), Some(payload));
    }
}

#[test]
fn decodes_all_ecc_levels_masks_and_versions_up_to_ten() {
    for mask in 0_u8..8 {
        for ecc in [
            QrCodeEcc::Low,
            QrCodeEcc::Medium,
            QrCodeEcc::Quartile,
            QrCodeEcc::High,
        ] {
            let text = format!("zeex-pair://v1?challenge=qr-mask{mask}&nonce=0123456789abcdef");
            let qr = encode_with_mask(&text, ecc, mask);
            assert!(qr.is_some());
            if let Some(code) = qr {
                let (w, h, stride, pixels) = render_qr_grayscale(&code, 5, 4, 16);
                let decoded = decode_grayscale(GrayscaleFrame {
                    width: w,
                    height: h,
                    row_stride: stride,
                    pixels: &pixels,
                });
                assert_eq!(decoded.as_deref(), Some(text.as_str()));
            }
        }
    }

    for len in [8_usize, 24, 42, 60, 82, 104, 120, 150, 178, 210] {
        let text: String = (0..len)
            .map(|i| char::from(b'a' + u8::try_from(i % 26).unwrap_or(0)))
            .collect();
        let qr = encode_cli_qr(&text);
        assert!(qr.is_some());
        if let Some(code) = qr {
            let (w, h, stride, pixels) = render_qr_grayscale(&code, 5, 4, 0);
            let decoded = decode_grayscale(GrayscaleFrame {
                width: w,
                height: h,
                row_stride: stride,
                pixels: &pixels,
            });
            assert_eq!(decoded.as_deref(), Some(text.as_str()), "len={len}");
        }
    }

    let numeric = "123456789012345678901234";
    let alpha = "HTTPS://ZEEX.LOCAL:8443/PAIR";
    for text in [numeric, alpha] {
        let qr = encode_cli_qr(text);
        assert!(qr.is_some());
        if let Some(code) = qr {
            let (w, h, stride, pixels) = render_qr_grayscale(&code, 6, 4, 8);
            assert_eq!(
                decode_grayscale(GrayscaleFrame {
                    width: w,
                    height: h,
                    row_stride: stride,
                    pixels: &pixels,
                })
                .as_deref(),
                Some(text)
            );
        }
    }
}

#[test]
fn reed_solomon_recovers_corrupted_codewords_and_rejects_blank_or_invalid_frames() {
    let payload = "zeex-pair://v1?challenge=qr-aaaa1111bbbb2222cccc3333dddd4444&nonce=99998888777766665555444433332222";
    let qr = encode_cli_qr(payload);
    assert!(qr.is_some());
    if let Some(code) = qr {
        let (size, mut grid) = qr_to_module_grid(&code);
        for offset in 0..18 {
            let idx = (14 + offset) * size + (14 + (offset % 5));
            if let Some(slot) = grid.get_mut(idx) {
                *slot = !*slot;
            }
        }
        let version = u8::try_from((size - 17) / 4).unwrap_or(1);
        let spec = version_spec(version);
        assert!(spec.is_some());
        if let Some(table) = spec {
            assert_eq!(decode_matrix(&grid, table).as_deref(), Some(payload));
        }
    }

    let blank = vec![240_u8; 320 * 240];
    assert!(
        decode_grayscale(GrayscaleFrame {
            width: 320,
            height: 240,
            row_stride: 320,
            pixels: &blank,
        })
        .is_none()
    );
    assert!(
        decode_grayscale(GrayscaleFrame {
            width: 320,
            height: 240,
            row_stride: 350,
            pixels: &blank,
        })
        .is_none()
    );
}

#[test]
fn frame_validation_rejects_dimension_and_stride_bounds() {
    let tiny = vec![240_u8; 20 * 20];
    assert!(
        decode_grayscale(GrayscaleFrame {
            width: 20,
            height: 20,
            row_stride: 20,
            pixels: &tiny,
        })
        .is_none()
    );

    let small = vec![240_u8; 64];
    assert!(
        decode_grayscale(GrayscaleFrame {
            width: 4097,
            height: 64,
            row_stride: 4097,
            pixels: &small,
        })
        .is_none()
    );
    assert!(
        decode_grayscale(GrayscaleFrame {
            width: 64,
            height: 4097,
            row_stride: 64,
            pixels: &small,
        })
        .is_none()
    );
    assert!(
        decode_grayscale(GrayscaleFrame {
            width: 32,
            height: 32,
            row_stride: 31,
            pixels: &vec![240_u8; 32 * 32],
        })
        .is_none()
    );
}

#[test]
fn matrix_reed_solomon_and_payload_stages_preserve_boundaries() {
    let payload = "zeex-pair://v1?challenge=qr-stage-boundary&nonce=abcdef0123456789";
    let qr = encode_cli_qr(payload);
    assert!(qr.is_some());
    if let Some(code) = qr {
        let (size, grid) = qr_to_module_grid(&code);
        let version = u8::try_from((size - 17) / 4).unwrap_or(1);
        let spec = version_spec(version);
        assert!(spec.is_some());
        if let Some(table) = spec {
            let extracted = extract_codewords(&grid, table);
            assert!(extracted.is_some());
            if let Some((ecc, mut codewords)) = extracted {
                let corrected = deinterleave_and_correct(&codewords, table.blocks(ecc));
                assert!(corrected.is_some());
                if let Some(data) = corrected {
                    assert_eq!(
                        decode_payload(&data, table.version).as_deref(),
                        Some(payload)
                    );
                }
                for byte in &mut codewords {
                    *byte ^= 0xff;
                }
                assert!(deinterleave_and_correct(&codewords, table.blocks(ecc)).is_none());
            }
        }
    }
}

#[test]
fn payload_stage_handles_eci_and_rejects_invalid_utf8_or_mode() {
    let eci_utf8_ok = [0x71_u8, 0xa4, 0x02, 0x6f, 0x6b, 0x00];
    assert_eq!(decode_payload(&eci_utf8_ok, 1).as_deref(), Some("ok"));

    let invalid_utf8 = [0x40_u8, 0x2f, 0xff, 0xe0];
    assert!(decode_payload(&invalid_utf8, 1).is_none());

    let unsupported_mode = [0x80_u8, 0x00];
    assert!(decode_payload(&unsupported_mode, 1).is_none());
}
