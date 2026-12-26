use super::matrix::BlockSpec;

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

pub(super) fn deinterleave_and_correct(codewords: &[u8], block_spec: BlockSpec) -> Option<Vec<u8>> {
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
