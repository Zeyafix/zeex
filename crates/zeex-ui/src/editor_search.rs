use serde::{Deserialize, Serialize};
use zeex_core::{DEFAULT_MAX_TEXT_SEARCH_MATCHES, TextSearchMatch, search_text_case_insensitive};

use crate::{Palette, ThemeMode};

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SearchHighlightPalette {
    pub match_bg: u32,
    pub match_fg: u32,
    pub active_match_bg: u32,
    pub active_match_fg: u32,
    pub no_match_fg: u32,
}

impl SearchHighlightPalette {
    pub const LIGHT: Self = Self {
        match_bg: 0xDC_E8_C2,
        match_fg: Palette::LIGHT.ink,
        active_match_bg: Palette::LIGHT.action,
        active_match_fg: Palette::LIGHT.surface,
        no_match_fg: Palette::LIGHT.danger,
    };

    pub const DARK: Self = Self {
        match_bg: 0x3D_4B_30,
        match_fg: Palette::DARK.ink,
        active_match_bg: Palette::DARK.action,
        active_match_fg: Palette::DARK.surface,
        no_match_fg: Palette::DARK.danger,
    };

    #[must_use]
    pub const fn for_theme(theme: ThemeMode) -> Self {
        match theme {
            ThemeMode::Light => Self::LIGHT,
            ThemeMode::Dark => Self::DARK,
        }
    }

    #[must_use]
    pub fn for_palette(palette: Palette) -> Self {
        if palette == Palette::DARK {
            Self::DARK
        } else {
            Self::LIGHT
        }
    }
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EditorSearchStyle {
    pub light: SearchHighlightPalette,
    pub dark: SearchHighlightPalette,
}

pub const EDITOR_SEARCH_STYLE: EditorSearchStyle = EditorSearchStyle {
    light: SearchHighlightPalette::LIGHT,
    dark: SearchHighlightPalette::DARK,
};

#[must_use]
pub const fn step_match_index(
    current: Option<usize>,
    total: usize,
    forward: bool,
) -> Option<usize> {
    if total == 0 {
        return None;
    }
    match current {
        None => Some(if forward { 0 } else { total - 1 }),
        Some(idx) if idx >= total => Some(if forward { 0 } else { total - 1 }),
        Some(idx) if forward => Some((idx + 1) % total),
        Some(0) => Some(total - 1),
        Some(idx) => Some(idx - 1),
    }
}

#[must_use]
pub fn choose_initial_match_index(matches: &[TextSearchMatch], caret_utf16: u32) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    matches
        .iter()
        .position(|matched| matched.utf16_start >= caret_utf16)
        .or(Some(0))
}

#[must_use]
pub fn format_match_counter(
    query: &str,
    total: usize,
    active_index: Option<usize>,
    truncated: bool,
) -> String {
    if query.is_empty() {
        return String::new();
    }
    if total == 0 {
        return String::from("0 / 0");
    }
    let current = active_index.map_or(1, |idx| idx.min(total.saturating_sub(1)).saturating_add(1));
    if truncated {
        format!("{current} / {total}+")
    } else {
        format!("{current} / {total}")
    }
}

#[must_use]
pub fn format_match_counter_with_scope(
    query: &str,
    total: usize,
    active_index: Option<usize>,
    truncated: bool,
    window_scoped: bool,
) -> String {
    let base = format_match_counter(query, total, active_index, truncated);
    if base.is_empty() || !window_scoped {
        base
    } else {
        format!("{base} · Window")
    }
}

#[must_use]
pub fn format_match_accessible_status(
    query: &str,
    total: usize,
    active_index: Option<usize>,
    truncated: bool,
    window_scoped: bool,
) -> String {
    if query.is_empty() {
        return String::new();
    }
    if total == 0 {
        return if window_scoped {
            String::from("No matches in current window")
        } else {
            String::from("No matches found")
        };
    }
    let current = active_index.map_or(1, |idx| idx.min(total.saturating_sub(1)).saturating_add(1));
    let suffix = if window_scoped {
        " in current window"
    } else {
        ""
    };
    if truncated {
        format!("Match {current} of {total}+{suffix}")
    } else {
        format!("Match {current} of {total}{suffix}")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorSearchSession {
    open: bool,
    query: String,
    matches: Vec<TextSearchMatch>,
    truncated: bool,
    active_index: Option<usize>,
    window_scoped: bool,
}

impl EditorSearchSession {
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    #[must_use]
    pub fn matches(&self) -> &[TextSearchMatch] {
        &self.matches
    }

    #[must_use]
    pub const fn truncated(&self) -> bool {
        self.truncated
    }

    #[must_use]
    pub const fn active_index(&self) -> Option<usize> {
        self.active_index
    }

    #[must_use]
    pub const fn window_scoped(&self) -> bool {
        self.window_scoped
    }

    pub fn set_window_scoped(&mut self, window_scoped: bool) {
        self.window_scoped = window_scoped;
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.matches.clear();
        self.truncated = false;
        self.active_index = None;
    }

    pub fn reset(&mut self) {
        self.close();
        self.window_scoped = false;
    }

    pub fn clear_query(&mut self) {
        self.query.clear();
        self.matches.clear();
        self.truncated = false;
        self.active_index = None;
    }

    pub fn set_query(&mut self, query: impl Into<String>, content: &str, caret_utf16: u32) {
        self.query = query.into();
        self.recompute(content, Some(caret_utf16));
    }

    pub fn refresh_content(&mut self, content: &str, caret_utf16: u32) {
        if !self.open {
            return;
        }
        let anchor = self
            .active_match()
            .map_or(caret_utf16, |matched| matched.utf16_start);
        self.recompute(content, Some(anchor));
    }

    pub fn step(&mut self, forward: bool) -> Option<TextSearchMatch> {
        self.active_index = step_match_index(self.active_index, self.matches.len(), forward);
        self.active_match()
    }

    #[must_use]
    pub fn active_match(&self) -> Option<TextSearchMatch> {
        self.active_index
            .and_then(|idx| self.matches.get(idx).copied())
    }

    #[must_use]
    pub fn is_no_match(&self) -> bool {
        !self.query.is_empty() && self.matches.is_empty()
    }

    #[must_use]
    pub fn can_step(&self) -> bool {
        !self.matches.is_empty()
    }

    #[must_use]
    pub fn counter_label(&self) -> String {
        format_match_counter_with_scope(
            &self.query,
            self.matches.len(),
            self.active_index,
            self.truncated,
            self.window_scoped,
        )
    }

    #[must_use]
    pub fn accessible_status(&self) -> String {
        format_match_accessible_status(
            &self.query,
            self.matches.len(),
            self.active_index,
            self.truncated,
            self.window_scoped,
        )
    }

    fn recompute(&mut self, content: &str, anchor_utf16: Option<u32>) {
        if self.query.is_empty() {
            self.matches.clear();
            self.truncated = false;
            self.active_index = None;
            return;
        }
        let found =
            search_text_case_insensitive(content, &self.query, DEFAULT_MAX_TEXT_SEARCH_MATCHES);
        self.matches = found.matches;
        self.truncated = found.truncated;
        self.active_index = choose_initial_match_index(&self.matches, anchor_utf16.unwrap_or(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(rgb: u32) -> f64 {
        let [_, r, g, b] = rgb.to_be_bytes();
        let linear = |channel: u8| {
            let srgb = f64::from(channel) / 255.0;
            if srgb <= 0.03928 {
                srgb / 12.92
            } else {
                ((srgb + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }

    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn highlight_palettes_meet_accessible_contrast_and_distinctness() {
        for (theme, palette) in [
            (ThemeMode::Light, Palette::LIGHT),
            (ThemeMode::Dark, Palette::DARK),
        ] {
            let colors = SearchHighlightPalette::for_theme(theme);
            assert_eq!(SearchHighlightPalette::for_palette(palette), colors);
            assert_ne!(colors.match_bg, colors.active_match_bg);
            assert_ne!(colors.match_bg, palette.surface);
            assert_ne!(colors.active_match_bg, palette.surface);
            assert!(contrast_ratio(colors.match_bg, colors.match_fg) >= 4.5);
            assert!(contrast_ratio(colors.active_match_bg, colors.active_match_fg) >= 4.5);
            assert!(contrast_ratio(palette.surface, colors.no_match_fg) >= 4.5);
        }
    }

    #[test]
    fn steps_wraps_and_formats_status_across_empty_unmatched_and_window_states() {
        assert_eq!(step_match_index(None, 0, true), None);
        assert_eq!(step_match_index(None, 3, true), Some(0));
        assert_eq!(step_match_index(None, 3, false), Some(2));
        assert_eq!(step_match_index(Some(2), 3, true), Some(0));
        assert_eq!(step_match_index(Some(0), 3, false), Some(2));

        let mut session = EditorSearchSession::default();
        session.open();
        assert_eq!(session.counter_label(), "");
        assert_eq!(session.accessible_status(), "");
        assert!(!session.is_no_match());
        assert!(!session.can_step());

        let content = "Alpha beta ALPHA gamma alpha";
        session.set_query("alpha", content, 7);
        assert_eq!(session.matches().len(), 3);
        assert_eq!(session.active_index(), Some(1));
        assert_eq!(session.counter_label(), "2 / 3");
        assert_eq!(session.accessible_status(), "Match 2 of 3");
        assert!(session.can_step());

        let next = session.step(true);
        assert_eq!(next.map(|m| m.utf16_start), Some(23));
        assert_eq!(session.counter_label(), "3 / 3");

        let wrapped = session.step(true);
        assert_eq!(wrapped.map(|m| m.utf16_start), Some(0));
        assert_eq!(session.counter_label(), "1 / 3");

        let prev_wrapped = session.step(false);
        assert_eq!(prev_wrapped.map(|m| m.utf16_start), Some(23));
        assert_eq!(session.counter_label(), "3 / 3");

        session.set_window_scoped(true);
        assert_eq!(session.counter_label(), "3 / 3 · Window");
        assert_eq!(
            session.accessible_status(),
            "Match 3 of 3 in current window"
        );

        session.set_query("missing", content, 0);
        assert!(session.is_no_match());
        assert!(!session.can_step());
        assert_eq!(session.counter_label(), "0 / 0 · Window");
        assert_eq!(session.accessible_status(), "No matches in current window");

        session.refresh_content("missing once now", 0);
        assert_eq!(session.matches().len(), 1);
        assert_eq!(session.counter_label(), "1 / 1 · Window");

        session.close();
        assert!(!session.is_open());
        assert_eq!(session.query(), "");
        assert_eq!(session.matches(), []);
        assert_eq!(session.counter_label(), "");
    }
}
