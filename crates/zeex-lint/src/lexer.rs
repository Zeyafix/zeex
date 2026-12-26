use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Rust,
    Kotlin,
    KotlinScript,
    Xml,
    Toml,
    Yaml,
    PowerShell,
}

impl Language {
    #[must_use]
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension.to_ascii_lowercase().as_str() {
            "rs" => Some(Self::Rust),
            "kt" => Some(Self::Kotlin),
            "kts" => Some(Self::KotlinScript),
            "xml" => Some(Self::Xml),
            "toml" => Some(Self::Toml),
            "yml" | "yaml" => Some(Self::Yaml),
            "ps1" => Some(Self::PowerShell),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ViolationKind {
    LineComment,
    DocComment,
    BlockComment,
    MarkupComment,
    HashComment,
    KotlinNonNullAssertion,
}

impl fmt::Display for ViolationKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineComment => formatter.write_str("forbidden line comment"),
            Self::DocComment => formatter.write_str("forbidden doc comment"),
            Self::BlockComment => formatter.write_str("forbidden block comment"),
            Self::MarkupComment => formatter.write_str("forbidden markup comment"),
            Self::HashComment => formatter.write_str("forbidden hash comment"),
            Self::KotlinNonNullAssertion => {
                formatter.write_str("forbidden Kotlin non-null assertion (!!)")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LexViolation {
    pub kind: ViolationKind,
    pub line: usize,
    pub column: usize,
}

struct Cursor<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    column: usize,
}

impl<'a> Cursor<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
            line: 1,
            column: 1,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.pos
            .checked_add(offset)
            .and_then(|index| self.bytes.get(index))
            .copied()
    }

    fn prev(&self) -> Option<u8> {
        self.pos
            .checked_sub(1)
            .and_then(|index| self.bytes.get(index))
            .copied()
    }

    fn starts_with(&self, needle: &[u8]) -> bool {
        let Some(end) = self.pos.checked_add(needle.len()) else {
            return false;
        };
        self.bytes.get(self.pos..end) == Some(needle)
    }

    fn advance_byte(&mut self) -> Option<u8> {
        let byte = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        if byte == b'\n' {
            self.line += 1;
            self.column = 1;
        } else if (byte & 0b1100_0000) != 0b1000_0000 {
            self.column += 1;
        }
        Some(byte)
    }

    fn advance_bytes(&mut self, count: usize) {
        for _ in 0..count {
            if self.advance_byte().is_none() {
                break;
            }
        }
    }

    fn skip_to_line_end(&mut self) {
        while let Some(byte) = self.peek() {
            if byte == b'\n' {
                break;
            }
            self.advance_byte();
        }
    }

    fn remaining_str(&self) -> &'a str {
        self.source.get(self.pos..).unwrap_or("")
    }
}

#[must_use]
pub fn scan_source(language: Language, source: &str) -> Vec<LexViolation> {
    match language {
        Language::Rust => scan_rust(source),
        Language::Kotlin => scan_kotlin(source, true),
        Language::KotlinScript => scan_kotlin(source, false),
        Language::Xml => scan_xml(source),
        Language::Toml => scan_toml(source),
        Language::Yaml => scan_yaml(source),
        Language::PowerShell => scan_powershell(source),
    }
}

fn is_ascii_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn consume_escaped_string(cursor: &mut Cursor<'_>, quote: u8) {
    cursor.advance_byte();
    while let Some(byte) = cursor.advance_byte() {
        if byte == b'\\' {
            cursor.advance_byte();
        } else if byte == quote {
            break;
        }
    }
}

fn consume_nested_block_comment(cursor: &mut Cursor<'_>) {
    let mut depth: usize = 1;
    cursor.advance_bytes(2);
    while depth > 0 && !cursor.is_eof() {
        if cursor.starts_with(b"/*") {
            depth += 1;
            cursor.advance_bytes(2);
        } else if cursor.starts_with(b"*/") {
            depth -= 1;
            cursor.advance_bytes(2);
        } else {
            cursor.advance_byte();
        }
    }
}

fn try_consume_rust_raw_string(cursor: &mut Cursor<'_>) -> bool {
    if cursor.prev().is_some_and(is_ascii_ident_continue) {
        return false;
    }

    let prefix_len = if cursor.starts_with(b"br") || cursor.starts_with(b"cr") {
        2
    } else if cursor.peek() == Some(b'r') {
        1
    } else {
        return false;
    };

    let mut hashes: usize = 0;
    while cursor.peek_at(prefix_len + hashes) == Some(b'#') {
        hashes += 1;
    }

    if cursor.peek_at(prefix_len + hashes) != Some(b'"') {
        return false;
    }

    cursor.advance_bytes(prefix_len + hashes + 1);
    while let Some(byte) = cursor.advance_byte() {
        if byte == b'"' {
            let mut matched = true;
            for offset in 0..hashes {
                if cursor.peek_at(offset) != Some(b'#') {
                    matched = false;
                    break;
                }
            }
            if matched {
                cursor.advance_bytes(hashes);
                break;
            }
        }
    }
    true
}

fn try_consume_rust_char_literal(cursor: &mut Cursor<'_>) -> bool {
    if cursor.peek() != Some(b'\'') {
        return false;
    }

    if cursor.peek_at(1) == Some(b'\\') {
        let mut scan_offset: usize = 3;
        if cursor.peek_at(2).is_none_or(|byte| byte == b'\n') {
            return false;
        }
        while scan_offset <= 14 {
            match cursor.peek_at(scan_offset) {
                Some(b'\'') => {
                    cursor.advance_bytes(scan_offset + 1);
                    return true;
                }
                Some(b'\n') | None => return false,
                Some(_) => scan_offset += 1,
            }
        }
        return false;
    }

    let after_quote = cursor.remaining_str().get(1..).unwrap_or("");
    let Some(first_char) = after_quote.chars().next() else {
        return false;
    };
    if first_char == '\n' || first_char == '\'' || first_char == '\\' {
        return false;
    }

    let closing_offset = 1 + first_char.len_utf8();
    if cursor.peek_at(closing_offset) == Some(b'\'') {
        cursor.advance_bytes(closing_offset + 1);
        return true;
    }
    false
}

fn scan_rust(source: &str) -> Vec<LexViolation> {
    let mut cursor = Cursor::new(source);
    let mut violations = Vec::new();

    while let Some(byte) = cursor.peek() {
        if try_consume_rust_raw_string(&mut cursor) {
            continue;
        }
        if byte == b'"' {
            consume_escaped_string(&mut cursor, b'"');
            continue;
        }
        if byte == b'\'' && try_consume_rust_char_literal(&mut cursor) {
            continue;
        }
        if cursor.starts_with(b"//") {
            let kind = if cursor.starts_with(b"///") || cursor.starts_with(b"//!") {
                ViolationKind::DocComment
            } else {
                ViolationKind::LineComment
            };
            violations.push(LexViolation {
                kind,
                line: cursor.line,
                column: cursor.column,
            });
            cursor.skip_to_line_end();
            continue;
        }
        if cursor.starts_with(b"/*") {
            let kind = if (cursor.starts_with(b"/**") && !cursor.starts_with(b"/**/"))
                || cursor.starts_with(b"/*!")
            {
                ViolationKind::DocComment
            } else {
                ViolationKind::BlockComment
            };
            violations.push(LexViolation {
                kind,
                line: cursor.line,
                column: cursor.column,
            });
            consume_nested_block_comment(&mut cursor);
            continue;
        }
        cursor.advance_byte();
    }

    violations
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KotlinMode {
    Code {
        brace_depth: usize,
        in_template_expr: bool,
    },
    DoubleString,
    TripleString,
}

fn scan_kotlin_code_step(
    cursor: &mut Cursor<'_>,
    stack: &mut Vec<KotlinMode>,
    violations: &mut Vec<LexViolation>,
    forbid_non_null_assertion: bool,
) {
    if cursor.starts_with(b"\"\"\"") {
        cursor.advance_bytes(3);
        stack.push(KotlinMode::TripleString);
        return;
    }
    if cursor.peek() == Some(b'"') {
        cursor.advance_byte();
        stack.push(KotlinMode::DoubleString);
        return;
    }
    if cursor.peek() == Some(b'\'') {
        consume_escaped_string(cursor, b'\'');
        return;
    }
    if cursor.peek() == Some(b'`') {
        cursor.advance_byte();
        while let Some(inner) = cursor.advance_byte() {
            if inner == b'`' || inner == b'\n' {
                break;
            }
        }
        return;
    }
    if cursor.starts_with(b"//") {
        violations.push(LexViolation {
            kind: ViolationKind::LineComment,
            line: cursor.line,
            column: cursor.column,
        });
        cursor.skip_to_line_end();
        return;
    }
    if cursor.starts_with(b"/*") {
        let kind = if cursor.starts_with(b"/**") && !cursor.starts_with(b"/**/") {
            ViolationKind::DocComment
        } else {
            ViolationKind::BlockComment
        };
        violations.push(LexViolation {
            kind,
            line: cursor.line,
            column: cursor.column,
        });
        consume_nested_block_comment(cursor);
        return;
    }
    if forbid_non_null_assertion && cursor.starts_with(b"!!") {
        violations.push(LexViolation {
            kind: ViolationKind::KotlinNonNullAssertion,
            line: cursor.line,
            column: cursor.column,
        });
        cursor.advance_bytes(2);
        return;
    }

    match cursor.advance_byte() {
        Some(b'{') => {
            if let Some(KotlinMode::Code { brace_depth, .. }) = stack.last_mut() {
                *brace_depth += 1;
            }
        }
        Some(b'}') => {
            if let Some(KotlinMode::Code {
                brace_depth,
                in_template_expr,
            }) = stack.last_mut()
            {
                if *in_template_expr && *brace_depth == 0 {
                    stack.pop();
                } else {
                    *brace_depth = brace_depth.saturating_sub(1);
                }
            }
        }
        _ => {}
    }
}

fn scan_kotlin(source: &str, forbid_non_null_assertion: bool) -> Vec<LexViolation> {
    let mut cursor = Cursor::new(source);
    let mut violations = Vec::new();
    let mut stack = vec![KotlinMode::Code {
        brace_depth: 0,
        in_template_expr: false,
    }];

    while !cursor.is_eof() {
        let Some(&mode) = stack.last() else {
            break;
        };

        match mode {
            KotlinMode::Code { .. } => {
                scan_kotlin_code_step(
                    &mut cursor,
                    &mut stack,
                    &mut violations,
                    forbid_non_null_assertion,
                );
            }
            KotlinMode::DoubleString => {
                if cursor.peek() == Some(b'\\') {
                    cursor.advance_bytes(2);
                } else if cursor.starts_with(b"${") {
                    cursor.advance_bytes(2);
                    stack.push(KotlinMode::Code {
                        brace_depth: 0,
                        in_template_expr: true,
                    });
                } else if cursor.advance_byte() == Some(b'"') {
                    stack.pop();
                }
            }
            KotlinMode::TripleString => {
                if cursor.starts_with(b"\"\"\"") {
                    if cursor.peek_at(3) == Some(b'"') {
                        cursor.advance_byte();
                    } else {
                        cursor.advance_bytes(3);
                        stack.pop();
                    }
                } else if cursor.starts_with(b"${") {
                    cursor.advance_bytes(2);
                    stack.push(KotlinMode::Code {
                        brace_depth: 0,
                        in_template_expr: true,
                    });
                } else {
                    cursor.advance_byte();
                }
            }
        }
    }

    violations
}

fn consume_xml_tag(cursor: &mut Cursor<'_>) {
    while let Some(byte) = cursor.peek() {
        if byte == b'"' || byte == b'\'' {
            let quote = byte;
            cursor.advance_byte();
            while let Some(inner) = cursor.advance_byte() {
                if inner == quote {
                    break;
                }
            }
            continue;
        }
        if byte == b'>' {
            cursor.advance_byte();
            break;
        }
        cursor.advance_byte();
    }
}

fn scan_xml(source: &str) -> Vec<LexViolation> {
    let mut cursor = Cursor::new(source);
    let mut violations = Vec::new();

    while !cursor.is_eof() {
        if cursor.starts_with(b"<!--") {
            violations.push(LexViolation {
                kind: ViolationKind::MarkupComment,
                line: cursor.line,
                column: cursor.column,
            });
            cursor.advance_bytes(4);
            while !cursor.is_eof() {
                if cursor.starts_with(b"-->") {
                    cursor.advance_bytes(3);
                    break;
                }
                cursor.advance_byte();
            }
            continue;
        }
        if cursor.starts_with(b"<![CDATA[") {
            cursor.advance_bytes(9);
            while !cursor.is_eof() {
                if cursor.starts_with(b"]]>") {
                    cursor.advance_bytes(3);
                    break;
                }
                cursor.advance_byte();
            }
            continue;
        }
        if cursor.starts_with(b"<?") {
            cursor.advance_bytes(2);
            while !cursor.is_eof() {
                if cursor.starts_with(b"?>") {
                    cursor.advance_bytes(2);
                    break;
                }
                cursor.advance_byte();
            }
            continue;
        }
        if cursor.peek() == Some(b'<')
            && cursor
                .peek_at(1)
                .is_some_and(|next| next.is_ascii_alphabetic() || next == b'!')
        {
            consume_xml_tag(&mut cursor);
            continue;
        }
        cursor.advance_byte();
    }

    violations
}

fn consume_toml_multiline_basic(cursor: &mut Cursor<'_>) {
    cursor.advance_bytes(3);
    while !cursor.is_eof() {
        if cursor.peek() == Some(b'\\') {
            cursor.advance_bytes(2);
        } else if cursor.starts_with(b"\"\"\"") {
            if cursor.peek_at(3) == Some(b'"') {
                cursor.advance_byte();
            } else {
                cursor.advance_bytes(3);
                break;
            }
        } else {
            cursor.advance_byte();
        }
    }
}

fn consume_toml_multiline_literal(cursor: &mut Cursor<'_>) {
    cursor.advance_bytes(3);
    while !cursor.is_eof() {
        if cursor.starts_with(b"'''") {
            if cursor.peek_at(3) == Some(b'\'') {
                cursor.advance_byte();
            } else {
                cursor.advance_bytes(3);
                break;
            }
        } else {
            cursor.advance_byte();
        }
    }
}

fn scan_toml(source: &str) -> Vec<LexViolation> {
    let mut cursor = Cursor::new(source);
    let mut violations = Vec::new();

    while let Some(byte) = cursor.peek() {
        if cursor.starts_with(b"\"\"\"") {
            consume_toml_multiline_basic(&mut cursor);
            continue;
        }
        if cursor.starts_with(b"'''") {
            consume_toml_multiline_literal(&mut cursor);
            continue;
        }
        if byte == b'"' {
            consume_escaped_string(&mut cursor, b'"');
            continue;
        }
        if byte == b'\'' {
            cursor.advance_byte();
            while let Some(inner) = cursor.advance_byte() {
                if inner == b'\'' || inner == b'\n' {
                    break;
                }
            }
            continue;
        }
        if byte == b'#' {
            violations.push(LexViolation {
                kind: ViolationKind::HashComment,
                line: cursor.line,
                column: cursor.column,
            });
            cursor.skip_to_line_end();
            continue;
        }
        cursor.advance_byte();
    }

    violations
}

fn is_yaml_block_scalar_header(rest_after_indicator: &str) -> Option<usize> {
    let bytes = rest_after_indicator.as_bytes();
    let mut idx = 0;

    if bytes.get(idx).is_some_and(|&b| b == b'-' || b == b'+') {
        idx += 1;
    }
    if bytes.get(idx).is_some_and(|&b| (b'1'..=b'9').contains(&b)) {
        idx += 1;
    }
    if bytes.get(idx).is_some_and(|&b| b == b'-' || b == b'+') {
        idx += 1;
    }

    let mut saw_whitespace = false;
    while let Some(&byte) = bytes.get(idx) {
        if byte == b' ' || byte == b'\t' {
            saw_whitespace = true;
            idx += 1;
        } else if byte == b'\r' {
            idx += 1;
        } else if byte == b'#' && saw_whitespace {
            return Some(idx);
        } else {
            return None;
        }
    }

    Some(bytes.len())
}

fn scan_yaml_line(
    line_str: &str,
    line_number: usize,
    in_double_quote: &mut bool,
    in_single_quote: &mut bool,
    block_parent_indent: &mut Option<usize>,
    violations: &mut Vec<LexViolation>,
) {
    let bytes = line_str.as_bytes();
    let indent = bytes
        .iter()
        .take_while(|&&byte| byte == b' ' || byte == b'\t')
        .count();
    let is_blank = bytes
        .get(indent..)
        .is_none_or(|rest| rest.iter().all(|&byte| byte == b'\r' || byte == b' '));

    if let Some(parent_indent) = *block_parent_indent {
        if is_blank || indent > parent_indent {
            return;
        }
        *block_parent_indent = None;
    }

    let mut pos = 0;
    let mut col = 1;
    while let Some(&byte) = bytes.get(pos) {
        if *in_double_quote {
            if byte == b'\\' {
                pos += 2;
                col += 2;
                continue;
            }
            if byte == b'"' {
                *in_double_quote = false;
            }
            pos += 1;
            if (byte & 0b1100_0000) != 0b1000_0000 {
                col += 1;
            }
            continue;
        }
        if *in_single_quote {
            if byte == b'\'' {
                if bytes.get(pos + 1) == Some(&b'\'') {
                    pos += 2;
                    col += 2;
                    continue;
                }
                *in_single_quote = false;
            }
            pos += 1;
            if (byte & 0b1100_0000) != 0b1000_0000 {
                col += 1;
            }
            continue;
        }

        if byte == b'"' {
            *in_double_quote = true;
        } else if byte == b'\'' {
            *in_single_quote = true;
        } else if byte == b'#' {
            let preceded_by_space = pos == 0
                || bytes
                    .get(pos.saturating_sub(1))
                    .is_some_and(|&prev| prev == b' ' || prev == b'\t');
            if preceded_by_space {
                violations.push(LexViolation {
                    kind: ViolationKind::HashComment,
                    line: line_number,
                    column: col,
                });
                return;
            }
        } else if (byte == b'|' || byte == b'>')
            && (pos == 0
                || bytes
                    .get(pos.saturating_sub(1))
                    .is_some_and(|&prev| prev == b' ' || prev == b'\t' || prev == b':'))
        {
            let rest = line_str.get(pos + 1..).unwrap_or("");
            if let Some(comment_rel) = is_yaml_block_scalar_header(rest) {
                if rest.as_bytes().get(comment_rel) == Some(&b'#') {
                    violations.push(LexViolation {
                        kind: ViolationKind::HashComment,
                        line: line_number,
                        column: col + 1 + comment_rel,
                    });
                }
                *block_parent_indent = Some(indent);
                return;
            }
        }

        pos += 1;
        if (byte & 0b1100_0000) != 0b1000_0000 {
            col += 1;
        }
    }
}

fn scan_yaml(source: &str) -> Vec<LexViolation> {
    let mut violations = Vec::new();
    let mut in_double_quote = false;
    let mut in_single_quote = false;
    let mut block_parent_indent = None;

    for (index, line_str) in source.split('\n').enumerate() {
        scan_yaml_line(
            line_str,
            index + 1,
            &mut in_double_quote,
            &mut in_single_quote,
            &mut block_parent_indent,
            &mut violations,
        );
    }

    violations
}

fn consume_powershell_here_string(cursor: &mut Cursor<'_>, closing_quote: u8) {
    cursor.advance_bytes(2);
    cursor.skip_to_line_end();
    cursor.advance_byte();
    while !cursor.is_eof() {
        if cursor.column == 1
            && cursor.peek() == Some(closing_quote)
            && cursor.peek_at(1) == Some(b'@')
        {
            cursor.advance_bytes(2);
            break;
        }
        cursor.skip_to_line_end();
        cursor.advance_byte();
    }
}

fn scan_powershell(source: &str) -> Vec<LexViolation> {
    let mut cursor = Cursor::new(source);
    let mut violations = Vec::new();

    while let Some(byte) = cursor.peek() {
        if cursor.starts_with(b"@\"") && matches!(cursor.peek_at(2), Some(b'\n' | b'\r')) {
            consume_powershell_here_string(&mut cursor, b'"');
            continue;
        }
        if cursor.starts_with(b"@'") && matches!(cursor.peek_at(2), Some(b'\n' | b'\r')) {
            consume_powershell_here_string(&mut cursor, b'\'');
            continue;
        }
        if byte == b'"' {
            cursor.advance_byte();
            while let Some(inner) = cursor.advance_byte() {
                if inner == b'`' {
                    cursor.advance_byte();
                } else if inner == b'"' {
                    break;
                }
            }
            continue;
        }
        if byte == b'\'' {
            cursor.advance_byte();
            while let Some(inner) = cursor.advance_byte() {
                if inner == b'\'' {
                    if cursor.peek() == Some(b'\'') {
                        cursor.advance_byte();
                    } else {
                        break;
                    }
                }
            }
            continue;
        }
        if cursor.starts_with(b"<#") {
            violations.push(LexViolation {
                kind: ViolationKind::BlockComment,
                line: cursor.line,
                column: cursor.column,
            });
            cursor.advance_bytes(2);
            while !cursor.is_eof() {
                if cursor.starts_with(b"#>") {
                    cursor.advance_bytes(2);
                    break;
                }
                cursor.advance_byte();
            }
            continue;
        }
        if byte == b'#' {
            violations.push(LexViolation {
                kind: ViolationKind::HashComment,
                line: cursor.line,
                column: cursor.column,
            });
            cursor.skip_to_line_end();
            continue;
        }
        cursor.advance_byte();
    }

    violations
}
