const MAX_WRAPPED_LINES: u32 = 16;

fn estimate_char_width_hundredths(ch: char) -> u32 {
    match ch {
        ' ' => 32,
        'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' => 34,
        'f' | 'j' | 'r' | 't' | '-' | '(' | ')' | '[' | ']' | '/' | '\\' => 42,
        'm' | 'w' | 'M' | 'W' | '@' | '%' | '×' => 84,
        '_' | 'A'..='Z' => 68,
        'a'..='z' | '0'..='9' => 56,
        c if c.is_ascii() => 58,
        c if ('\u{0400}'..='\u{04FF}').contains(&c) => 64,
        _ => 92,
    }
}

#[must_use]
pub fn estimate_text_width_dp(text: &str, text_size_dp: u16) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let units: u32 = text
        .chars()
        .map(estimate_char_width_hundredths)
        .fold(0_u32, u32::saturating_add);
    units
        .saturating_mul(u32::from(text_size_dp.max(8)))
        .div_ceil(100)
        .saturating_add(4)
}

fn is_wrap_delimiter(ch: char) -> bool {
    matches!(ch, ' ' | '_' | '-' | '.' | '/' | '\\')
}

#[must_use]
pub fn estimate_wrapped_line_count(text: &str, max_width_dp: u32, text_size_dp: u16) -> u32 {
    if text.is_empty() || max_width_dp == 0 {
        return 1;
    }
    let scale = u32::from(text_size_dp.max(8));
    let max_units = max_width_dp.saturating_mul(100).max(scale);
    let mut lines = 1_u32;
    let mut line_units = 0_u32;
    let mut token_units = 0_u32;

    for ch in text.chars() {
        let ch_units = estimate_char_width_hundredths(ch).saturating_mul(scale);
        if is_wrap_delimiter(ch) {
            let with_ch = token_units.saturating_add(ch_units);
            if line_units > 0 && line_units.saturating_add(with_ch) > max_units {
                lines = lines.saturating_add(1).min(MAX_WRAPPED_LINES);
                line_units = with_ch.min(max_units);
            } else {
                line_units = line_units.saturating_add(with_ch);
            }
            token_units = 0;
            continue;
        }
        token_units = token_units.saturating_add(ch_units);
        if token_units > max_units {
            if line_units > 0 {
                lines = lines.saturating_add(1).min(MAX_WRAPPED_LINES);
                line_units = 0;
            }
            while token_units > max_units {
                lines = lines.saturating_add(1).min(MAX_WRAPPED_LINES);
                token_units = token_units.saturating_sub(max_units);
            }
        }
    }
    if token_units > 0 && line_units > 0 && line_units.saturating_add(token_units) > max_units {
        lines = lines.saturating_add(1).min(MAX_WRAPPED_LINES);
    }
    lines.clamp(1, MAX_WRAPPED_LINES)
}
