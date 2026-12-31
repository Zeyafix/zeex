use std::error::Error;
use std::fs;

use zeex_core::{
    ClientKind, CoreCommand, CoreEvent, CoreRuntime, INTERNAL_TEMP_DIR_NAME, SessionId, ZeexError,
};

use super::support::{TempTestDir, TestResult};

fn range_command(
    session: &SessionId,
    tab: &zeex_core::TabId,
    path: &str,
    offset: u32,
    limit: u32,
    revision: Option<&str>,
) -> CoreCommand {
    CoreCommand::ListDirectoryRange {
        session_id: session.clone(),
        tab_id: tab.clone(),
        path: path.into(),
        range: zeex_core::DirectoryRange {
            offset,
            limit,
            revision: revision.map(String::from),
        },
    }
}

fn read_page(
    runtime: &mut CoreRuntime,
    command: CoreCommand,
) -> Result<zeex_core::DirectoryPage, Box<dyn Error>> {
    let CoreEvent::DirectoryRangeListed { page, .. } = runtime.execute(command)? else {
        return Err("missing directory page".into());
    };
    Ok(page)
}

#[test]
fn pages_match_full_listing_including_directories_unicode_and_selection_across_ranges() -> TestResult
{
    let temp = TempTestDir::create("pages")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("phone")?;
    let tab = runtime
        .sessions_mut()
        .create_session(id.clone(), ClientKind::Android)?
        .active_tab_id;
    let first = || range_command(&id, &tab, "", 0, 23, None);
    let empty = read_page(&mut runtime, first())?;
    assert_eq!((empty.total, empty.next_offset), (0, None));
    for i in 0..513 {
        fs::write(temp.path().join(format!("a-{i}.txt")), b"abc")?;
    }
    for name in ["Zoo", "äpfel", "Äther", "файлы", "東京", &"x".repeat(148)] {
        fs::create_dir(temp.path().join(name))?;
    }
    let full = runtime.root().list_directory("")?;
    let mut page = read_page(&mut runtime, first())?;
    assert_eq!(page.total as usize, full.len());
    let rev = page.revision.clone();
    let range = |offset| range_command(&id, &tab, "", offset, 23, Some(&rev));
    let mut rows = Vec::new();
    loop {
        assert_eq!(page.revision, rev);
        assert_eq!(page.offset as usize, rows.len());
        rows.extend(page.entries);
        let Some(offset) = page.next_offset else {
            break;
        };
        page = read_page(&mut runtime, range(offset))?;
    }
    assert_eq!(rows, full);
    for offset in [500, 0, 100, 23] {
        let page = read_page(&mut runtime, range(offset))?;
        assert_eq!(
            page.entries,
            full.iter()
                .skip(offset as usize)
                .take(23)
                .cloned()
                .collect::<Vec<_>>()
        );
    }
    let paths = ["a-1.txt", "a-90.txt"];
    runtime.sessions_mut().select_many(&id, paths)?;
    runtime.execute(CoreCommand::CreateFile {
        session_id: id.clone(),
        path: "a-0-new.txt".into(),
    })?;
    assert!(matches!(
        runtime.execute(range(0)),
        Err(ZeexError::StaleDirectory { .. })
    ));
    read_page(&mut runtime, first())?;
    let snapshot = runtime.sessions().session_snapshot(&id)?;
    assert_eq!(
        snapshot.tabs.first().ok_or("tab")?.selection.selected_paths,
        paths
    );
    assert_eq!(
        runtime.sessions_mut().select_all(&id)?.selected_paths.len(),
        full.len() + 1
    );
    assert_eq!(
        runtime.sessions_mut().clear_selection(&id)?.selected_paths,
        Vec::<String>::new()
    );
    Ok(())
}

#[test]
fn ranges_reject_invalid_limits_foreign_tabs_and_obsolete_navigation() -> TestResult {
    let temp = TempTestDir::create("ranges")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    runtime.root().create_directory("nested")?;
    let id = SessionId::new("reader")?;
    let tab = runtime.register_pc_session(id.clone())?.active_tab_id;
    let other = SessionId::new("observer")?;
    runtime.register_pc_session(other.clone())?;
    for (offset, limit) in [(0, 0), (0, zeex_core::MAX_DIRECTORY_ROWS + 1), (1, 1)] {
        assert!(matches!(
            runtime.execute(range_command(&id, &tab, "", offset, limit, None)),
            Err(ZeexError::InvalidDirectoryRange { .. })
        ));
    }
    assert!(
        runtime
            .execute(range_command(&id, &tab, "../", 0, 1, None))
            .is_err()
    );
    assert!(
        runtime
            .execute(range_command(&other, &tab, "", 0, 1, None))
            .is_err()
    );
    let page = read_page(&mut runtime, range_command(&id, &tab, "", 0, 1, None))?;
    let rev = Some(page.revision.as_str());
    assert!(matches!(
        runtime.execute(range_command(&id, &tab, "", u32::MAX, 1, rev)),
        Err(ZeexError::InvalidDirectoryRange { .. })
    ));
    let second = runtime.sessions_mut().open_tab(&id, "")?.tab_id;
    assert!(matches!(
        runtime.execute(range_command(&id, &second, "", 0, 1, rev)),
        Err(ZeexError::StaleDirectory { .. })
    ));
    let repeat = || range_command(&id, &tab, "", 0, 1, rev);
    assert_eq!(read_page(&mut runtime, repeat())?, page);
    runtime.sessions_mut().switch_tab(&id, &tab)?;
    runtime.sessions_mut().navigate_to(&id, "nested")?;
    runtime.sessions_mut().navigate_up(&id)?;
    assert!(matches!(
        runtime.execute(repeat()),
        Err(ZeexError::StaleDirectory { .. })
    ));
    runtime.sessions_mut().close_tab(&id, &tab)?;
    assert!(matches!(
        runtime.execute(repeat()),
        Err(ZeexError::NotFound { .. })
    ));
    Ok(())
}

#[test]
fn remote_rename_trash_and_restore_expire_pages_without_retargeting_selection() -> TestResult {
    let temp = TempTestDir::create("stale")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    runtime.root().create_directory("work")?;
    runtime.root().create_file("work/before")?;
    let reader = SessionId::new("reader")?;
    let tab = runtime.register_pc_session(reader.clone())?.active_tab_id;
    runtime.sessions_mut().navigate_to(&reader, "work")?;
    let actor = SessionId::new("actor")?;
    runtime.register_pc_session(actor.clone())?;
    runtime.sessions_mut().select_only(&reader, "work/before")?;
    let first = || range_command(&reader, &tab, "work", 0, 1, None);
    let stale = |runtime: &mut CoreRuntime, rev: &str| {
        assert!(matches!(
            runtime.execute(range_command(&reader, &tab, "work", 0, 1, Some(rev))),
            Err(ZeexError::StaleDirectory { .. })
        ));
    };
    let page = read_page(&mut runtime, first())?;
    runtime.execute(CoreCommand::RenameEntry {
        session_id: actor.clone(),
        from_path: "work/before".into(),
        to_path: "work/after".into(),
    })?;
    stale(&mut runtime, &page.revision);
    assert_eq!(
        runtime
            .sessions()
            .session_snapshot(&reader)?
            .tabs
            .first()
            .ok_or("tab")?
            .selection
            .selected_paths,
        Vec::<String>::new()
    );
    let page = read_page(&mut runtime, first())?;
    let CoreEvent::TrashItemsMoved { items, .. } = runtime.execute(CoreCommand::MoveToTrash {
        session_id: actor.clone(),
        paths: vec!["work/after".into()],
    })?
    else {
        return Err("trash".into());
    };
    stale(&mut runtime, &page.revision);
    let page = read_page(&mut runtime, first())?;
    assert_eq!(page.total, 0);
    runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: actor,
        item_ids: items.into_iter().map(|item| item.id).collect(),
        conflict_resolution: None,
    })?;
    stale(&mut runtime, &page.revision);
    assert_eq!(read_page(&mut runtime, first())?.total, 1);
    assert_eq!(
        runtime
            .sessions()
            .session_snapshot(&reader)?
            .tabs
            .first()
            .ok_or("tab")?
            .selection
            .selected_paths,
        Vec::<String>::new()
    );
    Ok(())
}

#[test]
fn evicted_pages_require_refresh_and_recent_tabs_keep_their_index() -> TestResult {
    let temp = TempTestDir::create("eviction")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("reader")?;
    let first = runtime.register_pc_session(id.clone())?.active_tab_id;
    let mut tabs = Vec::new();
    for _ in 0..8 {
        let tab = runtime.sessions_mut().open_tab(&id, "")?.tab_id;
        let page = read_page(&mut runtime, range_command(&id, &tab, "", 0, 1, None))?;
        tabs.push(range_command(&id, &tab, "", 0, 1, Some(&page.revision)));
    }
    let recent = tabs.first().ok_or("first tab")?.clone();
    read_page(&mut runtime, recent.clone())?;
    read_page(&mut runtime, range_command(&id, &first, "", 0, 1, None))?;
    let expired = tabs.get(1).ok_or("second tab")?.clone();
    assert!(matches!(
        runtime.execute(expired),
        Err(ZeexError::StaleDirectory { .. })
    ));
    read_page(&mut runtime, recent)?;
    assert_eq!(
        runtime.sessions().directory_listing_stats().indexes_built,
        9
    );
    Ok(())
}

#[test]
fn cancelled_directory_scan_stops_between_entries_and_can_be_retried() -> TestResult {
    let temp = TempTestDir::create("interrupted-scan")?;
    for i in 0..128 {
        fs::write(temp.path().join(format!("file-{i}")), b"")?;
    }
    let mut runtime = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("reader")?;
    let tab = runtime.register_pc_session(id.clone())?.active_tab_id;
    let read = runtime.sessions_mut().begin_directory_read(
        id.clone(),
        tab.clone(),
        String::new(),
        zeex_core::DirectoryRange {
            offset: 0,
            limit: 1,
            revision: None,
        },
    )?;
    let checks = std::cell::Cell::new(0);
    let result = read.run(|| {
        checks.set(checks.get() + 1);
        checks.get() == 8
    });
    assert!(matches!(result, Err(ZeexError::StaleDirectory { .. })));
    assert_eq!(checks.get(), 8);
    assert_eq!(
        runtime.sessions().directory_listing_stats().indexes_built,
        0
    );
    let page = read_page(&mut runtime, range_command(&id, &tab, "", 0, 1, None))?;
    assert_eq!(page.total, 128);
    assert_eq!(
        runtime.sessions().directory_listing_stats().indexes_built,
        1
    );
    Ok(())
}

#[test]
fn obsolete_reads_cannot_publish_after_navigation_mutation_close_or_disconnect() -> TestResult {
    let temp = TempTestDir::create("late-directory")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    runtime.root().create_directory("sub")?;
    let id = SessionId::new("reader")?;
    let tab = runtime.register_pc_session(id.clone())?.active_tab_id;
    let begin = |runtime: &mut CoreRuntime| {
        runtime.sessions_mut().begin_directory_read(
            id.clone(),
            tab.clone(),
            String::new(),
            zeex_core::DirectoryRange {
                offset: 0,
                limit: 1,
                revision: None,
            },
        )
    };
    let reject = |runtime: &mut CoreRuntime, result| {
        assert!(matches!(
            runtime.sessions_mut().finish_directory_read(result),
            Err(ZeexError::StaleDirectory { .. })
        ));
    };

    let superseded = begin(&mut runtime)?;
    let navigating = begin(&mut runtime)?;
    assert!(matches!(
        superseded.run(|| false),
        Err(ZeexError::StaleDirectory { .. })
    ));
    let result = navigating.run(|| false)?;
    runtime.sessions_mut().navigate_to(&id, "sub")?;
    runtime.sessions_mut().navigate_up(&id)?;
    reject(&mut runtime, result);

    let result = begin(&mut runtime)?.run(|| false)?;
    runtime.execute(CoreCommand::CreateFile {
        session_id: SessionId::new("writer")?,
        path: "file".into(),
    })?;
    reject(&mut runtime, result);
    let result = begin(&mut runtime)?.run(|| false)?;
    let second = runtime.sessions_mut().open_tab(&id, "")?.tab_id;
    runtime.sessions_mut().close_tab(&id, &tab)?;
    reject(&mut runtime, result);

    let result = runtime
        .sessions_mut()
        .begin_directory_read(
            id.clone(),
            second,
            String::new(),
            zeex_core::DirectoryRange {
                offset: 0,
                limit: 1,
                revision: None,
            },
        )?
        .run(|| false)?;
    runtime.close_session(&id)?;
    runtime.register_pc_session(id)?;
    reject(&mut runtime, result);
    assert_eq!(
        runtime
            .sessions()
            .directory_listing_stats()
            .rows_materialized,
        0
    );
    Ok(())
}

#[test]
fn paged_listing_matches_full_listing_across_multiple_buffers_unicode_hidden_and_symlinks()
-> TestResult {
    let temp = TempTestDir::create("multi-buffer-pages")?;
    fs::create_dir(temp.path().join(INTERNAL_TEMP_DIR_NAME))?;
    fs::create_dir(temp.path().join(zeex_core::INTERNAL_TRASH_DIR_NAME))?;
    fs::create_dir(temp.path().join("nested"))?;
    fs::create_dir(temp.path().join("nested").join(INTERNAL_TEMP_DIR_NAME))?;
    fs::create_dir(
        temp.path()
            .join("nested")
            .join(zeex_core::INTERNAL_TRASH_DIR_NAME),
    )?;

    let prefixes = [
        "alpha",
        "Report_Mix",
        "Фото",
        "Документ",
        "東京_file",
        "Äpfel",
        "äpfel",
        "straße",
    ];
    for i in 0..1_200 {
        let prefix = prefixes.get(i % prefixes.len()).ok_or("missing prefix")?;
        if i % 25 == 0 {
            fs::create_dir(temp.path().join(format!("{prefix}_{i:04}_dir")))?;
        } else {
            fs::write(temp.path().join(format!("{prefix}_{i:04}.txt")), b"z")?;
        }
    }
    fs::write(temp.path().join("shared-prefix-0123456789-A.txt"), b"a")?;
    fs::write(temp.path().join("shared-prefix-0123456789-a.txt"), b"b")?;

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.path().join("nested"), temp.path().join("link-to-dir"))?;
    }

    let mut runtime = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("traversal")?;
    let tab = runtime.register_pc_session(id.clone())?.active_tab_id;

    for target_dir in ["", "nested"] {
        if !target_dir.is_empty() {
            runtime.sessions_mut().navigate_to(&id, target_dir)?;
        }
        let full = runtime.root().list_directory(target_dir)?;
        let mut page = read_page(
            &mut runtime,
            range_command(&id, &tab, target_dir, 0, 128, None),
        )?;
        assert_eq!(page.total as usize, full.len());
        let rev = page.revision.clone();
        let mut collected = Vec::with_capacity(full.len());
        loop {
            assert_eq!(page.revision, rev);
            assert_eq!(page.offset as usize, collected.len());
            collected.extend(page.entries);
            let Some(next) = page.next_offset else {
                break;
            };
            page = read_page(
                &mut runtime,
                range_command(&id, &tab, target_dir, next, 128, Some(&rev)),
            )?;
        }
        assert_eq!(collected, full);
    }

    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad_dir = TempTestDir::create("non-utf8-page")?;
        let bad_name = OsStr::from_bytes(&[b'b', b'a', b'd', 0xFF]);
        fs::write(bad_dir.path().join(bad_name), b"x")?;
        let mut bad_runtime = CoreRuntime::open(bad_dir.path())?;
        let bad_session = SessionId::new("bad-utf8")?;
        let bad_tab = bad_runtime
            .register_pc_session(bad_session.clone())?
            .active_tab_id;
        assert!(matches!(
            bad_runtime.execute(range_command(&bad_session, &bad_tab, "", 0, 16, None)),
            Err(ZeexError::InvalidPath { .. })
        ));
    }

    Ok(())
}
