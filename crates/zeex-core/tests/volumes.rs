#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    ClipboardMode, ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent, CoreRuntime,
    MountedVolumeSpec, STREAM_COPY_BUFFER_BYTES, SessionAction, SessionEvent, SessionId,
    VolumeCapacity, VolumeId, VolumeRegistry, ZeexError,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
static VOLUMES_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn create(label: &str) -> TestResult<Self> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or("missing workspace root")?
            .to_path_buf();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = VOLUMES_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-vol-test-{label}-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn sub(&self, name: &str) -> TestResult<PathBuf> {
        let p = self.path.join(name);
        fs::create_dir_all(&p)?;
        Ok(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn spec(
    id: &str,
    label: &str,
    path: &Path,
    primary: bool,
    removable: bool,
    cap: (u64, u64),
) -> TestResult<MountedVolumeSpec> {
    Ok(MountedVolumeSpec {
        volume_id: VolumeId::new(id)?,
        label: label.to_owned(),
        root_path: path.to_path_buf(),
        is_primary: primary,
        removable,
        capacity: Some(VolumeCapacity::new(cap.0, cap.1)),
    })
}

fn make_two_volume_specs(temp: &TempDir) -> TestResult<(PathBuf, PathBuf, Vec<MountedVolumeSpec>)> {
    let primary = temp.sub("primary")?;
    let sd = temp.sub("sd")?;
    let specs = vec![
        spec(
            "primary",
            "Internal Storage",
            &primary,
            true,
            false,
            (100_000_000, 40_000_000),
        )?,
        spec(
            "sd-card",
            "SD Card",
            &sd,
            false,
            true,
            (64_000_000, 12_000_000),
        )?,
    ];
    Ok((primary, sd, specs))
}

fn switch_volume(runtime: &mut CoreRuntime, sid: &SessionId, id: &str) -> TestResult {
    let _ = runtime.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::SwitchVolume {
            volume_id: VolumeId::new(id)?,
        },
    })?;
    Ok(())
}

#[test]
fn volume_registry_validates_duplicates_primary_and_clamps_capacity() -> TestResult {
    let temp = TempDir::create("registry")?;
    let a = temp.sub("a")?;
    let b = temp.sub("b")?;

    assert!(VolumeId::new("").is_err());
    assert!(VolumeId::new("../escape").is_err());
    assert!(VolumeId::new("bad/id").is_err());
    assert!(VolumeRegistry::from_specs(Vec::new()).is_err());

    let dup = vec![
        spec("primary", "Main", &a, true, false, (1000, 500))?,
        spec("primary", "Dup", &b, false, true, (1000, 500))?,
    ];
    assert!(matches!(
        VolumeRegistry::from_specs(dup),
        Err(ZeexError::AlreadyExists { .. })
    ));

    let clamped = VolumeCapacity::new(1000, 1500);
    assert_eq!(clamped.total_bytes, 1000);
    assert_eq!(clamped.free_bytes, 1000);
    assert_eq!(clamped.used_bytes(), 0);

    let registry = VolumeRegistry::from_specs(vec![
        spec("primary", "Internal", &a, true, false, (1000, 250))?,
        spec("sd-1", "SD Card", &b, false, true, (500, 100))?,
    ])?;
    let listed = registry.list_infos();
    assert_eq!(listed.len(), 2);
    let first = listed.first().ok_or("missing primary")?;
    let second = listed.get(1).ok_or("missing secondary")?;
    assert_eq!(first.volume_id, VolumeId::primary());
    assert!(first.is_primary);
    assert_eq!(first.used_bytes, 750);
    assert_eq!(first.free_bytes, 250);
    assert_eq!(second.volume_id.as_str(), "sd-1");
    assert!(second.removable);
    assert_eq!(second.used_bytes, 400);
    Ok(())
}

#[test]
fn per_tab_volume_switching_and_strict_confinement() -> TestResult {
    let temp = TempDir::create("tabs")?;
    let (primary, sd, specs) = make_two_volume_specs(&temp)?;
    fs::create_dir_all(primary.join("docs"))?;
    fs::write(primary.join("docs/alpha.txt"), b"from-primary")?;
    fs::create_dir_all(sd.join("photos"))?;
    fs::write(sd.join("photos/sunset.txt"), b"from-sd")?;

    let mut runtime = CoreRuntime::open_volumes(specs)?;
    let sid = SessionId::new("vol-tabs")?;
    let CoreEvent::SessionState { snapshot } = runtime.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::NavigateTo {
            path: "docs".into(),
        },
    })?
    else {
        return Err("expected SessionState".into());
    };
    let tab1 = snapshot.active_tab_id;

    let CoreEvent::VolumesListed {
        volumes,
        active_volume_id,
        ..
    } = runtime.execute(CoreCommand::ListVolumes {
        session_id: sid.clone(),
    })?
    else {
        return Err("expected VolumesListed".into());
    };
    assert_eq!(volumes.len(), 2);
    assert_eq!(active_volume_id, VolumeId::primary());

    let CoreEvent::TabOpened { tab_id: tab2, .. } = runtime.execute(CoreCommand::OpenTab {
        session_id: sid.clone(),
        path: String::new(),
    })?
    else {
        return Err("expected TabOpened".into());
    };
    assert_ne!(tab1, tab2);

    let CoreEvent::SessionState { snapshot } = runtime.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::SwitchVolume {
            volume_id: VolumeId::new("sd-card")?,
        },
    })?
    else {
        return Err("expected SessionState after SwitchVolume".into());
    };
    assert_eq!(
        snapshot
            .tabs
            .iter()
            .find(|t| t.tab_id == tab2)
            .map(|t| t.volume_id.as_str()),
        Some("sd-card")
    );

    let CoreEvent::DirectoryListed { entries, .. } =
        runtime.execute(CoreCommand::ListDirectory {
            session_id: sid.clone(),
            tab_id: tab2.clone(),
            path: "photos".into(),
        })?
    else {
        return Err("expected sd DirectoryListed".into());
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries.first().map(|e| e.name.as_str()), Some("sunset.txt"));

    let _ = runtime.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::SwitchTab {
            tab_id: tab1.clone(),
        },
    })?;
    let CoreEvent::DirectoryListed { entries, .. } =
        runtime.execute(CoreCommand::ListDirectory {
            session_id: sid.clone(),
            tab_id: tab1,
            path: "docs".into(),
        })?
    else {
        return Err("expected primary DirectoryListed".into());
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries.first().map(|e| e.name.as_str()), Some("alpha.txt"));

    let escape = runtime.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::NavigateTo {
            path: "../sd".into(),
        },
    });
    assert!(matches!(escape, Err(ZeexError::InvalidPath { .. })));

    let missing_vol = runtime.execute(CoreCommand::Session {
        session_id: sid,
        action: SessionAction::SwitchVolume {
            volume_id: VolumeId::new("does-not-exist")?,
        },
    });
    assert!(matches!(missing_vol, Err(ZeexError::NotFound { .. })));
    Ok(())
}

#[test]
fn cross_volume_copy_and_move_handle_streaming_and_conflicts() -> TestResult {
    let temp = TempDir::create("xvol-ops")?;
    let (primary, sd, specs) = make_two_volume_specs(&temp)?;
    let big_len = STREAM_COPY_BUFFER_BYTES * 2 + 13_337;
    let big_payload: Vec<u8> = (0..big_len)
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    fs::write(primary.join("stream.bin"), &big_payload)?;
    fs::create_dir_all(primary.join("album/sub"))?;
    fs::write(primary.join("album/sub/note.txt"), b"nested-payload")?;
    fs::write(primary.join("move-me.txt"), b"moved-v2")?;
    fs::write(sd.join("stream.bin"), b"existing-sd")?;
    fs::write(sd.join("move-me.txt"), b"old-sd-v1")?;

    let mut runtime = CoreRuntime::open_volumes(specs)?;
    let sid = SessionId::new("xvol")?;
    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Copy,
        paths: vec!["stream.bin".into(), "album".into()],
    })?;
    switch_volume(&mut runtime, &sid, "sd-card")?;

    let CoreEvent::ConflictRequired { conflict_id, .. } =
        runtime.execute(CoreCommand::PasteClipboard {
            session_id: sid.clone(),
            destination_dir: String::new(),
            conflict_resolution: None,
        })?
    else {
        return Err("expected ConflictRequired".into());
    };
    let resolved = runtime.execute(CoreCommand::ResolveConflict {
        session_id: sid.clone(),
        conflict_id,
        resolution: ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: false,
        },
    })?;
    assert!(matches!(resolved, CoreEvent::TransferCompleted { .. }));
    assert_eq!(fs::read(sd.join("stream.bin"))?, b"existing-sd");
    assert_eq!(fs::read(sd.join("stream (1).bin"))?, big_payload);
    assert_eq!(fs::read(sd.join("album/sub/note.txt"))?, b"nested-payload");
    assert!(primary.join("stream.bin").is_file());

    switch_volume(&mut runtime, &sid, "primary")?;
    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Cut,
        paths: vec!["move-me.txt".into()],
    })?;
    switch_volume(&mut runtime, &sid, "sd-card")?;
    let CoreEvent::TransferCompleted { entries, .. } =
        runtime.execute(CoreCommand::PasteClipboard {
            session_id: sid.clone(),
            destination_dir: String::new(),
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })?
    else {
        return Err("expected TransferCompleted for cross-volume move".into());
    };
    assert!(!primary.join("move-me.txt").exists());
    assert_eq!(fs::read(sd.join("move-me.txt"))?, b"moved-v2");
    let overwritten_id = match entries.first() {
        Some(zeex_core::TransferEntryOutcome::Moved {
            overwritten_trash_item_id: Some(id),
            ..
        }) => id.clone(),
        _ => return Err("expected overwritten trash item id on destination volume".into()),
    };

    let _ = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: sid,
        item_ids: vec![overwritten_id],
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }),
    })?;
    assert_eq!(fs::read(sd.join("move-me.txt"))?, b"old-sd-v1");
    Ok(())
}

#[test]
fn cross_volume_guards_read_only_sources_and_protected_destinations() -> TestResult {
    let temp = TempDir::create("xvol-ro")?;
    let (primary, sd, specs) = make_two_volume_specs(&temp)?;
    let ro_path = sd.join("locked.txt");
    fs::write(&ro_path, b"locked-content")?;
    let orig_perms = fs::metadata(&ro_path)?.permissions();
    let mut perms = orig_perms.clone();
    perms.set_readonly(true);
    fs::set_permissions(&ro_path, perms)?;
    fs::create_dir_all(sd.join(".zeex-temp"))?;
    fs::write(primary.join("normal.txt"), b"hello")?;

    let mut runtime = CoreRuntime::open_volumes(specs)?;
    let sid = SessionId::new("xvol-ro")?;
    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Copy,
        paths: vec!["normal.txt".into()],
    })?;
    switch_volume(&mut runtime, &sid, "sd-card")?;
    let write_protected = runtime.execute(CoreCommand::PasteClipboard {
        session_id: sid.clone(),
        destination_dir: ".zeex-temp".into(),
        conflict_resolution: None,
    });
    assert!(matches!(
        write_protected,
        Err(ZeexError::ReadOnlyPath { .. })
    ));

    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Copy,
        paths: vec!["locked.txt".into()],
    })?;
    switch_volume(&mut runtime, &sid, "primary")?;
    let _ = runtime.execute(CoreCommand::PasteClipboard {
        session_id: sid.clone(),
        destination_dir: String::new(),
        conflict_resolution: None,
    })?;
    assert_eq!(fs::read(primary.join("locked.txt"))?, b"locked-content");

    switch_volume(&mut runtime, &sid, "sd-card")?;
    let cut_ro = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Cut,
        paths: vec!["locked.txt".into()],
    });
    assert!(matches!(cut_ro, Err(ZeexError::ReadOnlyPath { .. })));

    let late_ro = sd.join("late-locked.txt");
    fs::write(&late_ro, b"becomes-readonly")?;
    let late_orig = fs::metadata(&late_ro)?.permissions();
    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Cut,
        paths: vec!["late-locked.txt".into()],
    })?;
    let mut late_perms = late_orig.clone();
    late_perms.set_readonly(true);
    fs::set_permissions(&late_ro, late_perms)?;
    switch_volume(&mut runtime, &sid, "primary")?;
    let move_ro = runtime.execute(CoreCommand::PasteClipboard {
        session_id: sid,
        destination_dir: String::new(),
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: false,
        }),
    });
    assert!(matches!(move_ro, Err(ZeexError::ReadOnlyPath { .. })));
    assert!(ro_path.is_file());
    assert!(late_ro.is_file());

    let _ = fs::set_permissions(&ro_path, orig_perms);
    let _ = fs::set_permissions(&late_ro, late_orig);
    Ok(())
}

#[test]
fn per_volume_trash_deletes_restores_and_empties_independently() -> TestResult {
    let temp = TempDir::create("trash-multi")?;
    let (primary, sd, specs) = make_two_volume_specs(&temp)?;
    fs::write(primary.join("alpha.txt"), b"p-alpha")?;
    fs::write(sd.join("beta.txt"), b"s-beta")?;

    let mut runtime = CoreRuntime::open_volumes(specs)?;
    let sid = SessionId::new("trash-multi")?;
    let _ = runtime.execute(CoreCommand::MoveToTrash {
        session_id: sid.clone(),
        paths: vec!["alpha.txt".into()],
    })?;
    assert!(!primary.join("alpha.txt").exists());
    assert!(primary.join(".zeex-trash").is_dir());

    switch_volume(&mut runtime, &sid, "sd-card")?;
    let _ = runtime.execute(CoreCommand::MoveToTrash {
        session_id: sid.clone(),
        paths: vec!["beta.txt".into()],
    })?;
    assert!(!sd.join("beta.txt").exists());
    assert!(sd.join(".zeex-trash").is_dir());

    let CoreEvent::TrashListed { items, .. } = runtime.execute(CoreCommand::ListTrash {
        session_id: sid.clone(),
    })?
    else {
        return Err("expected TrashListed".into());
    };
    assert_eq!(items.len(), 2);
    let primary_item = items
        .iter()
        .find(|i| i.volume_id == VolumeId::primary())
        .ok_or("missing primary trash item")?
        .id
        .clone();
    let sd_item = items
        .iter()
        .find(|i| i.volume_id.as_str() == "sd-card")
        .ok_or("missing sd trash item")?
        .id
        .clone();

    let _ = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: sid.clone(),
        item_ids: vec![primary_item, sd_item],
        conflict_resolution: None,
    })?;
    assert_eq!(fs::read(primary.join("alpha.txt"))?, b"p-alpha");
    assert_eq!(fs::read(sd.join("beta.txt"))?, b"s-beta");

    let _ = runtime.execute(CoreCommand::MoveToTrash {
        session_id: sid.clone(),
        paths: vec!["beta.txt".into()],
    })?;
    switch_volume(&mut runtime, &sid, "primary")?;
    let _ = runtime.execute(CoreCommand::MoveToTrash {
        session_id: sid.clone(),
        paths: vec!["alpha.txt".into()],
    })?;

    let CoreEvent::TrashEmptied { removed_count, .. } =
        runtime.execute(CoreCommand::EmptyTrash {
            session_id: sid.clone(),
        })?
    else {
        return Err("expected TrashEmptied".into());
    };
    assert_eq!(removed_count, 2);

    let CoreEvent::TrashListed { items, .. } =
        runtime.execute(CoreCommand::ListTrash { session_id: sid })?
    else {
        return Err("expected empty TrashListed".into());
    };
    assert_eq!(items.len(), 0);
    Ok(())
}

#[test]
fn volume_unmount_heals_tabs_clears_stale_state_and_reloads_cleanly() -> TestResult {
    let temp = TempDir::create("unmount")?;
    let primary = temp.sub("primary")?;
    let sd = temp.sub("sd")?;
    fs::create_dir_all(primary.join("docs"))?;
    fs::write(primary.join("docs/home.txt"), b"home")?;
    fs::create_dir_all(sd.join("sub"))?;
    fs::write(sd.join("sub/note.txt"), b"removable-note")?;

    let primary_spec = || {
        spec(
            "primary",
            "Internal Storage",
            &primary,
            true,
            false,
            (100_000, 50_000),
        )
    };
    let sd_spec = || spec("sd-card", "SD Card", &sd, false, true, (64_000, 16_000));

    let mut runtime = CoreRuntime::open_volumes_persisted(vec![primary_spec()?, sd_spec()?])?;
    let sid = SessionId::new("eject-session")?;
    switch_volume(&mut runtime, &sid, "sd-card")?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::NavigateTo { path: "sub".into() },
    })?;
    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Copy,
        paths: vec!["sub/note.txt".into()],
    })?;
    let _ = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: sid.clone(),
        path: "sub/note.txt".into(),
        max_editable_bytes: None,
        window_bytes: None,
    })?;
    let _ = runtime.execute(CoreCommand::DrainSessionEvents {
        session_id: sid.clone(),
    })?;

    let diff = runtime.sync_volumes(vec![primary_spec()?])?;
    assert_eq!(diff.removed_ids, vec![VolumeId::new("sd-card")?]);

    let CoreEvent::SessionEvents { events, .. } =
        runtime.execute(CoreCommand::DrainSessionEvents {
            session_id: sid.clone(),
        })?
    else {
        return Err("expected SessionEvents".into());
    };
    assert!(events.iter().any(|ev| matches!(
        ev,
        SessionEvent::TabPathHealed {
            previous_volume_id: Some(prev),
            current_volume_id: None,
            current_path,
            ..
        } if prev.as_str() == "sd-card" && current_path.is_empty()
    )));
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, SessionEvent::VolumesChanged { volumes } if volumes.len() == 1))
    );

    let snap = runtime.sessions().session_snapshot(&sid)?;
    assert!(snap.clipboard.is_none());
    assert_eq!(
        snap.tabs.first().map(|t| &t.volume_id),
        Some(&VolumeId::primary())
    );
    assert!(snap.tabs.first().is_some_and(|t| t.current_path.is_empty()));

    let _ = runtime.sync_volumes(vec![primary_spec()?, sd_spec()?])?;
    switch_volume(&mut runtime, &sid, "sd-card")?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::NavigateTo { path: "sub".into() },
    })?;
    runtime.save_persisted_state()?;
    drop(runtime);

    let reloaded = CoreRuntime::open_volumes_persisted(vec![primary_spec()?])?;
    let reloaded_snap = reloaded.sessions().session_snapshot(&sid)?;
    assert_eq!(
        reloaded_snap.tabs.first().map(|t| &t.volume_id),
        Some(&VolumeId::primary())
    );
    assert!(
        reloaded_snap
            .tabs
            .first()
            .is_some_and(|t| t.current_path.is_empty())
    );
    Ok(())
}

#[test]
fn cross_volume_directory_move_and_per_volume_trash_restore_conflicts() -> TestResult {
    let temp = TempDir::create("xvol-dir-move-trash")?;
    let (primary, sd, specs) = make_two_volume_specs(&temp)?;

    fs::create_dir_all(primary.join("project/src"))?;
    fs::write(primary.join("project/src/lib.rs"), b"new-lib")?;
    fs::write(primary.join("primary-trash.txt"), b"primary-trash-data")?;
    fs::create_dir_all(sd.join("project/old"))?;
    fs::write(sd.join("project/old/legacy.txt"), b"legacy-sd")?;

    let mut runtime = CoreRuntime::open_volumes(specs)?;
    let sid = SessionId::new("xvol-dir-trash")?;

    let _ = runtime.execute(CoreCommand::MoveToTrash {
        session_id: sid.clone(),
        paths: vec!["primary-trash.txt".into()],
    })?;

    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Cut,
        paths: vec!["project".into()],
    })?;
    switch_volume(&mut runtime, &sid, "sd-card")?;
    let CoreEvent::TransferCompleted { entries, .. } =
        runtime.execute(CoreCommand::PasteClipboard {
            session_id: sid.clone(),
            destination_dir: String::new(),
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })?
    else {
        return Err("expected TransferCompleted for cross-volume directory move".into());
    };
    assert!(!primary.join("project").exists());
    assert_eq!(fs::read(sd.join("project/src/lib.rs"))?, b"new-lib");
    assert!(!sd.join("project/old/legacy.txt").exists());

    let overwritten_sd_id = match entries.first() {
        Some(zeex_core::TransferEntryOutcome::Moved {
            overwritten_trash_item_id: Some(id),
            ..
        }) => id.clone(),
        _ => return Err("expected overwritten directory trash id on sd-card".into()),
    };

    let CoreEvent::TrashListed { items, .. } = runtime.execute(CoreCommand::ListTrash {
        session_id: sid.clone(),
    })?
    else {
        return Err("expected TrashListed across both volumes".into());
    };
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|i| i.volume_id == VolumeId::primary()));
    assert!(
        items
            .iter()
            .any(|i| i.id == overwritten_sd_id && i.volume_id.as_str() == "sd-card")
    );

    let _ = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: sid.clone(),
        item_ids: vec![overwritten_sd_id],
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: false,
        }),
    })?;
    assert_eq!(
        fs::read(sd.join("project (1)/old/legacy.txt"))?,
        b"legacy-sd"
    );
    assert_eq!(fs::read(sd.join("project/src/lib.rs"))?, b"new-lib");

    let CoreEvent::TrashListed { items, .. } =
        runtime.execute(CoreCommand::ListTrash { session_id: sid })?
    else {
        return Err("expected primary trash item to remain intact".into());
    };
    assert_eq!(items.len(), 1);
    assert_eq!(
        items.first().map(|i| &i.volume_id),
        Some(&VolumeId::primary())
    );
    Ok(())
}

#[test]
fn protected_read_only_sources_cannot_be_deleted_even_after_selection_and_trash_rejects_writes()
-> TestResult {
    let temp = TempDir::create("xvol-ro-delete-and-trash")?;
    let (primary, sd, specs) = make_two_volume_specs(&temp)?;

    fs::write(primary.join("incoming.txt"), b"incoming")?;
    fs::create_dir_all(sd.join(".zeex-trash"))?;
    let late_ro = sd.join("selected-then-ro.txt");
    fs::write(&late_ro, b"protected-after-select")?;
    let orig_perms = fs::metadata(&late_ro)?.permissions();

    let mut runtime = CoreRuntime::open_volumes(specs)?;
    let sid = SessionId::new("xvol-ro-del")?;

    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Copy,
        paths: vec!["incoming.txt".into()],
    })?;
    switch_volume(&mut runtime, &sid, "sd-card")?;
    let write_to_trash = runtime.execute(CoreCommand::PasteClipboard {
        session_id: sid.clone(),
        destination_dir: ".zeex-trash".into(),
        conflict_resolution: None,
    });
    assert!(matches!(
        write_to_trash,
        Err(ZeexError::ReadOnlyPath { .. })
    ));

    let _ = runtime.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::SelectOnly {
            path: "selected-then-ro.txt".into(),
        },
    })?;
    let mut ro_perms = orig_perms.clone();
    ro_perms.set_readonly(true);
    fs::set_permissions(&late_ro, ro_perms)?;

    let delete_ro = runtime.execute(CoreCommand::MoveToTrash {
        session_id: sid.clone(),
        paths: vec!["selected-then-ro.txt".into()],
    });
    assert!(matches!(delete_ro, Err(ZeexError::ReadOnlyPath { .. })));
    assert_eq!(fs::read(&late_ro)?, b"protected-after-select");

    let cut_ro = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Cut,
        paths: vec!["selected-then-ro.txt".into()],
    });
    assert!(matches!(cut_ro, Err(ZeexError::ReadOnlyPath { .. })));

    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: sid.clone(),
        mode: ClipboardMode::Copy,
        paths: vec!["selected-then-ro.txt".into()],
    })?;
    switch_volume(&mut runtime, &sid, "primary")?;
    let _ = runtime.execute(CoreCommand::PasteClipboard {
        session_id: sid,
        destination_dir: String::new(),
        conflict_resolution: None,
    })?;
    assert_eq!(
        fs::read(primary.join("selected-then-ro.txt"))?,
        b"protected-after-select"
    );
    assert!(late_ro.is_file());

    let _ = fs::set_permissions(&late_ro, orig_perms);
    Ok(())
}
