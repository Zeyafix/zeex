use std::fmt::Write as _;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangelogSectionKind {
    Fixed,
    Added,
    Changed,
    Removed,
}

impl ChangelogSectionKind {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Fixed => "Fixed",
            Self::Added => "Added",
            Self::Changed => "Changed",
            Self::Removed => "Removed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogSection {
    pub kind: ChangelogSectionKind,
    pub title: String,
    pub items: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StructuredChangelog {
    #[serde(default)]
    pub sections: Vec<ChangelogSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_notes: Vec<String>,
}

impl StructuredChangelog {
    #[must_use]
    pub const fn is_structured(&self) -> bool {
        !self.sections.is_empty()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.sections.is_empty() && self.fallback_notes.is_empty()
    }

    #[must_use]
    pub fn render_plain(&self) -> String {
        let mut out = String::new();
        if !self.sections.is_empty() {
            for (idx, section) in self.sections.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                let _ = writeln!(out, "{}", section.title);
                for item in &section.items {
                    let _ = writeln!(out, "• {item}");
                }
            }
            return out.trim_end().to_owned();
        }
        for line in &self.fallback_notes {
            let _ = writeln!(out, "{line}");
        }
        out.trim_end().to_owned()
    }
}

fn classify_heading(line: &str) -> Option<ChangelogSectionKind> {
    let trimmed = line.trim();
    if !trimmed.starts_with('#') {
        return None;
    }
    let heading = trimmed
        .trim_start_matches('#')
        .trim()
        .trim_end_matches(':')
        .trim()
        .to_ascii_lowercase();
    match heading.as_str() {
        "fixed" | "bug fixes" | "fixes" | "what's fixed" | "whats fixed" => {
            Some(ChangelogSectionKind::Fixed)
        }
        "added" | "new" | "new features" | "features" | "what's added" | "whats added" => {
            Some(ChangelogSectionKind::Added)
        }
        "changed" | "improvements" | "updates" | "what's changed" | "whats changed" => {
            Some(ChangelogSectionKind::Changed)
        }
        "removed" | "deprecated" | "what's removed" | "whats removed" => {
            Some(ChangelogSectionKind::Removed)
        }
        _ => None,
    }
}

fn extract_bullet(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))?;
    let clean = rest.trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

#[must_use]
pub fn parse_changelog(body: &str) -> StructuredChangelog {
    let mut fixed = Vec::new();
    let mut added = Vec::new();
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let mut current: Option<ChangelogSectionKind> = None;

    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            current = classify_heading(trimmed);
            continue;
        }
        if let Some(kind) = current {
            let target = match kind {
                ChangelogSectionKind::Fixed => &mut fixed,
                ChangelogSectionKind::Added => &mut added,
                ChangelogSectionKind::Changed => &mut changed,
                ChangelogSectionKind::Removed => &mut removed,
            };
            if let Some(item) = extract_bullet(raw_line) {
                target.push(item);
            } else if raw_line.starts_with("  ") || raw_line.starts_with('\t') {
                if let Some(last) = target.last_mut() {
                    last.push(' ');
                    last.push_str(trimmed);
                }
            } else {
                target.push(trimmed.to_owned());
            }
        }
    }

    let mut sections = Vec::new();
    for (kind, items) in [
        (ChangelogSectionKind::Fixed, fixed),
        (ChangelogSectionKind::Added, added),
        (ChangelogSectionKind::Changed, changed),
        (ChangelogSectionKind::Removed, removed),
    ] {
        if !items.is_empty() {
            sections.push(ChangelogSection {
                kind,
                title: kind.title().to_owned(),
                items,
            });
        }
    }

    if !sections.is_empty() {
        return StructuredChangelog {
            sections,
            fallback_notes: Vec::new(),
        };
    }

    let fallback_notes: Vec<String> = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("```"))
        .map(|line| {
            line.trim_start_matches('#')
                .trim()
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .map_or_else(
                    || line.trim_start_matches('#').trim().to_owned(),
                    |bullet| format!("• {}", bullet.trim()),
                )
        })
        .filter(|line| !line.is_empty())
        .collect();

    StructuredChangelog {
        sections: Vec::new(),
        fallback_notes,
    }
}

#[must_use]
pub fn format_structured_release_notes(
    fixed: &[String],
    added: &[String],
    changed: &[String],
    removed: &[String],
) -> String {
    let mut out = String::new();
    for (title, items) in [
        ("Fixed", fixed),
        ("Added", added),
        ("Changed", changed),
        ("Removed", removed),
    ] {
        if items.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = writeln!(out, "## {title}\n");
        for item in items {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                let _ = writeln!(out, "- {trimmed}");
            }
        }
    }
    out
}

#[must_use]
pub fn classify_conventional_subject(subject: &str) -> Option<(ChangelogSectionKind, String)> {
    let trimmed = subject.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("Merge ")
        || trimmed.starts_with("Release ")
        || trimmed.starts_with("chore(release)")
    {
        return None;
    }
    let without_pr = strip_trailing_pr_number(trimmed);
    let Some((prefix, summary)) = without_pr.split_once(':') else {
        return Some((ChangelogSectionKind::Changed, capitalize_first(without_pr)));
    };
    let clean_summary = summary.trim();
    if clean_summary.is_empty() {
        return None;
    }
    let commit_type = prefix
        .split('(')
        .next()
        .unwrap_or(prefix)
        .trim_end_matches('!')
        .trim()
        .to_ascii_lowercase();
    let lower_summary = clean_summary.to_ascii_lowercase();
    let kind = if lower_summary.starts_with("remove ") || lower_summary.starts_with("drop ") {
        ChangelogSectionKind::Removed
    } else {
        match commit_type.as_str() {
            "fix" => ChangelogSectionKind::Fixed,
            "feat" => ChangelogSectionKind::Added,
            "revert" => ChangelogSectionKind::Removed,
            "perf" | "refactor" | "build" | "ci" | "docs" | "style" | "chore" | "test" => {
                ChangelogSectionKind::Changed
            }
            _ => ChangelogSectionKind::Changed,
        }
    };
    Some((kind, capitalize_first(clean_summary)))
}

fn strip_trailing_pr_number(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(without_close) = trimmed.strip_suffix(')') else {
        return trimmed;
    };
    let Some((head, digits)) = without_close.rsplit_once(" (#") else {
        return trimmed;
    };
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        head.trim_end()
    } else {
        trimmed
    }
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => {
            let mut out = String::with_capacity(text.len());
            for ch in first.to_uppercase() {
                out.push(ch);
            }
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}
