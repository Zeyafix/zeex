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

pub(super) fn decode_payload(data: &[u8], version: u8) -> Option<String> {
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
