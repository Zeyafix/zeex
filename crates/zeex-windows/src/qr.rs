const MAX_QR_BYTES: usize = 213;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QrCode {
    size: usize,
    modules: Vec<bool>,
}

impl QrCode {
    pub(crate) fn encode(data: &[u8]) -> Option<Self> {
        let spec = VersionSpec::select(data.len())?;
        let codewords = build_codewords(spec, data)?;
        let size = spec.size();
        let (base, function) = build_function_matrix(spec, size);
        let placed = place_data(size, &base, &function, &codewords);
        let mut best_mask = 0_u8;
        let mut best_penalty = u32::MAX;
        let mut best_modules = Vec::new();
        for mask in 0_u8..8 {
            let candidate = apply_mask(size, &placed, &function, mask);
            let penalty = evaluate_penalty(size, &candidate);
            if penalty < best_penalty {
                best_penalty = penalty;
                best_mask = mask;
                best_modules = candidate;
            }
        }
        let _ = best_mask;
        Some(Self {
            size,
            modules: best_modules,
        })
    }

    #[must_use]
    pub(crate) const fn size(&self) -> usize {
        self.size
    }

    #[must_use]
    pub(crate) fn is_dark(&self, row: usize, col: usize) -> bool {
        if row >= self.size || col >= self.size {
            return false;
        }
        self.modules
            .get(row.saturating_mul(self.size).saturating_add(col))
            .copied()
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Copy)]
struct VersionSpec {
    version: u8,
    max_bytes: usize,
    data_codewords: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
    alignments: &'static [usize],
}

const SPECS: &[VersionSpec] = &[
    VersionSpec {
        version: 1,
        max_bytes: 14,
        data_codewords: 16,
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 16,
        g2_blocks: 0,
        g2_data: 0,
        alignments: &[],
    },
    VersionSpec {
        version: 2,
        max_bytes: 26,
        data_codewords: 28,
        ec_per_block: 16,
        g1_blocks: 1,
        g1_data: 28,
        g2_blocks: 0,
        g2_data: 0,
        alignments: &[6, 18],
    },
    VersionSpec {
        version: 3,
        max_bytes: 42,
        data_codewords: 44,
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 44,
        g2_blocks: 0,
        g2_data: 0,
        alignments: &[6, 22],
    },
    VersionSpec {
        version: 4,
        max_bytes: 62,
        data_codewords: 64,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 32,
        g2_blocks: 0,
        g2_data: 0,
        alignments: &[6, 26],
    },
    VersionSpec {
        version: 5,
        max_bytes: 84,
        data_codewords: 86,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 43,
        g2_blocks: 0,
        g2_data: 0,
        alignments: &[6, 30],
    },
    VersionSpec {
        version: 6,
        max_bytes: 106,
        data_codewords: 108,
        ec_per_block: 16,
        g1_blocks: 4,
        g1_data: 27,
        g2_blocks: 0,
        g2_data: 0,
        alignments: &[6, 34],
    },
    VersionSpec {
        version: 7,
        max_bytes: 122,
        data_codewords: 124,
        ec_per_block: 18,
        g1_blocks: 4,
        g1_data: 31,
        g2_blocks: 0,
        g2_data: 0,
        alignments: &[6, 22, 38],
    },
    VersionSpec {
        version: 8,
        max_bytes: 152,
        data_codewords: 154,
        ec_per_block: 22,
        g1_blocks: 2,
        g1_data: 38,
        g2_blocks: 2,
        g2_data: 39,
        alignments: &[6, 24, 42],
    },
    VersionSpec {
        version: 9,
        max_bytes: 180,
        data_codewords: 182,
        ec_per_block: 22,
        g1_blocks: 3,
        g1_data: 36,
        g2_blocks: 2,
        g2_data: 37,
        alignments: &[6, 26, 46],
    },
    VersionSpec {
        version: 10,
        max_bytes: MAX_QR_BYTES,
        data_codewords: 216,
        ec_per_block: 26,
        g1_blocks: 4,
        g1_data: 43,
        g2_blocks: 1,
        g2_data: 44,
        alignments: &[6, 28, 50],
    },
];

impl VersionSpec {
    fn select(len: usize) -> Option<Self> {
        SPECS.iter().copied().find(|spec| len <= spec.max_bytes)
    }

    const fn size(self) -> usize {
        17 + 4 * self.version as usize
    }
}

struct BitBuffer {
    bits: Vec<bool>,
}

impl BitBuffer {
    fn new() -> Self {
        Self { bits: Vec::new() }
    }

    fn push(&mut self, value: u32, width: u8) {
        for shift in (0..width).rev() {
            self.bits.push(((value >> shift) & 1) != 0);
        }
    }

    fn into_bytes(mut self, target_bytes: usize) -> Vec<u8> {
        let capacity_bits = target_bytes.saturating_mul(8);
        let terminator = capacity_bits.saturating_sub(self.bits.len()).min(4);
        self.bits.extend(std::iter::repeat_n(false, terminator));
        while !self.bits.len().is_multiple_of(8) {
            self.bits.push(false);
        }
        let mut out = Vec::with_capacity(target_bytes);
        for chunk in self.bits.as_chunks::<8>().0 {
            let mut byte = 0_u8;
            for &bit in chunk {
                byte = (byte << 1) | u8::from(bit);
            }
            out.push(byte);
        }
        let pads = [0xec_u8, 0x11_u8];
        let mut pad_index = 0_usize;
        while out.len() < target_bytes {
            out.push(pads.get(pad_index % 2).copied().unwrap_or(0xec));
            pad_index += 1;
        }
        out
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0_u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            product ^= a;
        }
        let high = (a & 0x80) != 0;
        a <<= 1;
        if high {
            a ^= 0x1d;
        }
        b >>= 1;
    }
    product
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0_u8; degree];
    if let Some(last) = poly.last_mut() {
        *last = 1;
    }
    let mut root = 1_u8;
    for _ in 0..degree {
        for index in 0..degree {
            let current = poly.get(index).copied().unwrap_or(0);
            let next = poly.get(index + 1).copied().unwrap_or(0);
            if let Some(slot) = poly.get_mut(index) {
                *slot = gf_mul(current, root) ^ next;
            }
        }
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], ec_len: usize) -> Vec<u8> {
    let generator = rs_generator(ec_len);
    let mut rem = vec![0_u8; ec_len];
    for &byte in data {
        let factor = byte ^ rem.first().copied().unwrap_or(0);
        for index in 0..ec_len {
            let shifted = rem.get(index + 1).copied().unwrap_or(0);
            let coeff = generator.get(index).copied().unwrap_or(0);
            if let Some(slot) = rem.get_mut(index) {
                *slot = shifted ^ gf_mul(coeff, factor);
            }
        }
    }
    rem
}

fn build_codewords(spec: VersionSpec, data: &[u8]) -> Option<Vec<u8>> {
    let mut bits = BitBuffer::new();
    bits.push(0b0100, 4);
    let count_width = if spec.version <= 9 { 8 } else { 16 };
    bits.push(u32::try_from(data.len()).ok()?, count_width);
    for &byte in data {
        bits.push(u32::from(byte), 8);
    }
    let raw = bits.into_bytes(spec.data_codewords);

    let mut data_blocks = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);
    let mut ec_blocks = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);
    let mut cursor = 0_usize;
    for (count, block_len) in [
        (spec.g1_blocks, spec.g1_data),
        (spec.g2_blocks, spec.g2_data),
    ] {
        for _ in 0..count {
            let slice = raw.get(cursor..cursor + block_len)?;
            cursor += block_len;
            ec_blocks.push(rs_remainder(slice, spec.ec_per_block));
            data_blocks.push(slice.to_vec());
        }
    }

    let max_data = spec.g1_data.max(spec.g2_data);
    let mut interleaved = Vec::with_capacity(
        spec.data_codewords + (spec.g1_blocks + spec.g2_blocks) * spec.ec_per_block,
    );
    for index in 0..max_data {
        for block in &data_blocks {
            if let Some(&byte) = block.get(index) {
                interleaved.push(byte);
            }
        }
    }
    for index in 0..spec.ec_per_block {
        for block in &ec_blocks {
            if let Some(&byte) = block.get(index) {
                interleaved.push(byte);
            }
        }
    }
    Some(interleaved)
}

fn set_module(
    size: usize,
    modules: &mut [bool],
    function: &mut [bool],
    row: usize,
    col: usize,
    dark: bool,
) {
    if row < size && col < size {
        let index = row * size + col;
        if let Some(slot) = modules.get_mut(index) {
            *slot = dark;
        }
        if let Some(slot) = function.get_mut(index) {
            *slot = true;
        }
    }
}

fn draw_finder(size: usize, modules: &mut [bool], function: &mut [bool], top: isize, left: isize) {
    for dr in -1_isize..=7 {
        for dc in -1_isize..=7 {
            let row = top + dr;
            let col = left + dc;
            if row < 0 || col < 0 {
                continue;
            }
            let (Ok(r), Ok(c)) = (usize::try_from(row), usize::try_from(col)) else {
                continue;
            };
            if r >= size || c >= size {
                continue;
            }
            let dist = (dr - 3).abs().max((dc - 3).abs());
            let dark = dist != 2 && dist != 4;
            set_module(size, modules, function, r, c, dark);
        }
    }
}

fn draw_alignment(
    size: usize,
    modules: &mut [bool],
    function: &mut [bool],
    center_r: usize,
    center_c: usize,
) {
    for dr in -2_isize..=2 {
        for dc in -2_isize..=2 {
            let (Ok(r), Ok(c)) = (
                usize::try_from(isize::try_from(center_r).unwrap_or(0) + dr),
                usize::try_from(isize::try_from(center_c).unwrap_or(0) + dc),
            ) else {
                continue;
            };
            let dist = dr.abs().max(dc.abs());
            set_module(size, modules, function, r, c, dist != 1);
        }
    }
}

fn format_bits(mask: u8) -> u16 {
    let data = u16::from(mask & 7);
    let mut rem = data << 10;
    for bit in (10..15).rev() {
        if ((rem >> bit) & 1) != 0 {
            rem ^= 0x537 << (bit - 10);
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn write_format(size: usize, modules: &mut [bool], function: &mut [bool], mask: u8) {
    let bits = format_bits(mask);
    let bit = |index: u8| ((bits >> index) & 1) != 0;

    for i in 0_u8..6 {
        set_module(size, modules, function, usize::from(i), 8, bit(i));
    }
    set_module(size, modules, function, 7, 8, bit(6));
    set_module(size, modules, function, 8, 8, bit(7));
    set_module(size, modules, function, 8, 7, bit(8));
    for i in 9_u8..15 {
        set_module(size, modules, function, 8, usize::from(14 - i), bit(i));
    }

    for i in 0_u8..8 {
        set_module(
            size,
            modules,
            function,
            8,
            size - 1 - usize::from(i),
            bit(i),
        );
    }
    set_module(size, modules, function, size - 8, 8, true);
    for i in 8_u8..15 {
        set_module(
            size,
            modules,
            function,
            size - 15 + usize::from(i),
            8,
            bit(i),
        );
    }
}

fn version_bits(version: u8) -> u32 {
    let data = u32::from(version);
    let mut rem = data << 12;
    for bit in (12..18).rev() {
        if ((rem >> bit) & 1) != 0 {
            rem ^= 0x1f25 << (bit - 12);
        }
    }
    (data << 12) | rem
}

fn write_version(size: usize, modules: &mut [bool], function: &mut [bool], version: u8) {
    if version < 7 {
        return;
    }
    let bits = version_bits(version);
    for k in 0_u8..18 {
        let dark = ((bits >> k) & 1) != 0;
        let a = usize::from(k / 3);
        let b = usize::from(k % 3);
        set_module(size, modules, function, a, size - 11 + b, dark);
        set_module(size, modules, function, size - 11 + b, a, dark);
    }
}

fn build_function_matrix(spec: VersionSpec, size: usize) -> (Vec<bool>, Vec<bool>) {
    let mut modules = vec![false; size * size];
    let mut function = vec![false; size * size];

    for index in 0..size {
        let dark = index % 2 == 0;
        set_module(size, &mut modules, &mut function, 6, index, dark);
        set_module(size, &mut modules, &mut function, index, 6, dark);
    }

    let edge = isize::try_from(size.saturating_sub(7)).unwrap_or(0);
    draw_finder(size, &mut modules, &mut function, 0, 0);
    draw_finder(size, &mut modules, &mut function, 0, edge);
    draw_finder(size, &mut modules, &mut function, edge, 0);

    let last = spec.alignments.len().saturating_sub(1);
    for (ri, &r) in spec.alignments.iter().enumerate() {
        for (ci, &c) in spec.alignments.iter().enumerate() {
            let corner = (ri == 0 && (ci == 0 || ci == last)) || (ri == last && ci == 0);
            if !corner {
                draw_alignment(size, &mut modules, &mut function, r, c);
            }
        }
    }

    write_format(size, &mut modules, &mut function, 0);
    write_version(size, &mut modules, &mut function, spec.version);
    (modules, function)
}

fn place_data(size: usize, base: &[bool], function: &[bool], codewords: &[u8]) -> Vec<bool> {
    let mut modules = base.to_vec();
    let total_bits = codewords.len().saturating_mul(8);
    let mut bit_index = 0_usize;
    let mut upward = true;
    let mut right = isize::try_from(size.saturating_sub(1)).unwrap_or(0);

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let row = if upward { size - 1 - step } else { step };
            for offset in 0_isize..2 {
                let Ok(col) = usize::try_from(right - offset) else {
                    continue;
                };
                let index = row * size + col;
                if function.get(index).copied().unwrap_or(true) {
                    continue;
                }
                let dark = if bit_index < total_bits {
                    let byte = codewords.get(bit_index / 8).copied().unwrap_or(0);
                    ((byte >> (7 - (bit_index % 8))) & 1) != 0
                } else {
                    false
                };
                if let Some(slot) = modules.get_mut(index) {
                    *slot = dark;
                }
                bit_index += 1;
            }
        }
        upward = !upward;
        right -= 2;
    }
    modules
}

const fn mask_invert(mask: u8, r: usize, c: usize) -> bool {
    match mask {
        0 => (r + c).is_multiple_of(2),
        1 => r.is_multiple_of(2),
        2 => c.is_multiple_of(3),
        3 => (r + c).is_multiple_of(3),
        4 => ((r / 2) + (c / 3)).is_multiple_of(2),
        5 => ((r * c) % 2) + ((r * c) % 3) == 0,
        6 => (((r * c) % 2) + ((r * c) % 3)).is_multiple_of(2),
        _ => (((r + c) % 2) + ((r * c) % 3)).is_multiple_of(2),
    }
}

fn apply_mask(size: usize, placed: &[bool], function: &[bool], mask: u8) -> Vec<bool> {
    let mut out = placed.to_vec();
    let mut dummy = vec![false; size * size];
    for r in 0..size {
        for c in 0..size {
            let index = r * size + c;
            if !function.get(index).copied().unwrap_or(true)
                && mask_invert(mask, r, c)
                && let Some(slot) = out.get_mut(index)
            {
                *slot = !*slot;
            }
        }
    }
    write_format(size, &mut out, &mut dummy, mask);
    out
}

fn run_penalty(line: &[bool]) -> u32 {
    const PAT_A: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const PAT_B: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    let mut penalty = 0_u32;
    let mut current = false;
    let mut run = 0_u32;
    for &cell in line {
        if run == 0 || cell == current {
            current = cell;
            run += 1;
        } else {
            if run >= 5 {
                penalty += 3 + (run - 5);
            }
            current = cell;
            run = 1;
        }
    }
    if run >= 5 {
        penalty += 3 + (run - 5);
    }
    for window in line.windows(11) {
        if window == PAT_A || window == PAT_B {
            penalty += 40;
        }
    }
    penalty
}

fn evaluate_penalty(size: usize, modules: &[bool]) -> u32 {
    let mut penalty = 0_u32;
    let mut line = vec![false; size];
    for r in 0..size {
        let start = r * size;
        if let Some(row) = modules.get(start..start + size) {
            penalty += run_penalty(row);
        }
    }
    for c in 0..size {
        for r in 0..size {
            if let Some(slot) = line.get_mut(r) {
                *slot = modules.get(r * size + c).copied().unwrap_or(false);
            }
        }
        penalty += run_penalty(&line);
    }
    for r in 0..size.saturating_sub(1) {
        for c in 0..size.saturating_sub(1) {
            let a = modules.get(r * size + c).copied().unwrap_or(false);
            let b = modules.get(r * size + c + 1).copied().unwrap_or(false);
            let d = modules.get((r + 1) * size + c).copied().unwrap_or(false);
            let e = modules
                .get((r + 1) * size + c + 1)
                .copied()
                .unwrap_or(false);
            if a == b && b == d && d == e {
                penalty += 3;
            }
        }
    }
    let total = u32::try_from(modules.len()).unwrap_or(1);
    let dark = u32::try_from(modules.iter().filter(|&&m| m).count()).unwrap_or(0);
    let pct = dark.saturating_mul(100) / total;
    let deviation = pct.abs_diff(50) / 5;
    penalty + deviation.saturating_mul(10)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gf_eval(poly: &[u8], x: u8) -> u8 {
        let mut acc = 0_u8;
        for &coeff in poly {
            acc = gf_mul(acc, x) ^ coeff;
        }
        acc
    }

    #[test]
    fn reed_solomon_codeword_vanishes_at_every_generator_root() {
        let data = b"zeex-pair://v1?challenge=qr-0123456789abcdef0123456789abcdef";
        for ec_len in [10_usize, 16, 18, 22, 24, 26] {
            let ec = rs_remainder(data, ec_len);
            assert_eq!(ec.len(), ec_len);
            let mut codeword = data.to_vec();
            codeword.extend_from_slice(&ec);
            let mut root = 1_u8;
            for _ in 0..ec_len {
                assert_eq!(gf_eval(&codeword, root), 0);
                root = gf_mul(root, 2);
            }
        }
    }

    #[test]
    fn format_and_version_bch_match_iso_18004_tables() {
        assert_eq!(format_bits(0), 0x5412);
        assert_eq!(format_bits(1), 0x5125);
        assert_eq!(format_bits(2), 0x5e7c);
        assert_eq!(format_bits(7), 0x4aa0);
        assert_eq!(version_bits(7), 0x07c94);
        assert_eq!(version_bits(10), 0x0a4d3);
    }

    #[test]
    fn encodes_pairing_payload_with_valid_finders_timing_and_dark_module() {
        let payload = "zeex-pair://v1?challenge=qr-0123456789abcdef0123456789abcdef&nonce=fedcba9876543210fedcba9876543210";
        let qr = QrCode::encode(payload.as_bytes());
        assert!(qr.is_some());
        if let Some(code) = qr {
            assert_eq!(code.size(), 41);
            assert!(code.is_dark(0, 0));
            assert!(code.is_dark(3, 3));
            assert!(!code.is_dark(1, 1));
            assert!(code.is_dark(0, code.size() - 1));
            assert!(code.is_dark(code.size() - 1, 0));
            assert!(code.is_dark(code.size() - 8, 8));
            assert!(code.is_dark(6, 8));
            assert!(!code.is_dark(6, 9));
            assert!(code.is_dark(8, 6));
            assert!(!code.is_dark(9, 6));
            assert!(!code.is_dark(code.size(), 0));
        }
        assert!(QrCode::encode(&[b'a'; 120]).is_some_and(|code| code.size() == 45));
        assert!(QrCode::encode(&[b'a'; MAX_QR_BYTES]).is_some_and(|code| code.size() == 57));
        assert!(QrCode::encode(&[b'a'; MAX_QR_BYTES + 1]).is_none());
    }
}
