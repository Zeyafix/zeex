use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_TEXT_SEARCH_MATCHES: u32 = 1_000;
pub const MAX_TEXT_SEARCH_MATCHES: u32 = 10_000;
pub const MAX_TEXT_SEARCH_QUERY_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TextSearchMatch {
    pub byte_start: u64,
    pub byte_end: u64,
    pub line: u32,
    pub column: u32,
    pub utf16_start: u32,
    pub utf16_end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TextSearchTarget {
    #[serde(rename_all = "camelCase")]
    Document { document_id: String },
    #[serde(rename_all = "camelCase")]
    Path {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset_bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TextSearchScope {
    #[serde(rename_all = "camelCase")]
    EditableDocument {
        document_id: String,
    },
    FileFull,
    #[serde(rename_all = "camelCase")]
    FileWindow {
        byte_offset: u64,
        next_byte_offset: u64,
        total_bytes: u64,
        has_more: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TextSearchResult {
    pub relative_path: String,
    pub query: String,
    pub scope: TextSearchScope,
    pub matches: Vec<TextSearchMatch>,
    pub truncated: bool,
    pub max_matches: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextSearchMatches {
    pub matches: Vec<TextSearchMatch>,
    pub truncated: bool,
}

#[derive(Clone, Copy)]
struct TokenSpan {
    byte_start: u64,
    byte_end: u64,
    line: u32,
    column: u32,
    utf16_start: u32,
    utf16_end: u32,
}

#[derive(Clone, Copy, Default)]
struct FoldedOrigin {
    is_token_start: bool,
    byte_start: u64,
    line: u32,
    column: u32,
    utf16_start: u32,
}

struct SearchScanner<'a> {
    query: &'a [char],
    lps: Vec<usize>,
    ring: Vec<FoldedOrigin>,
    folded_pos: usize,
    state: usize,
    limit: usize,
    matches: Vec<TextSearchMatch>,
    truncated: bool,
}

impl<'a> SearchScanner<'a> {
    fn new(query: &'a [char], limit: usize) -> Self {
        let query_len = query.len();
        Self {
            query,
            lps: build_kmp_prefix_table(query),
            ring: vec![FoldedOrigin::default(); query_len],
            folded_pos: 0,
            state: 0,
            limit,
            matches: Vec::new(),
            truncated: false,
        }
    }

    fn feed_token(&mut self, folded: &[char], span: TokenSpan) -> bool {
        let query_len = self.query.len();
        let token_len = folded.len();
        for (idx, &ch) in folded.iter().enumerate() {
            let is_token_start = idx == 0;
            let is_token_end = idx + 1 == token_len;
            let slot_idx = self.folded_pos % query_len;
            if let Some(slot) = self.ring.get_mut(slot_idx) {
                *slot = FoldedOrigin {
                    is_token_start,
                    byte_start: span.byte_start,
                    line: span.line,
                    column: span.column,
                    utf16_start: span.utf16_start,
                };
            }

            while self.state > 0 && self.query.get(self.state) != Some(&ch) {
                self.state = self.lps.get(self.state - 1).copied().unwrap_or(0);
            }
            if self.query.get(self.state) == Some(&ch) {
                self.state += 1;
            }

            if self.state == query_len {
                let start_pos = self.folded_pos + 1 - query_len;
                let start_origin = self.ring.get(start_pos % query_len).copied();
                if is_token_end && start_origin.is_some_and(|origin| origin.is_token_start) {
                    if let Some(origin) = start_origin {
                        if self.matches.len() < self.limit {
                            self.matches.push(TextSearchMatch {
                                byte_start: origin.byte_start,
                                byte_end: span.byte_end,
                                line: origin.line,
                                column: origin.column,
                                utf16_start: origin.utf16_start,
                                utf16_end: span.utf16_end,
                            });
                            self.state = 0;
                        } else {
                            self.truncated = true;
                            return false;
                        }
                    }
                } else {
                    self.state = self.lps.get(self.state - 1).copied().unwrap_or(0);
                }
            }

            self.folded_pos = self.folded_pos.wrapping_add(1);
        }
        true
    }
}

fn fold_char(ch: char) -> ([char; 3], usize) {
    if ch.is_ascii() {
        return ([ch.to_ascii_lowercase(), '\0', '\0'], 1);
    }
    match ch {
        'ß' | 'ẞ' => (['s', 's', '\0'], 2),
        'ς' => (['σ', '\0', '\0'], 1),
        'ſ' => (['s', '\0', '\0'], 1),
        'ﬀ' => (['f', 'f', '\0'], 2),
        'ﬁ' => (['f', 'i', '\0'], 2),
        'ﬂ' => (['f', 'l', '\0'], 2),
        'ﬃ' => (['f', 'f', 'i'], 3),
        'ﬄ' => (['f', 'f', 'l'], 3),
        'ﬅ' | 'ﬆ' => (['s', 't', '\0'], 2),
        _ => {
            let mut buf = ['\0'; 3];
            let mut len = 0;
            for lower in ch.to_lowercase() {
                if let Some(slot) = buf.get_mut(len) {
                    *slot = lower;
                    len += 1;
                }
            }
            (buf, len)
        }
    }
}

fn fold_query(query: &str) -> Vec<char> {
    let mut folded = Vec::with_capacity(query.len());
    let mut chars = query.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' && chars.peek() == Some(&'\n') {
            let _ = chars.next();
            folded.push('\n');
            continue;
        }
        let (buf, len) = fold_char(ch);
        if let Some(slice) = buf.get(..len) {
            folded.extend_from_slice(slice);
        }
    }
    folded
}

fn build_kmp_prefix_table(pattern: &[char]) -> Vec<usize> {
    let mut lps = vec![0_usize; pattern.len()];
    let mut prefix_len = 0_usize;
    let mut idx = 1_usize;
    while idx < pattern.len() {
        let current = pattern.get(idx);
        while prefix_len > 0 && pattern.get(prefix_len) != current {
            prefix_len = lps.get(prefix_len - 1).copied().unwrap_or(0);
        }
        if pattern.get(prefix_len) == current {
            prefix_len += 1;
        }
        if let Some(slot) = lps.get_mut(idx) {
            *slot = prefix_len;
        }
        idx += 1;
    }
    lps
}

#[must_use]
pub fn search_text_case_insensitive(
    content: &str,
    query: &str,
    max_matches: u32,
) -> TextSearchMatches {
    let folded_query = fold_query(query);
    if folded_query.is_empty() || content.is_empty() {
        return TextSearchMatches::default();
    }

    let limit = usize::try_from(max_matches.min(MAX_TEXT_SEARCH_MATCHES)).unwrap_or(0);
    let mut scanner = SearchScanner::new(&folded_query, limit);
    let bytes = content.as_bytes();
    let mut chars = content.char_indices().peekable();
    let mut line = 1_u32;
    let mut column = 1_u32;
    let mut utf16_offset = 0_u32;

    while let Some((byte_idx, ch)) = chars.next() {
        let byte_start = u64::try_from(byte_idx).unwrap_or(u64::MAX);
        let is_crlf = ch == '\r' && bytes.get(byte_idx.saturating_add(1)) == Some(&b'\n');
        let (folded_buf, folded_len, byte_end, utf16_len, advances_line) = if is_crlf {
            let _ = chars.next();
            (
                ['\n', '\0', '\0'],
                1_usize,
                byte_start.saturating_add(2),
                2_u32,
                true,
            )
        } else {
            let (buf, len) = fold_char(ch);
            let char_utf8_len = u64::try_from(ch.len_utf8()).unwrap_or(1);
            let char_utf16_len = u32::try_from(ch.len_utf16()).unwrap_or(1);
            (
                buf,
                len,
                byte_start.saturating_add(char_utf8_len),
                char_utf16_len,
                ch == '\n',
            )
        };

        let utf16_end = utf16_offset.saturating_add(utf16_len);
        let token_slice = folded_buf.get(..folded_len).unwrap_or(&[]);
        let span = TokenSpan {
            byte_start,
            byte_end,
            line,
            column,
            utf16_start: utf16_offset,
            utf16_end,
        };
        if !scanner.feed_token(token_slice, span) {
            break;
        }

        utf16_offset = utf16_end;
        if advances_line {
            line = line.saturating_add(1);
            column = 1;
        } else {
            column = column.saturating_add(1);
        }
    }

    TextSearchMatches {
        matches: scanner.matches,
        truncated: scanner.truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_ascii_and_cyrillic_case_insensitively() {
        let text = "Hello world\nПРИВЕТ, мир!\nПривет еще раз\nЁлка и ёлка и ЁЛКА";
        let hello = search_text_case_insensitive(text, "hElLo", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert!(!hello.truncated);
        assert_eq!(hello.matches.len(), 1);
        assert_eq!(
            hello.matches.first(),
            Some(&TextSearchMatch {
                byte_start: 0,
                byte_end: 5,
                line: 1,
                column: 1,
                utf16_start: 0,
                utf16_end: 5,
            })
        );

        let privet = search_text_case_insensitive(text, "привет", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(privet.matches.len(), 2);
        assert_eq!(
            privet.matches.first().map(|m| (m.line, m.column)),
            Some((2, 1))
        );
        assert_eq!(
            privet.matches.get(1).map(|m| (m.line, m.column)),
            Some((3, 1))
        );
        for matched in &privet.matches {
            let start = usize::try_from(matched.byte_start).unwrap_or(0);
            let end = usize::try_from(matched.byte_end).unwrap_or(0);
            assert!(text.is_char_boundary(start));
            assert!(text.is_char_boundary(end));
            assert_eq!(
                text.get(start..end).map(str::to_lowercase).as_deref(),
                Some("привет")
            );
        }

        let yolka = search_text_case_insensitive(text, "ёлка", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(yolka.matches.len(), 3);
        assert_eq!(
            yolka.matches.first().map(|m| (m.line, m.column)),
            Some((4, 1))
        );
    }

    #[test]
    fn computes_utf16_spans_for_surrogate_pairs_and_accented_latin() {
        let text = "A🚀Café\n🚀CAFÉ";
        let res = search_text_case_insensitive(text, "café", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(res.matches.len(), 2);
        assert_eq!(
            res.matches.first(),
            Some(&TextSearchMatch {
                byte_start: 5,
                byte_end: 10,
                line: 1,
                column: 3,
                utf16_start: 3,
                utf16_end: 7,
            })
        );
        assert_eq!(
            res.matches.get(1),
            Some(&TextSearchMatch {
                byte_start: 15,
                byte_end: 20,
                line: 2,
                column: 2,
                utf16_start: 10,
                utf16_end: 14,
            })
        );

        let rocket = search_text_case_insensitive(text, "🚀", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(rocket.matches.len(), 2);
        assert_eq!(
            rocket.matches.first().map(|m| (m.utf16_start, m.utf16_end)),
            Some((1, 3))
        );
        assert_eq!(
            rocket.matches.get(1).map(|m| (m.utf16_start, m.utf16_end)),
            Some((8, 10))
        );
    }

    #[test]
    fn handles_unicode_case_folding_without_splitting_characters() {
        let text = "Straße STRASSE STRAẞE";
        let full = search_text_case_insensitive(text, "strasse", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(full.matches.len(), 3);
        assert_eq!(
            full.matches.first(),
            Some(&TextSearchMatch {
                byte_start: 0,
                byte_end: 7,
                line: 1,
                column: 1,
                utf16_start: 0,
                utf16_end: 6,
            })
        );

        let single_s = search_text_case_insensitive("aßb", "s", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(single_s.matches, []);

        let double_s = search_text_case_insensitive("sß", "ss", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(double_s.matches.len(), 1);
        assert_eq!(
            double_s.matches.first().map(|m| (m.byte_start, m.byte_end)),
            Some((1, 3))
        );

        let triple_s = search_text_case_insensitive("ßß", "sss", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(triple_s.matches, []);

        let greek = search_text_case_insensitive("ΌΣΟΣ όσος", "σ", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(greek.matches.len(), 4);

        let dotted = search_text_case_insensitive("İ", "i", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(dotted.matches, []);
        let dotted_full = search_text_case_insensitive("İ", "İ", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(dotted_full.matches.len(), 1);
    }

    #[test]
    fn handles_crlf_and_lf_cleanly_without_splitting_newlines() {
        let crlf = "First\r\nSecond\r\nFIRST";
        let res = search_text_case_insensitive(crlf, "first", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(res.matches.len(), 2);
        assert_eq!(
            res.matches.get(1),
            Some(&TextSearchMatch {
                byte_start: 15,
                byte_end: 20,
                line: 3,
                column: 1,
                utf16_start: 15,
                utf16_end: 20,
            })
        );

        let multiline =
            search_text_case_insensitive(crlf, "first\nsecond", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(multiline.matches.len(), 1);
        assert_eq!(
            multiline.matches.first(),
            Some(&TextSearchMatch {
                byte_start: 0,
                byte_end: 13,
                line: 1,
                column: 1,
                utf16_start: 0,
                utf16_end: 13,
            })
        );

        let cr_only = search_text_case_insensitive(crlf, "\r", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(cr_only.matches, []);
    }

    #[test]
    fn matches_non_overlapping_and_enforces_match_limit() {
        let overlap = search_text_case_insensitive("aaaaa", "aa", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(overlap.matches.len(), 2);
        assert_eq!(
            overlap.matches.first().map(|m| (m.byte_start, m.byte_end)),
            Some((0, 2))
        );
        assert_eq!(
            overlap.matches.get(1).map(|m| (m.byte_start, m.byte_end)),
            Some((2, 4))
        );

        let bounded = search_text_case_insensitive("a a a a a", "a", 3);
        assert_eq!(bounded.matches.len(), 3);
        assert!(bounded.truncated);

        let exact = search_text_case_insensitive("a a a", "a", 3);
        assert_eq!(exact.matches.len(), 3);
        assert!(!exact.truncated);

        let empty = search_text_case_insensitive("abc", "", DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        assert_eq!(empty.matches, []);
        assert!(!empty.truncated);
    }
}
