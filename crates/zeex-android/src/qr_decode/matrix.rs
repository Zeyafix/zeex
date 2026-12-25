#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EccLevel {
    Low,
    Medium,
    Quartile,
    High,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct BlockSpec {
    pub(super) ec_per_block: usize,
    pub(super) g1_blocks: usize,
    pub(super) g1_data: usize,
    pub(super) g2_blocks: usize,
    pub(super) g2_data: usize,
}

impl BlockSpec {
    #[inline]
    pub(super) const fn total_data(self) -> usize {
        self.g1_blocks * self.g1_data + self.g2_blocks * self.g2_data
    }

    #[inline]
    pub(super) const fn total_codewords(self) -> usize {
        self.total_data() + (self.g1_blocks + self.g2_blocks) * self.ec_per_block
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct VersionTable {
    pub(super) version: u8,
    alignments: &'static [usize],
    low: BlockSpec,
    medium: BlockSpec,
    quartile: BlockSpec,
    high: BlockSpec,
}

impl VersionTable {
    #[inline]
    pub(super) const fn dim(self) -> usize {
        17 + 4 * self.version as usize
    }

    #[inline]
    pub(super) const fn blocks(self, ecc: EccLevel) -> BlockSpec {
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

pub(super) fn version_spec(version: u8) -> Option<VersionTable> {
    if !(1..=14).contains(&version) {
        return None;
    }
    VERSIONS.get(usize::from(version - 1)).copied()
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

pub(super) fn extract_codewords(grid: &[bool], spec: VersionTable) -> Option<(EccLevel, Vec<u8>)> {
    let dim = spec.dim();
    if grid.len() != dim * dim {
        return None;
    }
    let (ecc, mask) = decode_format_bits(grid, dim)?;
    let codewords = read_codewords(grid, spec, mask);
    Some((ecc, codewords))
}
