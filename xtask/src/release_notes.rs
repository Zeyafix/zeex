use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use zeex_core::{
    ChangelogSectionKind, classify_conventional_subject, format_structured_release_notes,
};

use crate::{Result, git};

pub(crate) fn build_structured_notes_from_subjects<I, S>(subjects: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut fixed = Vec::new();
    let mut added = Vec::new();
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let mut seen = BTreeSet::new();

    for subject in subjects {
        let Some((kind, entry)) = classify_conventional_subject(subject.as_ref()) else {
            continue;
        };
        let key = format!("{kind:?}:{entry}");
        if !seen.insert(key) {
            continue;
        }
        match kind {
            ChangelogSectionKind::Fixed => fixed.push(entry),
            ChangelogSectionKind::Added => added.push(entry),
            ChangelogSectionKind::Changed => changed.push(entry),
            ChangelogSectionKind::Removed => removed.push(entry),
        }
    }

    let rendered = format_structured_release_notes(&fixed, &added, &changed, &removed);
    if rendered.is_empty() {
        format_structured_release_notes(&[], &[], &[String::from("Maintenance release")], &[])
    } else {
        rendered
    }
}

fn collect_release_subjects(tag: &str, since: Option<&str>) -> Result<Vec<String>> {
    let previous = match since {
        Some(rev) => Some(rev.to_owned()),
        None => git(&[
            "describe",
            "--tags",
            "--abbrev=0",
            "--match",
            "v*",
            &format!("{tag}^"),
        ])
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty()),
    };
    let range = match previous {
        Some(prev) => format!("{prev}..{tag}"),
        None => tag.to_owned(),
    };
    let log = git(&["log", "--no-merges", "--format=%s", &range])?;
    Ok(log.lines().map(str::to_owned).collect())
}

pub(crate) fn run(tag: &str, since: Option<&str>, output: Option<&Path>) -> Result {
    let subjects = collect_release_subjects(tag, since)?;
    let notes = build_structured_notes_from_subjects(&subjects);
    if let Some(path) = output {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, &notes)?;
    } else {
        print!("{notes}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeex_core::parse_changelog;

    #[test]
    fn generates_and_roundtrips_structured_release_notes() {
        let subjects = [
            "fix(editor): preserve scroll position on reload (#150)",
            "feat(update): add in-app updates with changelog (#171)",
            "perf(listing): speed up large folder paging (#161)",
            "refactor(ui): remove legacy sidebar layout (#140)",
            "Merge branch 'nightly' into main",
        ];
        let notes = build_structured_notes_from_subjects(subjects);
        let parsed = parse_changelog(&notes);
        assert!(parsed.is_structured());
        assert_eq!(parsed.sections.len(), 4);
        assert!(notes.contains("## Fixed"));
        assert!(notes.contains("- Preserve scroll position on reload"));
        assert!(notes.contains("## Added"));
        assert!(notes.contains("- Add in-app updates with changelog"));
        assert!(notes.contains("## Changed"));
        assert!(notes.contains("- Speed up large folder paging"));
        assert!(notes.contains("## Removed"));
        assert!(notes.contains("- Remove legacy sidebar layout"));
        assert!(!notes.contains("Merge branch"));
    }
}
