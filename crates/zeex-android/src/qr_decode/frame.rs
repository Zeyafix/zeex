#[derive(Debug, Clone, Copy)]
pub(crate) struct GrayscaleFrame<'a> {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) row_stride: usize,
    pub(crate) pixels: &'a [u8],
}

impl GrayscaleFrame<'_> {
    pub(super) fn is_valid(&self) -> bool {
        if self.width < 21
            || self.height < 21
            || self.width > 4096
            || self.height > 4096
            || self.row_stride < self.width
        {
            return false;
        }
        let Some(last_row_offset) = self
            .height
            .saturating_sub(1)
            .checked_mul(self.row_stride)
            .and_then(|offset| offset.checked_add(self.width))
        else {
            return false;
        };
        self.pixels.len() >= last_row_offset
    }

    fn pixel(&self, x: usize, y: usize) -> u8 {
        self.pixels
            .get(y.saturating_mul(self.row_stride).saturating_add(x))
            .copied()
            .unwrap_or(255)
    }
}

pub(super) struct BinaryImage {
    width: usize,
    height: usize,
    bits: Vec<u8>,
}

impl BinaryImage {
    #[inline]
    pub(super) const fn width(&self) -> usize {
        self.width
    }

    #[inline]
    pub(super) const fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub(super) fn row(&self, y: usize) -> &[u8] {
        let start = y.saturating_mul(self.width);
        let end = start.saturating_add(self.width);
        self.bits.get(start..end).unwrap_or(&[])
    }

    pub(super) fn from_adaptive(
        frame: &GrayscaleFrame<'_>,
        integral: &[u64],
        window: usize,
        offset_pct: u64,
    ) -> Self {
        let width = frame.width;
        let height = frame.height;
        let stride = width + 1;
        let half = window / 2;
        let scale = 100_u64.saturating_sub(offset_pct);
        let mut pixels = vec![0_u8; width * height];

        for y in 0..height {
            let y0 = y.saturating_sub(half);
            let y1 = (y + half + 1).min(height);
            let row0 = y0 * stride;
            let row1 = y1 * stride;
            let dst_row = y * width;
            for x in 0..width {
                let x0 = x.saturating_sub(half);
                let x1 = (x + half + 1).min(width);
                let sum = integral.get(row1 + x1).copied().unwrap_or(0)
                    + integral.get(row0 + x0).copied().unwrap_or(0)
                    - integral.get(row0 + x1).copied().unwrap_or(0)
                    - integral.get(row1 + x0).copied().unwrap_or(0);
                let area = u64::try_from((x1 - x0) * (y1 - y0)).unwrap_or(1);
                let value = u64::from(frame.pixel(x, y));
                if value * area * 100 < sum * scale
                    && let Some(slot) = pixels.get_mut(dst_row + x)
                {
                    *slot = 1;
                }
            }
        }

        Self {
            width,
            height,
            bits: pixels,
        }
    }

    pub(super) fn from_otsu(frame: &GrayscaleFrame<'_>) -> Self {
        let mut hist = [0_u64; 256];
        for y in 0..frame.height {
            for x in 0..frame.width {
                let value = usize::from(frame.pixel(x, y));
                if let Some(slot) = hist.get_mut(value) {
                    *slot += 1;
                }
            }
        }
        let total = u64::try_from(frame.width * frame.height).unwrap_or(1);
        let mut sum_all = 0_u64;
        for (level, &count) in hist.iter().enumerate() {
            sum_all += u64::try_from(level).unwrap_or(0) * count;
        }
        let mut dark_weight = 0_u64;
        let mut dark_sum = 0_u64;
        let mut best_variance = -1.0_f64;
        let mut threshold = 128_u8;
        for (level, &count) in hist.iter().enumerate() {
            dark_weight += count;
            if dark_weight == 0 {
                continue;
            }
            let light_weight = total.saturating_sub(dark_weight);
            if light_weight == 0 {
                break;
            }
            dark_sum += u64::try_from(level).unwrap_or(0) * count;
            let dark_mean = u64_to_f64(dark_sum) / u64_to_f64(dark_weight);
            let light_mean =
                u64_to_f64(sum_all.saturating_sub(dark_sum)) / u64_to_f64(light_weight);
            let diff = dark_mean - light_mean;
            let variance = u64_to_f64(dark_weight) * u64_to_f64(light_weight) * diff * diff;
            if variance > best_variance {
                best_variance = variance;
                threshold = u8::try_from(level).unwrap_or(128);
            }
        }

        let mut bits = vec![0_u8; frame.width * frame.height];
        for y in 0..frame.height {
            let dst_row = y * frame.width;
            for x in 0..frame.width {
                if frame.pixel(x, y) <= threshold
                    && let Some(slot) = bits.get_mut(dst_row + x)
                {
                    *slot = 1;
                }
            }
        }
        Self {
            width: frame.width,
            height: frame.height,
            bits,
        }
    }

    #[inline]
    pub(super) fn is_dark(&self, x: isize, y: isize) -> bool {
        if x < 0 || y < 0 {
            return false;
        }
        let (Ok(ux), Ok(uy)) = (usize::try_from(x), usize::try_from(y)) else {
            return false;
        };
        if ux >= self.width || uy >= self.height {
            return false;
        }
        self.bits
            .get(uy.saturating_mul(self.width).saturating_add(ux))
            .copied()
            .unwrap_or(0)
            != 0
    }

    #[inline]
    pub(super) fn is_dark_f64(&self, fx: f64, fy: f64) -> bool {
        if !fx.is_finite() || !fy.is_finite() {
            return false;
        }
        let ix = f64_to_isize(fx.floor());
        let iy = f64_to_isize(fy.floor());
        self.is_dark(ix, iy)
    }

    pub(super) fn denoise_3x3(&self) -> Self {
        let mut out = self.bits.clone();
        if self.width < 3 || self.height < 3 {
            return Self {
                width: self.width,
                height: self.height,
                bits: out,
            };
        }
        for y in 1..(self.height - 1) {
            let row_prev = (y - 1) * self.width;
            let row_cur = y * self.width;
            let row_next = (y + 1) * self.width;
            for x in 1..(self.width - 1) {
                let sum = self.bits.get(row_prev + x - 1).copied().unwrap_or(0)
                    + self.bits.get(row_prev + x).copied().unwrap_or(0)
                    + self.bits.get(row_prev + x + 1).copied().unwrap_or(0)
                    + self.bits.get(row_cur + x - 1).copied().unwrap_or(0)
                    + self.bits.get(row_cur + x).copied().unwrap_or(0)
                    + self.bits.get(row_cur + x + 1).copied().unwrap_or(0)
                    + self.bits.get(row_next + x - 1).copied().unwrap_or(0)
                    + self.bits.get(row_next + x).copied().unwrap_or(0)
                    + self.bits.get(row_next + x + 1).copied().unwrap_or(0);
                if let Some(slot) = out.get_mut(row_cur + x) {
                    *slot = u8::from(sum >= 5);
                }
            }
        }
        Self {
            width: self.width,
            height: self.height,
            bits: out,
        }
    }
}

pub(super) fn build_integral(frame: &GrayscaleFrame<'_>) -> Vec<u64> {
    let stride = frame.width + 1;
    let mut integral = vec![0_u64; stride * (frame.height + 1)];
    for y in 0..frame.height {
        let mut row_sum = 0_u64;
        let prev_row = y * stride;
        let cur_row = (y + 1) * stride;
        for x in 0..frame.width {
            row_sum += u64::from(frame.pixel(x, y));
            let above = integral.get(prev_row + x + 1).copied().unwrap_or(0);
            if let Some(slot) = integral.get_mut(cur_row + x + 1) {
                *slot = above + row_sum;
            }
        }
    }
    integral
}

pub(super) fn adaptive_window(frame: &GrayscaleFrame<'_>) -> usize {
    let min_side = frame.width.min(frame.height);
    (min_side / 5).clamp(21, 129) | 1
}

#[inline]
#[allow(clippy::cast_precision_loss)]
pub(super) const fn usize_to_f64(value: usize) -> f64 {
    value as f64
}

#[inline]
#[allow(clippy::cast_precision_loss)]
const fn u64_to_f64(value: u64) -> f64 {
    value as f64
}

#[inline]
#[allow(clippy::cast_possible_truncation)]
pub(super) const fn f64_to_isize(value: f64) -> isize {
    value as isize
}
