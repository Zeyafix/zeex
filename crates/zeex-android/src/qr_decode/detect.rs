use super::frame::{BinaryImage, f64_to_isize, usize_to_f64};
use super::matrix::{VersionTable, version_spec};

#[derive(Debug, Clone, Copy)]
pub(super) struct Point {
    pub(super) x: f64,
    pub(super) y: f64,
}

impl Point {
    pub(super) const fn new(x: f64, y: f64) -> Self {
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
pub(super) struct Homography {
    coeffs: [f64; 9],
}

impl Homography {
    pub(super) fn map(&self, u: f64, v: f64) -> Option<Point> {
        let den = self.coeffs[6].mul_add(u, self.coeffs[7].mul_add(v, self.coeffs[8]));
        if den.abs() < 1e-9 {
            return None;
        }
        let x = self.coeffs[0].mul_add(u, self.coeffs[1].mul_add(v, self.coeffs[2])) / den;
        let y = self.coeffs[3].mul_add(u, self.coeffs[4].mul_add(v, self.coeffs[5])) / den;
        Some(Point::new(x, y))
    }

    pub(super) fn from_quad(src: [Point; 4], dst: [Point; 4]) -> Option<Self> {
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

pub(super) fn decode_binary_with<T>(
    image: &BinaryImage,
    initial_step: usize,
    try_decode: &mut impl FnMut(&[bool], VersionTable) -> Option<T>,
) -> Option<T> {
    let step = if image.height() < 240 {
        1
    } else {
        initial_step
    };
    let mut clusters = detect_finders(image, step);
    if clusters.len() < 3 && step > 1 {
        clusters = detect_finders(image, 1);
    }
    if clusters.len() < 3 {
        return None;
    }
    let triples = select_finder_triples(&clusters);
    for (top_left, top_right, bottom_left) in triples {
        if let Some(decoded) =
            sample_from_triple(image, top_left, top_right, bottom_left, try_decode)
        {
            return Some(decoded);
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
    let width = image.width();
    let height = image.height();
    while y < height {
        let mut runs = [0_usize; 5];
        let mut state = 0_usize;
        for (x, &cell) in image.row(y).iter().enumerate() {
            let dark = cell != 0;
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
            let cx = usize_to_f64(width - runs[4] - runs[3]) - usize_to_f64(runs[2]) * 0.5;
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
    let max_x = (est_x + radius).min(isize::try_from(image.width()).unwrap_or(0) - 3);
    let min_y = (est_y - radius).max(2);
    let max_y = (est_y + radius).min(isize::try_from(image.height()).unwrap_or(0) - 3);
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

fn sample_from_triple<T>(
    image: &BinaryImage,
    tl: FinderCluster,
    tr: FinderCluster,
    bl: FinderCluster,
    try_decode: &mut impl FnMut(&[bool], VersionTable) -> Option<T>,
) -> Option<T> {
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
                        && let Some(decoded) = sample_and_try(image, spec, &homography, try_decode)
                    {
                        return Some(decoded);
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
            && let Some(decoded) = sample_and_try(image, spec, &homography, try_decode)
        {
            return Some(decoded);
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

fn sample_and_try<T>(
    image: &BinaryImage,
    spec: VersionTable,
    homography: &Homography,
    try_decode: &mut impl FnMut(&[bool], VersionTable) -> Option<T>,
) -> Option<T> {
    let dim = spec.dim();
    let multi = sample_grid(image, dim, homography, true);
    if let Some(decoded) = try_decode(&multi, spec) {
        return Some(decoded);
    }
    let single = sample_grid(image, dim, homography, false);
    try_decode(&single, spec)
}
