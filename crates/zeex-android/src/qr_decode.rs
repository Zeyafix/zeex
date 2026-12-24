#[derive(Debug, Clone, Copy)]
pub(crate) struct GrayscaleFrame<'a> {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) row_stride: usize,
    pub(crate) pixels: &'a [u8],
}

impl GrayscaleFrame<'_> {
    fn is_valid(&self) -> bool {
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

struct BinaryImage {
    width: usize,
    height: usize,
    bits: Vec<u8>,
}

impl BinaryImage {
    fn from_adaptive(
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

    fn from_otsu(frame: &GrayscaleFrame<'_>) -> Self {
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

    fn is_dark(&self, x: isize, y: isize) -> bool {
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

    fn is_dark_f64(&self, fx: f64, fy: f64) -> bool {
        if !fx.is_finite() || !fy.is_finite() {
            return false;
        }
        let ix = f64_to_isize(fx.floor());
        let iy = f64_to_isize(fy.floor());
        self.is_dark(ix, iy)
    }

    fn denoise_3x3(&self) -> Self {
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

#[derive(Debug, Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
}

impl Point {
    const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y)
    }

    fn scale(self, factor: f64) -> Self {
        Self::new(self.x * factor, self.y * factor)
    }

    fn norm(self) -> f64 {
        self.x.hypot(self.y)
    }

    fn dist(self, other: Self) -> f64 {
        self.sub(other).norm()
    }

    fn dot(self, other: Self) -> f64 {
        self.x.mul_add(other.x, self.y * other.y)
    }

    fn cross(self, other: Self) -> f64 {
        self.x.mul_add(other.y, -(self.y * other.x))
    }
}

#[derive(Debug, Clone, Copy)]
struct FinderCluster {
    center: Point,
    module_size: f64,
    hits: u32,
}

#[derive(Debug, Clone, Copy)]
struct Homography {
    coeffs: [f64; 9],
}

impl Homography {
    fn map(&self, u: f64, v: f64) -> Option<Point> {
        let den = self.coeffs[6].mul_add(u, self.coeffs[7].mul_add(v, self.coeffs[8]));
        if den.abs() < 1e-9 {
            return None;
        }
        let x = self.coeffs[0].mul_add(u, self.coeffs[1].mul_add(v, self.coeffs[2])) / den;
        let y = self.coeffs[3].mul_add(u, self.coeffs[4].mul_add(v, self.coeffs[5])) / den;
        Some(Point::new(x, y))
    }

    fn from_quad(src: [Point; 4], dst: [Point; 4]) -> Option<Self> {
        let mut matrix = [[0.0_f64; 9]; 8];
        for idx in 0..4 {
            let s = src.get(idx)?;
            let d = dst.get(idx)?;
            let row_x = matrix.get_mut(idx * 2)?;
            *row_x = [s.x, s.y, 1.0, 0.0, 0.0, 0.0, -d.x * s.x, -d.x * s.y, d.x];
            let row_y = matrix.get_mut(idx * 2 + 1)?;
            *row_y = [0.0, 0.0, 0.0, s.x, s.y, 1.0, -d.y * s.x, -d.y * s.y, d.y];
        }

        for pivot in 0..8 {
            let mut max_row = pivot;
            let mut max_val = matrix
                .get(pivot)
                .and_then(|row| row.get(pivot))
                .copied()
                .unwrap_or(0.0)
                .abs();
            for row_idx in (pivot + 1)..8 {
                let candidate = matrix
                    .get(row_idx)
                    .and_then(|row| row.get(pivot))
                    .copied()
                    .unwrap_or(0.0)
                    .abs();
                if candidate > max_val {
                    max_val = candidate;
                    max_row = row_idx;
                }
            }
            if max_val < 1e-11 {
                return None;
            }
            matrix.swap(pivot, max_row);
            let pivot_row = *matrix.get(pivot)?;
            let pivot_val = *pivot_row.get(pivot)?;
            for row_idx in 0..8 {
                if row_idx == pivot {
                    continue;
                }
                let factor = matrix
                    .get(row_idx)
                    .and_then(|row| row.get(pivot))
                    .copied()
                    .unwrap_or(0.0)
                    / pivot_val;
                if let Some(target_row) = matrix.get_mut(row_idx) {
                    for col in pivot..9 {
                        let p_val = pivot_row.get(col).copied().unwrap_or(0.0);
                        if let Some(slot) = target_row.get_mut(col) {
                            *slot -= factor * p_val;
                        }
                    }
                }
            }
        }

        let mut coeffs = [0.0_f64; 9];
        for idx in 0..8 {
            let row = matrix.get(idx)?;
            let diag = *row.get(idx)?;
            let rhs = *row.get(8)?;
            if let Some(slot) = coeffs.get_mut(idx) {
                *slot = rhs / diag;
            }
        }
        coeffs[8] = 1.0;
        Some(Self { coeffs })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EccLevel {
    Low,
    Medium,
    Quartile,
    High,
}

#[derive(Debug, Clone, Copy)]
struct BlockSpec {
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
}

impl BlockSpec {
    const fn total_data(self) -> usize {
        self.g1_blocks * self.g1_data + self.g2_blocks * self.g2_data
    }

    const fn total_codewords(self) -> usize {
        self.total_data() + (self.g1_blocks + self.g2_blocks) * self.ec_per_block
    }
}

#[derive(Debug, Clone, Copy)]
struct VersionTable {
    version: u8,
    alignments: &'static [usize],
    low: BlockSpec,
    medium: BlockSpec,
    quartile: BlockSpec,
    high: BlockSpec,
}

impl VersionTable {
    const fn dim(self) -> usize {
        17 + 4 * self.version as usize
    }

    const fn blocks(self, ecc: EccLevel) -> BlockSpec {
        match ecc {
            EccLevel::Low => self.low,
            EccLevel::Medium => self.medium,
            EccLevel::Quartile => self.quartile,
            EccLevel::High => self.high,
        }
    }
}

const fn bspec(
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
) -> BlockSpec {
    BlockSpec {
        ec_per_block,
        g1_blocks,
        g1_data,
        g2_blocks,
        g2_data,
    }
}

const VERSIONS: [VersionTable; 14] = [
    VersionTable {
        version: 1,
        alignments: &[],
        low: bspec(7, 1, 19, 0, 0),
        medium: bspec(10, 1, 16, 0, 0),
        quartile: bspec(13, 1, 13, 0, 0),
        high: bspec(17, 1, 9, 0, 0),
    },
    VersionTable {
        version: 2,
        alignments: &[6, 18],
        low: bspec(10, 1, 34, 0, 0),
        medium: bspec(16, 1, 28, 0, 0),
        quartile: bspec(22, 1, 22, 0, 0),
        high: bspec(28, 1, 16, 0, 0),
    },
    VersionTable {
        version: 3,
        alignments: &[6, 22],
        low: bspec(15, 1, 55, 0, 0),
        medium: bspec(26, 1, 44, 0, 0),
        quartile: bspec(18, 2, 17, 0, 0),
        high: bspec(22, 2, 13, 0, 0),
    },
    VersionTable {
        version: 4,
        alignments: &[6, 26],
        low: bspec(20, 1, 80, 0, 0),
        medium: bspec(18, 2, 32, 0, 0),
        quartile: bspec(26, 2, 24, 0, 0),
        high: bspec(16, 4, 9, 0, 0),
    },
    VersionTable {
        version: 5,
        alignments: &[6, 30],
        low: bspec(26, 1, 108, 0, 0),
        medium: bspec(24, 2, 43, 0, 0),
        quartile: bspec(18, 2, 15, 2, 16),
        high: bspec(22, 2, 11, 2, 12),
    },
    VersionTable {
        version: 6,
        alignments: &[6, 34],
        low: bspec(18, 2, 68, 0, 0),
        medium: bspec(16, 4, 27, 0, 0),
        quartile: bspec(24, 4, 19, 0, 0),
        high: bspec(28, 4, 15, 0, 0),
    },
    VersionTable {
        version: 7,
        alignments: &[6, 22, 38],
        low: bspec(20, 2, 78, 0, 0),
        medium: bspec(18, 4, 31, 0, 0),
        quartile: bspec(18, 2, 14, 4, 15),
        high: bspec(26, 4, 13, 1, 14),
    },
    VersionTable {
        version: 8,
        alignments: &[6, 24, 42],
        low: bspec(24, 2, 97, 0, 0),
        medium: bspec(22, 2, 38, 2, 39),
        quartile: bspec(22, 4, 18, 2, 19),
        high: bspec(26, 4, 14, 2, 15),
    },
    VersionTable {
        version: 9,
        alignments: &[6, 26, 46],
        low: bspec(30, 2, 116, 0, 0),
        medium: bspec(22, 3, 36, 2, 37),
        quartile: bspec(20, 4, 16, 4, 17),
        high: bspec(24, 4, 12, 4, 13),
    },
    VersionTable {
        version: 10,
        alignments: &[6, 28, 50],
        low: bspec(18, 2, 68, 2, 69),
        medium: bspec(26, 4, 43, 1, 44),
        quartile: bspec(24, 6, 19, 2, 20),
        high: bspec(28, 6, 15, 2, 16),
    },
    VersionTable {
        version: 11,
        alignments: &[6, 30, 54],
        low: bspec(20, 4, 81, 0, 0),
        medium: bspec(30, 1, 50, 4, 51),
        quartile: bspec(28, 4, 22, 4, 23),
        high: bspec(24, 3, 12, 8, 13),
    },
    VersionTable {
        version: 12,
        alignments: &[6, 32, 58],
        low: bspec(24, 2, 92, 2, 93),
        medium: bspec(22, 6, 36, 2, 37),
        quartile: bspec(26, 4, 20, 6, 21),
        high: bspec(28, 7, 14, 4, 15),
    },
    VersionTable {
        version: 13,
        alignments: &[6, 34, 62],
        low: bspec(26, 4, 107, 0, 0),
        medium: bspec(22, 8, 37, 1, 38),
        quartile: bspec(24, 8, 20, 4, 21),
        high: bspec(22, 12, 11, 4, 12),
    },
    VersionTable {
        version: 14,
        alignments: &[6, 26, 46, 66],
        low: bspec(30, 3, 115, 1, 116),
        medium: bspec(24, 4, 40, 5, 41),
        quartile: bspec(20, 11, 16, 5, 17),
        high: bspec(24, 11, 12, 5, 13),
    },
];

fn version_spec(version: u8) -> Option<VersionTable> {
    if !(1..=14).contains(&version) {
        return None;
    }
    VERSIONS.get(usize::from(version - 1)).copied()
}

#[allow(clippy::cast_precision_loss)]
const fn usize_to_f64(value: usize) -> f64 {
    value as f64
}

#[allow(clippy::cast_precision_loss)]
const fn u64_to_f64(value: u64) -> f64 {
    value as f64
}

#[allow(clippy::cast_possible_truncation)]
const fn f64_to_isize(value: f64) -> isize {
    value as isize
}

fn build_integral(frame: &GrayscaleFrame<'_>) -> Vec<u64> {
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

pub(crate) fn decode_grayscale(frame: GrayscaleFrame<'_>) -> Option<String> {
    if !frame.is_valid() {
        return None;
    }
    let integral = build_integral(&frame);
    let min_side = frame.width.min(frame.height);
    let adaptive_window = (min_side / 5).clamp(21, 129) | 1;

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
    let step = if image.height < 240 { 1 } else { initial_step };
    let mut clusters = detect_finders(image, step);
    if clusters.len() < 3 && step > 1 {
        clusters = detect_finders(image, 1);
    }
    if clusters.len() < 3 {
        return None;
    }
    let triples = select_finder_triples(&clusters);
    for (top_left, top_right, bottom_left) in triples {
        if let Some(text) = decode_from_triple(image, top_left, top_right, bottom_left) {
            return Some(text);
        }
    }
    None
}

fn finder_ratio_ok(runs: [usize; 5]) -> bool {
    let total: usize = runs.iter().sum();
    if total < 7 {
        return false;
    }
    let unit = usize_to_f64(total) / 7.0;
    let tol = (unit * 0.65).max(1.0);
    let center_tol = (unit * 1.65).max(1.5);
    (usize_to_f64(runs[0]) - unit).abs() <= tol
        && (usize_to_f64(runs[1]) - unit).abs() <= tol
        && (usize_to_f64(runs[2]) - 3.0 * unit).abs() <= center_tol
        && (usize_to_f64(runs[3]) - unit).abs() <= tol
        && (usize_to_f64(runs[4]) - unit).abs() <= tol
}

fn scan_axis_finder(
    image: &BinaryImage,
    start_x: f64,
    start_y: f64,
    dx: f64,
    dy: f64,
    max_run: usize,
) -> Option<(Point, f64)> {
    let step_len = dx.hypot(dy);
    if step_len < 1e-6 {
        return None;
    }
    let ux = dx / step_len;
    let uy = dy / step_len;
    if !image.is_dark_f64(start_x, start_y) {
        return None;
    }

    let walk = |dir: f64| -> Option<[usize; 3]> {
        let mut counts = [0_usize; 3];
        let mut step = 0_usize;
        let expected = [true, false, true];
        for (phase, &want_dark) in expected.iter().enumerate() {
            let mut count = 0_usize;
            while count <= max_run {
                let dist = usize_to_f64(step) * dir;
                let px = dist.mul_add(ux, start_x);
                let py = dist.mul_add(uy, start_y);
                if image.is_dark_f64(px, py) != want_dark {
                    break;
                }
                count += 1;
                step += 1;
            }
            if count == 0 || count > max_run {
                return None;
            }
            if let Some(slot) = counts.get_mut(phase) {
                *slot = count;
            }
        }
        Some(counts)
    };

    let neg = walk(-1.0)?;
    let pos = walk(1.0)?;
    let center_run = neg[0].saturating_add(pos[0]).saturating_sub(1);
    let runs = [neg[2], neg[1], center_run, pos[1], pos[2]];
    if !finder_ratio_ok(runs) {
        return None;
    }
    let total = usize_to_f64(runs.iter().sum::<usize>());
    let neg_center = usize_to_f64(neg[0]) - 0.5;
    let pos_center = usize_to_f64(pos[0]) - 0.5;
    let shift = (pos_center - neg_center) * 0.5;
    let refined = Point::new(shift.mul_add(ux, start_x), shift.mul_add(uy, start_y));
    Some((refined, total / 7.0))
}

fn confirm_finder(
    image: &BinaryImage,
    cx: f64,
    cy: f64,
    horiz_total: usize,
) -> Option<(Point, f64)> {
    let max_run = (horiz_total * 2).max(16);
    let (vert_pt, vert_mod) = scan_axis_finder(image, cx, cy, 0.0, 1.0, max_run)?;
    let (horiz_pt, horiz_mod) = scan_axis_finder(image, vert_pt.x, vert_pt.y, 1.0, 0.0, max_run)?;
    let ratio = horiz_mod / vert_mod.max(0.5);
    if !(0.5..=2.0).contains(&ratio) {
        return None;
    }
    let diag_ok = scan_axis_finder(image, horiz_pt.x, horiz_pt.y, 1.0, 1.0, max_run).is_some()
        || scan_axis_finder(image, horiz_pt.x, horiz_pt.y, 1.0, -1.0, max_run).is_some();
    if !diag_ok {
        return None;
    }
    let mod_size = f64::midpoint(horiz_mod, vert_mod);
    Some((horiz_pt, mod_size))
}

fn add_cluster(clusters: &mut Vec<FinderCluster>, center: Point, module_size: f64) {
    for cluster in clusters.iter_mut() {
        let max_dist = (cluster.module_size.max(module_size) * 2.5).max(4.0);
        let size_ratio = cluster.module_size / module_size.max(0.5);
        if cluster.center.dist(center) <= max_dist && (0.6..=1.65).contains(&size_ratio) {
            let count = f64::from(cluster.hits);
            let next = count + 1.0;
            cluster.center = Point::new(
                cluster.center.x.mul_add(count, center.x) / next,
                cluster.center.y.mul_add(count, center.y) / next,
            );
            cluster.module_size = cluster.module_size.mul_add(count, module_size) / next;
            cluster.hits = cluster.hits.saturating_add(1);
            return;
        }
    }
    clusters.push(FinderCluster {
        center,
        module_size,
        hits: 1,
    });
}

fn detect_finders(image: &BinaryImage, step: usize) -> Vec<FinderCluster> {
    let mut clusters = Vec::new();
    let mut y = 0_usize;
    while y < image.height {
        let mut runs = [0_usize; 5];
        let mut state = 0_usize;
        let row_base = y * image.width;
        for x in 0..image.width {
            let dark = image.bits.get(row_base + x).copied().unwrap_or(0) != 0;
            if dark {
                if state % 2 == 1 {
                    state += 1;
                }
                if let Some(slot) = runs.get_mut(state) {
                    *slot += 1;
                }
            } else if state % 2 == 1 {
                if let Some(slot) = runs.get_mut(state) {
                    *slot += 1;
                }
            } else if state == 4 {
                if finder_ratio_ok(runs) {
                    let total: usize = runs.iter().sum();
                    let cx = usize_to_f64(x - runs[4] - runs[3]) - usize_to_f64(runs[2]) * 0.5;
                    let cy = usize_to_f64(y) + 0.5;
                    if let Some((pt, mod_size)) = confirm_finder(image, cx, cy, total) {
                        add_cluster(&mut clusters, pt, mod_size);
                    }
                    runs = [runs[2], runs[3], runs[4], 1, 0];
                    state = 3;
                } else {
                    runs = [runs[2], runs[3], runs[4], 1, 0];
                    state = 3;
                }
            } else {
                state += 1;
                if let Some(slot) = runs.get_mut(state) {
                    *slot += 1;
                }
            }
        }
        if state == 4 && finder_ratio_ok(runs) {
            let total: usize = runs.iter().sum();
            let cx = usize_to_f64(image.width - runs[4] - runs[3]) - usize_to_f64(runs[2]) * 0.5;
            let cy = usize_to_f64(y) + 0.5;
            if let Some((pt, mod_size)) = confirm_finder(image, cx, cy, total) {
                add_cluster(&mut clusters, pt, mod_size);
            }
        }
        y += step;
    }

    clusters.sort_by_key(|cluster| std::cmp::Reverse(cluster.hits));
    clusters.truncate(12);
    clusters
}

fn select_finder_triples(
    clusters: &[FinderCluster],
) -> Vec<(FinderCluster, FinderCluster, FinderCluster)> {
    let mut scored: Vec<(f64, FinderCluster, FinderCluster, FinderCluster)> = Vec::new();
    let count = clusters.len();
    for i in 0..count {
        for j in (i + 1)..count {
            for k in (j + 1)..count {
                let (Some(&c0), Some(&c1), Some(&c2)) =
                    (clusters.get(i), clusters.get(j), clusters.get(k))
                else {
                    continue;
                };
                let min_mod = c0.module_size.min(c1.module_size).min(c2.module_size);
                let max_mod = c0.module_size.max(c1.module_size).max(c2.module_size);
                if min_mod < 0.5 || max_mod / min_mod > 2.5 {
                    continue;
                }
                let d01 = c0.center.dist(c1.center);
                let d12 = c1.center.dist(c2.center);
                let d20 = c2.center.dist(c0.center);
                let (tl, first, second) = if d12 >= d01 && d12 >= d20 {
                    (c0, c1, c2)
                } else if d20 >= d01 && d20 >= d12 {
                    (c1, c0, c2)
                } else {
                    (c2, c0, c1)
                };
                let vec_a = first.center.sub(tl.center);
                let vec_b = second.center.sub(tl.center);
                let len_a = vec_a.norm();
                let len_b = vec_b.norm();
                if len_a < min_mod * 10.0 || len_b < min_mod * 10.0 {
                    continue;
                }
                let leg_ratio = len_a.min(len_b) / len_a.max(len_b);
                if leg_ratio < 0.55 {
                    continue;
                }
                let cos_angle = vec_a.dot(vec_b) / (len_a * len_b);
                if cos_angle.abs() > 0.55 {
                    continue;
                }
                let (tr, bl) = if vec_a.cross(vec_b) > 0.0 {
                    (first, second)
                } else {
                    (second, first)
                };
                let hit_bonus = f64::from(tl.hits + tr.hits + bl.hits).min(60.0) * 0.02;
                let score = (1.0 - cos_angle.abs()) + leg_ratio + hit_bonus
                    - (max_mod / min_mod - 1.0) * 0.5;
                scored.push((score, tl, tr, bl));
            }
        }
    }
    scored.sort_by(|left, right| right.0.total_cmp(&left.0));
    scored
        .into_iter()
        .take(6)
        .map(|(_, tl, tr, bl)| (tl, tr, bl))
        .collect()
}

fn axis_module_size(image: &BinaryImage, from: Point, to: Point, fallback: f64) -> f64 {
    let dir = to.sub(from);
    let max_run = f64_to_isize((fallback * 10.0).ceil()).max(16);
    let max_run_usize = usize::try_from(max_run).unwrap_or(16);
    let mut sum = 0.0_f64;
    let mut samples = 0_u32;
    if let Some((_, m1)) = scan_axis_finder(image, from.x, from.y, dir.x, dir.y, max_run_usize) {
        sum += m1;
        samples += 1;
    }
    if let Some((_, m2)) = scan_axis_finder(image, to.x, to.y, -dir.x, -dir.y, max_run_usize) {
        sum += m2;
        samples += 1;
    }
    if samples > 0 {
        sum / f64::from(samples)
    } else {
        fallback
    }
}

#[derive(Debug, Clone, Copy)]
struct AlignmentQuery {
    axis_x: Point,
    axis_y: Point,
    mod_size: f64,
    min_run: f64,
    max_run: usize,
}

fn find_alignment_candidates(
    image: &BinaryImage,
    estimate: Point,
    axis_x: Point,
    axis_y: Point,
    mod_size: f64,
    search_modules: f64,
) -> Vec<Point> {
    let radius = f64_to_isize((mod_size * search_modules).ceil()).max(6);
    let est_x = f64_to_isize(estimate.x.round());
    let est_y = f64_to_isize(estimate.y.round());
    let min_x = (est_x - radius).max(2);
    let max_x = (est_x + radius).min(isize::try_from(image.width).unwrap_or(0) - 3);
    let min_y = (est_y - radius).max(2);
    let max_y = (est_y + radius).min(isize::try_from(image.height).unwrap_or(0) - 3);
    if min_x >= max_x || min_y >= max_y {
        return Vec::new();
    }

    let min_run = (mod_size * 0.35).max(0.8);
    let max_run = (mod_size * 2.5).max(4.0);
    let max_run_usize = usize::try_from(f64_to_isize(max_run.ceil())).unwrap_or(8);
    let query = AlignmentQuery {
        axis_x,
        axis_y,
        mod_size,
        min_run,
        max_run: max_run_usize,
    };

    let mut found: Vec<(f64, Point)> = Vec::new();
    let mut y = min_y;
    while y <= max_y {
        let mut x = min_x;
        while x <= max_x {
            if !image.is_dark(x, y) {
                x += 1;
                continue;
            }
            let cx_start = x;
            while x <= max_x && image.is_dark(x, y) {
                x += 1;
            }
            let center_w = usize::try_from(x - cx_start).unwrap_or(0);
            let center_wf = usize_to_f64(center_w);
            if center_wf < min_run || center_wf > max_run {
                continue;
            }
            let cx = usize_to_f64(usize::try_from(cx_start).unwrap_or(0)) + center_wf * 0.5;
            let cy = usize_to_f64(usize::try_from(y).unwrap_or(0)) + 0.5;
            if let Some(refined) = verify_alignment(image, Point::new(cx, cy), query) {
                let duplicate = found
                    .iter()
                    .any(|(_, existing)| existing.dist(refined) < mod_size * 1.2);
                if !duplicate {
                    found.push((refined.dist(estimate), refined));
                }
            }
        }
        y += 1;
    }
    found.sort_by(|left, right| left.0.total_cmp(&right.0));
    found.into_iter().take(12).map(|(_, pt)| pt).collect()
}

fn verify_alignment(image: &BinaryImage, seed: Point, query: AlignmentQuery) -> Option<Point> {
    let check_line = |origin: Point, dir_vec: Point| -> Option<(Point, f64)> {
        let walk = |sign: f64| -> Option<[usize; 3]> {
            let mut counts = [0_usize; 3];
            let mut step = 0_usize;
            for (phase, &want_dark) in [true, false, true].iter().enumerate() {
                let limit = if phase == 2 {
                    query.max_run * 3
                } else {
                    query.max_run
                };
                let mut count = 0_usize;
                while count <= limit {
                    let dist = usize_to_f64(step) * sign;
                    if image.is_dark_f64(
                        dist.mul_add(dir_vec.x, origin.x),
                        dist.mul_add(dir_vec.y, origin.y),
                    ) != want_dark
                    {
                        break;
                    }
                    count += 1;
                    step += 1;
                    if phase == 2 && usize_to_f64(count) >= query.min_run {
                        break;
                    }
                }
                if count == 0 || (phase < 2 && count > query.max_run) {
                    return None;
                }
                if let Some(slot) = counts.get_mut(phase) {
                    *slot = count;
                }
            }
            Some(counts)
        };
        let neg = walk(-1.0)?;
        let pos = walk(1.0)?;
        let center_run = neg[0].saturating_add(pos[0]).saturating_sub(1);
        let inner = [neg[1], center_run, pos[1]];
        let max_run_f = usize_to_f64(query.max_run);
        if inner
            .iter()
            .any(|&run| usize_to_f64(run) < query.min_run || usize_to_f64(run) > max_run_f)
        {
            return None;
        }
        if usize_to_f64(neg[2]) < query.min_run || usize_to_f64(pos[2]) < query.min_run {
            return None;
        }
        let est_mod = usize_to_f64(inner.iter().sum::<usize>()) / 3.0;
        if !(0.45..=2.2).contains(&(est_mod / query.mod_size.max(0.5))) {
            return None;
        }
        let shift = (usize_to_f64(pos[0]) - usize_to_f64(neg[0])) * 0.5;
        Some((
            Point::new(
                shift.mul_add(dir_vec.x, origin.x),
                shift.mul_add(dir_vec.y, origin.y),
            ),
            est_mod,
        ))
    };

    let (mid_pt, mod_y) = check_line(seed, query.axis_y)?;
    let (center, mod_x) = check_line(mid_pt, query.axis_x)?;
    let local_mod = f64::midpoint(mod_x, mod_y);
    let ex = query.axis_x.scale(local_mod);
    let ey = query.axis_y.scale(local_mod);

    let mut ring_matches = 0_u8;
    for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let pt = center.add(ex.scale(dx)).add(ey.scale(dy));
        if !image.is_dark_f64(pt.x, pt.y) {
            ring_matches += 1;
        }
    }
    if ring_matches < 3 {
        return None;
    }

    let mut corner_matches = 0_u8;
    for (dx, dy) in [(-2.0, -2.0), (2.0, -2.0), (-2.0, 2.0), (2.0, 2.0)] {
        let pt = center.add(ex.scale(dx)).add(ey.scale(dy));
        if image.is_dark_f64(pt.x, pt.y) {
            corner_matches += 1;
        }
    }
    if corner_matches < 3 {
        return None;
    }

    Some(center)
}

fn decode_from_triple(
    image: &BinaryImage,
    tl: FinderCluster,
    tr: FinderCluster,
    bl: FinderCluster,
) -> Option<String> {
    let fallback_mod = (tl.module_size + tr.module_size + bl.module_size) / 3.0;
    let mod_x = axis_module_size(image, tl.center, tr.center, fallback_mod);
    let mod_y = axis_module_size(image, tl.center, bl.center, fallback_mod);
    let dist_x = tl.center.dist(tr.center);
    let dist_y = tl.center.dist(bl.center);
    let axis_x = tr.center.sub(tl.center).scale(1.0 / dist_x.max(1.0));
    let axis_y = bl.center.sub(tl.center).scale(1.0 / dist_y.max(1.0));
    let est_dim = f64::midpoint(dist_x / mod_x, dist_y / mod_y) + 7.0;
    let est_ver_raw = ((est_dim - 17.0) / 4.0).round();
    let est_ver = u8::try_from(f64_to_isize(est_ver_raw).clamp(1, 14)).unwrap_or(1);

    let mut candidates = Vec::with_capacity(5);
    candidates.push(est_ver);
    if est_ver > 1 {
        candidates.push(est_ver - 1);
    }
    if est_ver < 14 {
        candidates.push(est_ver + 1);
    }
    if est_ver > 2 {
        candidates.push(est_ver - 2);
    }
    if est_ver < 13 {
        candidates.push(est_ver + 2);
    }

    let avg_mod = f64::midpoint(mod_x, mod_y);
    for version in candidates {
        let Some(spec) = version_spec(version) else {
            continue;
        };
        let dim = spec.dim();
        let dim_f = usize_to_f64(dim);
        let span = dim_f - 7.0;
        let br_affine = tr.center.add(bl.center).sub(tl.center);

        if version >= 2 {
            let step_x = tr.center.sub(tl.center).scale((dim_f - 10.0) / span);
            let step_y = bl.center.sub(tl.center).scale((dim_f - 10.0) / span);
            let est_align = tl.center.add(step_x).add(step_y);
            for radius in [6.0_f64, 16.0_f64] {
                let aligns =
                    find_alignment_candidates(image, est_align, axis_x, axis_y, avg_mod, radius);
                for align in aligns {
                    let src = [
                        Point::new(3.5, 3.5),
                        Point::new(dim_f - 3.5, 3.5),
                        Point::new(3.5, dim_f - 3.5),
                        Point::new(dim_f - 6.5, dim_f - 6.5),
                    ];
                    let dst = [tl.center, tr.center, bl.center, align];
                    if let Some(homography) = Homography::from_quad(src, dst)
                        && let Some(text) = sample_and_decode(image, spec, &homography)
                    {
                        return Some(text);
                    }
                }
            }
        }

        let src_affine = [
            Point::new(3.5, 3.5),
            Point::new(dim_f - 3.5, 3.5),
            Point::new(3.5, dim_f - 3.5),
            Point::new(dim_f - 3.5, dim_f - 3.5),
        ];
        let dst_affine = [tl.center, tr.center, bl.center, br_affine];
        if let Some(homography) = Homography::from_quad(src_affine, dst_affine)
            && let Some(text) = sample_and_decode(image, spec, &homography)
        {
            return Some(text);
        }
    }
    None
}

fn sample_grid(
    image: &BinaryImage,
    dim: usize,
    homography: &Homography,
    multi_point: bool,
) -> Vec<bool> {
    const OFFSETS: [(f64, f64); 5] = [
        (0.5, 0.5),
        (0.32, 0.32),
        (0.68, 0.32),
        (0.32, 0.68),
        (0.68, 0.68),
    ];
    let mut grid = vec![false; dim * dim];
    for row in 0..dim {
        let row_f = usize_to_f64(row);
        for col in 0..dim {
            let col_f = usize_to_f64(col);
            let dark = if multi_point {
                let mut votes = 0_u8;
                for (ox, oy) in OFFSETS {
                    if homography
                        .map(col_f + ox, row_f + oy)
                        .is_some_and(|pt| image.is_dark_f64(pt.x, pt.y))
                    {
                        votes += 1;
                    }
                }
                votes >= 3
            } else {
                homography
                    .map(col_f + 0.5, row_f + 0.5)
                    .is_some_and(|pt| image.is_dark_f64(pt.x, pt.y))
            };
            if let Some(slot) = grid.get_mut(row * dim + col) {
                *slot = dark;
            }
        }
    }
    grid
}

fn sample_and_decode(
    image: &BinaryImage,
    spec: VersionTable,
    homography: &Homography,
) -> Option<String> {
    let dim = spec.dim();
    let multi = sample_grid(image, dim, homography, true);
    if let Some(text) = decode_matrix(&multi, spec) {
        return Some(text);
    }
    let single = sample_grid(image, dim, homography, false);
    decode_matrix(&single, spec)
}

fn format_codeword(data: u16) -> u16 {
    let mut rem = data << 10;
    for bit in (10..15).rev() {
        if ((rem >> bit) & 1) != 0 {
            rem ^= 0x537 << (bit - 10);
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn decode_format_bits(grid: &[bool], dim: usize) -> Option<(EccLevel, u8)> {
    let at = |row: usize, col: usize| -> u16 {
        u16::from(grid.get(row * dim + col).copied().unwrap_or(false))
    };

    let mut copy1 = 0_u16;
    for i in 0..6 {
        copy1 |= at(i, 8) << i;
    }
    copy1 |= at(7, 8) << 6;
    copy1 |= at(8, 8) << 7;
    copy1 |= at(8, 7) << 8;
    for i in 9..15 {
        copy1 |= at(8, 14 - i) << i;
    }

    let mut copy2 = 0_u16;
    for i in 0..8 {
        copy2 |= at(8, dim - 1 - i) << i;
    }
    for i in 8..15 {
        copy2 |= at(dim - 15 + i, 8) << i;
    }

    let mut best_dist = u32::MAX;
    let mut best_data = 0_u16;
    for data in 0_u16..32 {
        let target = format_codeword(data);
        let d1 = (copy1 ^ target).count_ones();
        let d2 = (copy2 ^ target).count_ones();
        let dist = d1.min(d2);
        if dist < best_dist {
            best_dist = dist;
            best_data = data;
        }
    }
    if best_dist > 3 {
        return None;
    }
    let ecc = match (best_data >> 3) & 0b11 {
        0b01 => EccLevel::Low,
        0b00 => EccLevel::Medium,
        0b11 => EccLevel::Quartile,
        _ => EccLevel::High,
    };
    let mask = u8::try_from(best_data & 0b111).ok()?;
    Some((ecc, mask))
}

fn build_function_mask(spec: VersionTable) -> Vec<bool> {
    let dim = spec.dim();
    let mut grid = vec![false; dim * dim];
    let mut set_reserved = |row: usize, col: usize| {
        if row < dim
            && col < dim
            && let Some(slot) = grid.get_mut(row * dim + col)
        {
            *slot = true;
        }
    };

    for idx in 0..dim {
        set_reserved(6, idx);
        set_reserved(idx, 6);
    }

    for r in 0..9 {
        for c in 0..9 {
            set_reserved(r, c);
        }
    }
    for r in 0..9 {
        for c in (dim - 8)..dim {
            set_reserved(r, c);
        }
    }
    for r in (dim - 8)..dim {
        for c in 0..9 {
            set_reserved(r, c);
        }
    }

    let last = spec.alignments.len().saturating_sub(1);
    for (ri, &ar) in spec.alignments.iter().enumerate() {
        for (ci, &ac) in spec.alignments.iter().enumerate() {
            let corner = (ri == 0 && (ci == 0 || ci == last)) || (ri == last && ci == 0);
            if corner {
                continue;
            }
            for dr in 0..5 {
                for dc in 0..5 {
                    set_reserved(ar + dr - 2, ac + dc - 2);
                }
            }
        }
    }

    if spec.version >= 7 {
        for a in 0..6 {
            for b in 0..3 {
                set_reserved(a, dim - 11 + b);
                set_reserved(dim - 11 + b, a);
            }
        }
    }
    grid
}

const fn mask_invert(mask: u8, row: usize, col: usize) -> bool {
    match mask {
        0 => (row + col).is_multiple_of(2),
        1 => row.is_multiple_of(2),
        2 => col.is_multiple_of(3),
        3 => (row + col).is_multiple_of(3),
        4 => ((row / 2) + (col / 3)).is_multiple_of(2),
        5 => ((row * col) % 2) + ((row * col) % 3) == 0,
        6 => (((row * col) % 2) + ((row * col) % 3)).is_multiple_of(2),
        _ => (((row + col) % 2) + ((row * col) % 3)).is_multiple_of(2),
    }
}

fn read_codewords(grid: &[bool], spec: VersionTable, mask: u8) -> Vec<u8> {
    let dim = spec.dim();
    let function = build_function_mask(spec);
    let mut out = Vec::new();
    let mut current = 0_u8;
    let mut bit_count = 0_u8;
    let mut upward = true;
    let mut right = isize::try_from(dim.saturating_sub(1)).unwrap_or(0);

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..dim {
            let row = if upward { dim - 1 - step } else { step };
            for offset in 0_isize..2 {
                let Ok(col) = usize::try_from(right - offset) else {
                    continue;
                };
                let index = row * dim + col;
                if function.get(index).copied().unwrap_or(true) {
                    continue;
                }
                let raw = grid.get(index).copied().unwrap_or(false);
                let bit = raw ^ mask_invert(mask, row, col);
                current = (current << 1) | u8::from(bit);
                bit_count += 1;
                if bit_count == 8 {
                    out.push(current);
                    current = 0;
                    bit_count = 0;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
    out
}

struct Gf256 {
    exp: [u8; 512],
    log: [u8; 256],
}

impl Gf256 {
    fn new() -> Self {
        let mut exp = [0_u8; 512];
        let mut log = [0_u8; 256];
        let mut val = 1_u16;
        for idx in 0..255 {
            let byte = u8::try_from(val).unwrap_or(1);
            if let Some(slot) = exp.get_mut(idx) {
                *slot = byte;
            }
            if let Some(slot) = exp.get_mut(idx + 255) {
                *slot = byte;
            }
            if let Some(slot) = log.get_mut(usize::from(byte)) {
                *slot = u8::try_from(idx).unwrap_or(0);
            }
            val <<= 1;
            if (val & 0x100) != 0 {
                val ^= 0x11d;
            }
        }
        let first = exp.first().copied().unwrap_or(1);
        let second = exp.get(1).copied().unwrap_or(2);
        if let Some(slot) = exp.get_mut(510) {
            *slot = first;
        }
        if let Some(slot) = exp.get_mut(511) {
            *slot = second;
        }
        Self { exp, log }
    }

    fn mul(&self, lhs: u8, rhs: u8) -> u8 {
        if lhs == 0 || rhs == 0 {
            return 0;
        }
        let sum = usize::from(self.log.get(usize::from(lhs)).copied().unwrap_or(0))
            + usize::from(self.log.get(usize::from(rhs)).copied().unwrap_or(0));
        self.exp.get(sum).copied().unwrap_or(0)
    }

    fn inv(&self, val: u8) -> Option<u8> {
        if val == 0 {
            return None;
        }
        let exponent = 255 - usize::from(self.log.get(usize::from(val)).copied().unwrap_or(0));
        self.exp.get(exponent).copied()
    }

    fn pow_alpha(&self, exp_index: usize) -> u8 {
        self.exp.get(exp_index % 255).copied().unwrap_or(1)
    }

    fn eval_poly(&self, coeffs_hi_to_lo: &[u8], x: u8) -> u8 {
        let mut acc = 0_u8;
        for &coeff in coeffs_hi_to_lo {
            acc = self.mul(acc, x) ^ coeff;
        }
        acc
    }

    fn eval_poly_lo_to_hi(&self, coeffs: &[u8], x: u8) -> u8 {
        let mut acc = 0_u8;
        let mut power = 1_u8;
        for &coeff in coeffs {
            acc ^= self.mul(coeff, power);
            power = self.mul(power, x);
        }
        acc
    }
}

fn find_error_locator(gf: &Gf256, syndromes: &[u8]) -> Option<Vec<u8>> {
    let ec_len = syndromes.len();
    let mut locator = vec![1_u8];
    let mut prev_locator = vec![1_u8];
    let mut err_count = 0_usize;
    let mut shift = 1_usize;
    let mut prev_discrepancy = 1_u8;

    for step in 0..ec_len {
        let mut discrepancy = syndromes.get(step).copied().unwrap_or(0);
        for idx in 1..=err_count {
            let l_coeff = locator.get(idx).copied().unwrap_or(0);
            let s_coeff = syndromes.get(step - idx).copied().unwrap_or(0);
            discrepancy ^= gf.mul(l_coeff, s_coeff);
        }
        if discrepancy == 0 {
            shift += 1;
        } else {
            let saved = locator.clone();
            let inv_prev = gf.inv(prev_discrepancy)?;
            let scale = gf.mul(discrepancy, inv_prev);
            if locator.len() < prev_locator.len() + shift {
                locator.resize(prev_locator.len() + shift, 0);
            }
            for (idx, &b_coeff) in prev_locator.iter().enumerate() {
                if let Some(slot) = locator.get_mut(idx + shift) {
                    *slot ^= gf.mul(scale, b_coeff);
                }
            }
            if 2 * err_count <= step {
                err_count = step + 1 - err_count;
                prev_locator = saved;
                prev_discrepancy = discrepancy;
                shift = 1;
            } else {
                shift += 1;
            }
        }
    }

    if err_count == 0 || err_count > ec_len / 2 {
        return None;
    }
    locator.truncate(err_count + 1);
    Some(locator)
}

fn rs_correct(gf: &Gf256, codeword: &mut [u8], ec_len: usize) -> bool {
    let n = codeword.len();
    if n <= ec_len || ec_len == 0 || n > 255 {
        return false;
    }

    let mut syndromes = vec![0_u8; ec_len];
    let mut has_error = false;
    for (idx, slot) in syndromes.iter_mut().enumerate() {
        let s_val = gf.eval_poly(codeword, gf.pow_alpha(idx));
        *slot = s_val;
        if s_val != 0 {
            has_error = true;
        }
    }
    if !has_error {
        return true;
    }

    let Some(locator) = find_error_locator(gf, &syndromes) else {
        return false;
    };
    let err_count = locator.len().saturating_sub(1);

    let mut positions = Vec::with_capacity(err_count);
    for pos in 0..n {
        let inv_x = gf.pow_alpha((255 - (pos % 255)) % 255);
        if gf.eval_poly_lo_to_hi(&locator, inv_x) == 0 {
            positions.push(pos);
        }
    }
    if positions.len() != err_count {
        return false;
    }

    let mut evaluator = vec![0_u8; ec_len];
    for i in 0..ec_len {
        let mut sum = 0_u8;
        for j in 0..=i.min(err_count) {
            let l_val = locator.get(j).copied().unwrap_or(0);
            let s_val = syndromes.get(i - j).copied().unwrap_or(0);
            sum ^= gf.mul(l_val, s_val);
        }
        if let Some(slot) = evaluator.get_mut(i) {
            *slot = sum;
        }
    }

    let mut deriv = vec![0_u8; err_count];
    let mut odd = 1_usize;
    while odd <= err_count {
        if let (Some(&coeff), Some(slot)) = (locator.get(odd), deriv.get_mut(odd - 1)) {
            *slot = coeff;
        }
        odd += 2;
    }

    for pos in positions {
        let x_val = gf.pow_alpha(pos);
        let inv_x = gf.pow_alpha((255 - (pos % 255)) % 255);
        let num = gf.mul(x_val, gf.eval_poly_lo_to_hi(&evaluator, inv_x));
        let den = gf.eval_poly_lo_to_hi(&deriv, inv_x);
        let Some(inv_den) = gf.inv(den) else {
            return false;
        };
        let magnitude = gf.mul(num, inv_den);
        let cw_index = n - 1 - pos;
        if let Some(slot) = codeword.get_mut(cw_index) {
            *slot ^= magnitude;
        }
    }

    (0..ec_len).all(|idx| gf.eval_poly(codeword, gf.pow_alpha(idx)) == 0)
}

fn deinterleave_and_correct(codewords: &[u8], block_spec: BlockSpec) -> Option<Vec<u8>> {
    if codewords.len() < block_spec.total_codewords() {
        return None;
    }
    let total_blocks = block_spec.g1_blocks + block_spec.g2_blocks;
    let mut blocks: Vec<Vec<u8>> = Vec::with_capacity(total_blocks);
    for _ in 0..block_spec.g1_blocks {
        blocks.push(Vec::with_capacity(
            block_spec.g1_data + block_spec.ec_per_block,
        ));
    }
    for _ in 0..block_spec.g2_blocks {
        blocks.push(Vec::with_capacity(
            block_spec.g2_data + block_spec.ec_per_block,
        ));
    }

    let mut cursor = 0_usize;
    let max_data = block_spec.g1_data.max(block_spec.g2_data);
    for data_idx in 0..max_data {
        for (block_idx, block) in blocks.iter_mut().enumerate() {
            let block_data_len = if block_idx < block_spec.g1_blocks {
                block_spec.g1_data
            } else {
                block_spec.g2_data
            };
            if data_idx < block_data_len {
                block.push(*codewords.get(cursor)?);
                cursor += 1;
            }
        }
    }
    for _ in 0..block_spec.ec_per_block {
        for block in &mut blocks {
            block.push(*codewords.get(cursor)?);
            cursor += 1;
        }
    }

    let gf = Gf256::new();
    let mut data_stream = Vec::with_capacity(block_spec.total_data());
    for (block_idx, block) in blocks.iter_mut().enumerate() {
        if !rs_correct(&gf, block, block_spec.ec_per_block) {
            return None;
        }
        let block_data_len = if block_idx < block_spec.g1_blocks {
            block_spec.g1_data
        } else {
            block_spec.g2_data
        };
        data_stream.extend_from_slice(block.get(..block_data_len)?);
    }
    Some(data_stream)
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.data
            .len()
            .saturating_mul(8)
            .saturating_sub(self.bit_pos)
    }

    fn read(&mut self, count: usize) -> Option<u32> {
        if count > 32 || self.remaining() < count {
            return None;
        }
        let mut value = 0_u32;
        for _ in 0..count {
            let byte = *self.data.get(self.bit_pos / 8)?;
            let bit = (byte >> (7 - (self.bit_pos % 8))) & 1;
            value = (value << 1) | u32::from(bit);
            self.bit_pos += 1;
        }
        Some(value)
    }
}

fn decode_numeric(reader: &mut BitReader<'_>, count: usize, out: &mut Vec<u8>) -> Option<()> {
    let mut left = count;
    while left >= 3 {
        let group = reader.read(10)?;
        if group >= 1000 {
            return None;
        }
        out.push(b'0' + u8::try_from(group / 100).ok()?);
        out.push(b'0' + u8::try_from((group / 10) % 10).ok()?);
        out.push(b'0' + u8::try_from(group % 10).ok()?);
        left -= 3;
    }
    if left == 2 {
        let group = reader.read(7)?;
        if group >= 100 {
            return None;
        }
        out.push(b'0' + u8::try_from(group / 10).ok()?);
        out.push(b'0' + u8::try_from(group % 10).ok()?);
    } else if left == 1 {
        let group = reader.read(4)?;
        if group >= 10 {
            return None;
        }
        out.push(b'0' + u8::try_from(group).ok()?);
    }
    Some(())
}

fn decode_alphanumeric(reader: &mut BitReader<'_>, count: usize, out: &mut Vec<u8>) -> Option<()> {
    const TABLE: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";
    let mut left = count;
    while left >= 2 {
        let pair = usize::try_from(reader.read(11)?).ok()?;
        let first = *TABLE.get(pair / 45)?;
        let second = *TABLE.get(pair % 45)?;
        out.push(first);
        out.push(second);
        left -= 2;
    }
    if left == 1 {
        let single = usize::try_from(reader.read(6)?).ok()?;
        out.push(*TABLE.get(single)?);
    }
    Some(())
}

fn decode_payload(data: &[u8], version: u8) -> Option<String> {
    let mut reader = BitReader::new(data);
    let mut out = Vec::new();
    let num_bits = if version <= 9 { 10 } else { 12 };
    let alpha_bits = if version <= 9 { 9 } else { 11 };
    let byte_bits = if version <= 9 { 8 } else { 16 };

    while reader.remaining() >= 4 {
        let mode = reader.read(4)?;
        match mode {
            0b0000 => break,
            0b0001 => {
                let count = usize::try_from(reader.read(num_bits)?).ok()?;
                decode_numeric(&mut reader, count, &mut out)?;
            }
            0b0010 => {
                let count = usize::try_from(reader.read(alpha_bits)?).ok()?;
                decode_alphanumeric(&mut reader, count, &mut out)?;
            }
            0b0100 => {
                let count = usize::try_from(reader.read(byte_bits)?).ok()?;
                for _ in 0..count {
                    let byte = u8::try_from(reader.read(8)?).ok()?;
                    out.push(byte);
                }
            }
            0b0111 => {
                let head = reader.read(8)?;
                if (head & 0x80) != 0 {
                    if (head & 0x40) == 0 {
                        let _ = reader.read(8)?;
                    } else if (head & 0x20) == 0 {
                        let _ = reader.read(16)?;
                    } else {
                        return None;
                    }
                }
            }
            _ => return None,
        }
    }
    String::from_utf8(out).ok()
}

fn decode_matrix(grid: &[bool], spec: VersionTable) -> Option<String> {
    let dim = spec.dim();
    if grid.len() != dim * dim {
        return None;
    }
    let (ecc, mask) = decode_format_bits(grid, dim)?;
    let codewords = read_codewords(grid, spec, mask);
    let data = deinterleave_and_correct(&codewords, spec.blocks(ecc))?;
    decode_payload(&data, spec.version)
}

#[cfg(test)]
pub(crate) mod test_support {
    use qrcodegen::{Mask, QrCode, QrCodeEcc, QrSegment, Version};

    pub(crate) fn encode_cli_qr(payload: &str) -> Option<QrCode> {
        QrCode::encode_text(payload, QrCodeEcc::Medium).ok()
    }

    pub(crate) fn encode_windows_style_qr(payload: &str) -> Option<QrCode> {
        let segs = [QrSegment::make_bytes(payload.as_bytes())];
        QrCode::encode_segments_advanced(
            &segs,
            QrCodeEcc::Medium,
            Version::MIN,
            Version::new(10),
            None,
            false,
        )
        .ok()
    }

    pub(crate) fn encode_with_mask(payload: &str, ecc: QrCodeEcc, mask: u8) -> Option<QrCode> {
        let segs = [QrSegment::make_bytes(payload.as_bytes())];
        QrCode::encode_segments_advanced(
            &segs,
            ecc,
            Version::MIN,
            Version::new(10),
            Some(Mask::new(mask)),
            false,
        )
        .ok()
    }

    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn render_qr_grayscale(
        qr: &QrCode,
        scale: usize,
        quiet: usize,
        stride_padding: usize,
    ) -> (usize, usize, usize, Vec<u8>) {
        let size = usize::try_from(qr.size()).unwrap_or(0);
        let width = (size + quiet * 2) * scale;
        let height = width;
        let row_stride = width + stride_padding;
        let mut pixels = vec![240_u8; height * row_stride];
        for r in 0..size {
            for c in 0..size {
                if qr.get_module(i32::try_from(c).unwrap_or(0), i32::try_from(r).unwrap_or(0)) {
                    for dy in 0..scale {
                        let py = (r + quiet) * scale + dy;
                        for dx in 0..scale {
                            let px = (c + quiet) * scale + dx;
                            if let Some(slot) = pixels.get_mut(py * row_stride + px) {
                                *slot = 18;
                            }
                        }
                    }
                }
            }
        }
        (width, height, row_stride, pixels)
    }
}

#[cfg(test)]
mod tests {
    use qrcodegen::QrCodeEcc;

    use super::test_support::{
        encode_cli_qr, encode_windows_style_qr, encode_with_mask, render_qr_grayscale,
    };
    use super::*;

    fn sample_qr_module(qr: &qrcodegen::QrCode, u: f64, v: f64) -> u8 {
        let size = usize::try_from(qr.size()).unwrap_or(0);
        let col = f64_to_isize(u.floor());
        let row = f64_to_isize(v.floor());
        if col < 0 || row < 0 {
            return 238;
        }
        let (Ok(uc), Ok(ur)) = (usize::try_from(col), usize::try_from(row)) else {
            return 238;
        };
        if uc >= size || ur >= size {
            return 238;
        }
        if qr.get_module(
            i32::try_from(uc).unwrap_or(0),
            i32::try_from(ur).unwrap_or(0),
        ) {
            24
        } else {
            238
        }
    }

    #[derive(Clone, Copy)]
    struct RenderSpec {
        out_w: usize,
        out_h: usize,
        angle_deg: f64,
        persp_x: f64,
        persp_y: f64,
        lighting_gradient: bool,
        noise_seed: u32,
    }

    fn render_transformed(qr: &qrcodegen::QrCode, spec: RenderSpec) -> Vec<u8> {
        let out_w = spec.out_w;
        let out_h = spec.out_h;
        let size = usize_to_f64(usize::try_from(qr.size()).unwrap_or(21));
        let half = size * 0.5;
        let canvas_min = usize_to_f64(out_w.min(out_h));
        let mod_px = (canvas_min * 0.56) / size;
        let cx = usize_to_f64(out_w) * 0.5;
        let cy = usize_to_f64(out_h) * 0.5;
        let rad = spec.angle_deg.to_radians();
        let cos_a = rad.cos();
        let sin_a = rad.sin();

        let corners_mod = [
            Point::new(0.0, 0.0),
            Point::new(size, 0.0),
            Point::new(0.0, size),
            Point::new(size, size),
        ];
        let mut corners_img = [Point::new(0.0, 0.0); 4];
        for idx in 0..4 {
            let corner = corners_mod
                .get(idx)
                .copied()
                .unwrap_or(Point::new(0.0, 0.0));
            let lx = corner.x - half;
            let ly = corner.y - half;
            let rx = lx.mul_add(cos_a, -(ly * sin_a));
            let ry = lx.mul_add(sin_a, ly * cos_a);
            let denom = 1.0 + spec.persp_x * (rx / size) + spec.persp_y * (ry / size);
            let px = cx + (rx * mod_px) / denom;
            let py = cy + (ry * mod_px) / denom;
            if let Some(slot) = corners_img.get_mut(idx) {
                *slot = Point::new(px, py);
            }
        }
        let inv = Homography::from_quad(corners_img, corners_mod);
        let mut out = vec![235_u8; out_w * out_h];
        let mut rng = spec.noise_seed;
        for py in 0..out_h {
            for px in 0..out_w {
                let mut luma = inv
                    .and_then(|hom| hom.map(usize_to_f64(px) + 0.5, usize_to_f64(py) + 0.5))
                    .map_or(235_u8, |pt| sample_qr_module(qr, pt.x, pt.y));
                if spec.lighting_gradient {
                    let gx = usize_to_f64(px) / usize_to_f64(out_w);
                    let gy = usize_to_f64(py) / usize_to_f64(out_h);
                    let factor = 0.45 + 0.55 * gx.mul_add(0.6, gy * 0.4);
                    let scaled = (f64::from(luma) * factor).clamp(8.0, 250.0);
                    luma = u8::try_from(f64_to_isize(scaled.round()).clamp(0, 255)).unwrap_or(luma);
                }
                if spec.noise_seed != 0 {
                    rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let bucket = rng >> 24;
                    if bucket < 7 {
                        luma = if (rng & 1) == 0 { 10 } else { 248 };
                    } else {
                        let jitter = i16::try_from((rng >> 18) & 0x1f).unwrap_or(0) - 16;
                        let adjusted = (i16::from(luma) + jitter).clamp(0, 255);
                        luma = u8::try_from(adjusted).unwrap_or(luma);
                    }
                }
                if let Some(slot) = out.get_mut(py * out_w + px) {
                    *slot = luma;
                }
            }
        }
        out
    }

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
            let size = usize::try_from(code.size()).unwrap_or(0);
            let mut grid = vec![false; size * size];
            for r in 0..size {
                for c in 0..size {
                    if let Some(slot) = grid.get_mut(r * size + c) {
                        *slot = code.get_module(
                            i32::try_from(c).unwrap_or(0),
                            i32::try_from(r).unwrap_or(0),
                        );
                    }
                }
            }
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
}
