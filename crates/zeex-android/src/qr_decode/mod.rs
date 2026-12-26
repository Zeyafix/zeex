mod detect;
mod frame;
mod matrix;
mod payload;
mod reed_solomon;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

pub(crate) use frame::GrayscaleFrame;

use frame::BinaryImage;
use matrix::VersionTable;

pub(crate) fn decode_grayscale(frame: GrayscaleFrame<'_>) -> Option<String> {
    if !frame.is_valid() {
        return None;
    }
    let integral = frame::build_integral(&frame);
    let adaptive_window = frame::adaptive_window(&frame);

    let first_pass = BinaryImage::from_adaptive(&frame, &integral, adaptive_window, 12);
    if let Some(text) = decode_binary(&first_pass, 2) {
        return Some(text);
    }
    let denoised_first = first_pass.denoise_3x3();
    if let Some(text) = decode_binary(&denoised_first, 1) {
        return Some(text);
    }

    let low_contrast_pass = BinaryImage::from_adaptive(&frame, &integral, adaptive_window, 5);
    if let Some(text) = decode_binary(&low_contrast_pass, 1) {
        return Some(text);
    }
    let denoised_low = low_contrast_pass.denoise_3x3();
    if let Some(text) = decode_binary(&denoised_low, 1) {
        return Some(text);
    }

    let otsu_pass = BinaryImage::from_otsu(&frame);
    decode_binary(&otsu_pass, 1)
}

fn decode_binary(image: &BinaryImage, initial_step: usize) -> Option<String> {
    detect::decode_binary_with(image, initial_step, &mut decode_matrix)
}

fn decode_matrix(grid: &[bool], spec: VersionTable) -> Option<String> {
    let (ecc, codewords) = matrix::extract_codewords(grid, spec)?;
    let data = reed_solomon::deinterleave_and_correct(&codewords, spec.blocks(ecc))?;
    payload::decode_payload(&data, spec.version)
}
