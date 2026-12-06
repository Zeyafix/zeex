use serde::{Deserialize, Deserializer, Serializer, de};

const ENCODE_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_sextet(value: u8) -> u8 {
    ENCODE_TABLE
        .get(usize::from(value & 0x3F))
        .copied()
        .unwrap_or(b'A')
}

fn decode_char(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[must_use]
pub(crate) fn encode_standard(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let output_len = input.len().div_ceil(3).saturating_mul(4);
    let mut out = Vec::with_capacity(output_len);
    let (chunks, remainder) = input.as_chunks::<3>();

    for &[b0, b1, b2] in chunks {
        out.push(encode_sextet(b0 >> 2));
        out.push(encode_sextet(((b0 & 0x03) << 4) | (b1 >> 4)));
        out.push(encode_sextet(((b1 & 0x0F) << 2) | (b2 >> 6)));
        out.push(encode_sextet(b2 & 0x3F));
    }

    match remainder {
        [b0] => {
            out.push(encode_sextet(*b0 >> 2));
            out.push(encode_sextet((*b0 & 0x03) << 4));
            out.push(b'=');
            out.push(b'=');
        }
        [b0, b1] => {
            out.push(encode_sextet(*b0 >> 2));
            out.push(encode_sextet(((*b0 & 0x03) << 4) | (*b1 >> 4)));
            out.push(encode_sextet((*b1 & 0x0F) << 2));
            out.push(b'=');
        }
        _ => {}
    }

    String::from_utf8(out).unwrap_or_default()
}

pub(crate) fn decode_standard(input: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err("base64 input length must be a multiple of 4");
    }

    let (quads, _) = bytes.as_chunks::<4>();
    let mut out = Vec::with_capacity((bytes.len() / 4).saturating_mul(3));
    let last_index = quads.len().saturating_sub(1);

    for (index, &[c0, c1, c2, c3]) in quads.iter().enumerate() {
        let is_last = index == last_index;
        let v0 = decode_char(c0).ok_or("invalid base64 character")?;
        let v1 = decode_char(c1).ok_or("invalid base64 character")?;

        if c2 == b'=' {
            if !is_last || c3 != b'=' {
                return Err("invalid base64 padding");
            }
            if (v1 & 0x0F) != 0 {
                return Err("non-zero trailing bits in base64 padding");
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if c3 == b'=' {
            if !is_last {
                return Err("invalid base64 padding");
            }
            let v2 = decode_char(c2).ok_or("invalid base64 character")?;
            if (v2 & 0x03) != 0 {
                return Err("non-zero trailing bits in base64 padding");
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let v2 = decode_char(c2).ok_or("invalid base64 character")?;
            let v3 = decode_char(c3).ok_or("invalid base64 character")?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
    }

    Ok(out)
}

pub(crate) fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(&encode_standard(bytes))
}

pub(crate) fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
where
    D: Deserializer<'de>,
{
    let encoded = String::deserialize(deserializer)?;
    decode_standard(&encoded).map_err(de::Error::custom)
}

#[cfg(test)]
mod tests {
    use super::{decode_standard, encode_standard};

    #[test]
    fn encodes_and_decodes_rfc4648_vectors_and_all_byte_values() -> Result<(), &'static str> {
        let vectors: [(&[u8], &str); 7] = [
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for (raw, expected) in vectors {
            assert_eq!(encode_standard(raw), expected);
            assert_eq!(decode_standard(expected)?, raw);
        }

        let all_bytes: Vec<u8> = (0..=255_u8).collect();
        let encoded = encode_standard(&all_bytes);
        assert_eq!(decode_standard(&encoded)?, all_bytes);
        Ok(())
    }

    #[test]
    fn rejects_malformed_base64_inputs() {
        for invalid in ["abc", "Zg=", "Zg==AAAA", "Z=AA", "Zh==", "Zm9=", "@@@@"] {
            assert!(
                decode_standard(invalid).is_err(),
                "expected error for {invalid}"
            );
        }
    }
}
