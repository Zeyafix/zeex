#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::ZeexError;
use zeex_core::fs::{
    INTERNAL_TEMP_DIR_NAME, STAGING_COORD_LOCK_FILE_NAME, StorageRoot, TEXT_SAVE_LOCK_FILE_NAME,
};
use zeex_core::text::{
    ConflictActualState, LineEndingStyle, MAX_EDITABLE_TEXT_BYTES_LIMIT, MAX_TEXT_WINDOW_BYTES,
    MAX_UNDO_HISTORY, TextBufferLimits, TextDocument, TextEditorBuffer, TextError, TextOpenOptions,
    TextOpenOutcome, TextSaveMode, TextSaveRequest, UTF8_BOM, is_txt_file_name, open_text_document,
    open_text_document_with_options, read_text_window, save_text_document,
};

type TestResult = Result<(), Box<dyn Error>>;
static TEXT_TEST_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = TEXT_TEST_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-text-{name}-{}-{nanos}-{sequence}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

fn expect_editable(outcome: TextOpenOutcome) -> Result<TextDocument, Box<dyn Error>> {
    match outcome {
        TextOpenOutcome::Editable(document) => Ok(document),
        TextOpenOutcome::ReadOnlyTooLarge(summary)
        | TextOpenOutcome::ReadOnlyProtected(summary) => Err(format!(
            "expected editable document, got read-only summary for {}",
            summary.relative_path
        )
        .into()),
    }
}

fn count_non_lock_entries_in_dir(dir: &Path) -> Result<usize, Box<dyn Error>> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == TEXT_SAVE_LOCK_FILE_NAME || name == STAGING_COORD_LOCK_FILE_NAME {
            continue;
        }
        count += 1;
    }
    Ok(count)
}

#[cfg(windows)]
struct RemoveDirOnDrop(PathBuf);

#[cfg(windows)]
impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

#[cfg(windows)]
fn create_windows_junction(link_path: &Path, target_path: &Path) -> Result<(), Box<dyn Error>> {
    let output = process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link_path)
        .arg(target_path)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("failed to create NTFS junction: {stderr}").into());
    }
    Ok(())
}

#[test]
fn opens_edits_and_atomically_saves_utf8_txt_preserving_lf_and_crlf() -> TestResult {
    let temp = TempTestDir::create("lf-crlf")?;
    let root = StorageRoot::new(temp.path())?;

    let lf_path = root.resolve_non_root("notes-lf.txt")?;
    root.atomic_write_bytes(&lf_path, "Привет\nмир\nстрока 3\n".as_bytes())?;

    let crlf_path = root.resolve_non_root("notes-crlf.TXT")?;
    root.atomic_write_bytes(&crlf_path, "Первая\r\nВторая\r\n".as_bytes())?;

    let lf_doc = expect_editable(open_text_document(&root, "notes-lf.txt")?)?;
    assert_eq!(lf_doc.line_ending, LineEndingStyle::Lf);
    assert!(!lf_doc.has_utf8_bom);
    assert_eq!(lf_doc.content, "Привет\nмир\nстрока 3\n");

    let lf_save = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: lf_doc.relative_path.clone(),
            content: String::from("Привет\nобновлённый мир\nстрока 3\n"),
            line_ending: lf_doc.line_ending,
            has_utf8_bom: lf_doc.has_utf8_bom,
            mode: TextSaveMode::IfUnmodified {
                expected_revision: lf_doc.revision,
            },
        },
    )?;
    assert_eq!(lf_save.line_ending, LineEndingStyle::Lf);
    assert_eq!(
        fs::read(lf_path.resolved_path())?,
        "Привет\nобновлённый мир\nстрока 3\n".as_bytes()
    );

    let crlf_doc = expect_editable(open_text_document(&root, "notes-crlf.TXT")?)?;
    assert_eq!(crlf_doc.line_ending, LineEndingStyle::Crlf);
    assert!(!crlf_doc.has_utf8_bom);
    assert_eq!(crlf_doc.content, "Первая\nВторая\n");

    let crlf_save = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: crlf_doc.relative_path.clone(),
            content: String::from("Первая\r\nВторая\nТретья\n"),
            line_ending: crlf_doc.line_ending,
            has_utf8_bom: crlf_doc.has_utf8_bom,
            mode: TextSaveMode::IfUnmodified {
                expected_revision: crlf_doc.revision,
            },
        },
    )?;
    assert_eq!(crlf_save.line_ending, LineEndingStyle::Crlf);
    let saved_crlf_bytes = fs::read(crlf_path.resolved_path())?;
    assert_eq!(
        saved_crlf_bytes,
        "Первая\r\nВторая\r\nТретья\r\n".as_bytes()
    );
    assert!(
        !saved_crlf_bytes
            .windows(3)
            .any(|window| window == b"\r\r\n")
    );

    let second_crlf_save = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: crlf_doc.relative_path,
            content: String::from("Финал\nЛиния 2\n"),
            line_ending: crlf_save.line_ending,
            has_utf8_bom: crlf_save.has_utf8_bom,
            mode: TextSaveMode::IfUnmodified {
                expected_revision: crlf_save.revision,
            },
        },
    )?;
    assert_eq!(
        fs::read(crlf_path.resolved_path())?,
        "Финал\r\nЛиния 2\r\n".as_bytes()
    );
    assert_eq!(
        second_crlf_save.bytes_written,
        u64::try_from("Финал\r\nЛиния 2\r\n".len())?
    );
    assert_eq!(
        count_non_lock_entries_in_dir(&temp.path().join(INTERNAL_TEMP_DIR_NAME))?,
        0
    );
    Ok(())
}

#[test]
fn preserves_utf8_bom_when_present_in_original_txt() -> TestResult {
    let temp = TempTestDir::create("utf8-bom")?;
    let root = StorageRoot::new(temp.path())?;

    let mut original_crlf_bom = Vec::from(UTF8_BOM);
    original_crlf_bom.extend_from_slice("Строка 1\r\nСтрока 2".as_bytes());
    let crlf_bom_path = root.resolve_non_root("bom-crlf.txt")?;
    root.atomic_write_bytes(&crlf_bom_path, &original_crlf_bom)?;

    let doc = expect_editable(open_text_document(&root, "bom-crlf.txt")?)?;
    assert!(doc.has_utf8_bom);
    assert_eq!(doc.line_ending, LineEndingStyle::Crlf);
    assert_eq!(doc.content, "Строка 1\nСтрока 2");
    assert!(!doc.content.starts_with('\u{FEFF}'));

    let report = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: doc.relative_path,
            content: String::from("Строка 1\nСтрока 2\nСтрока 3"),
            line_ending: doc.line_ending,
            has_utf8_bom: doc.has_utf8_bom,
            mode: TextSaveMode::IfUnmodified {
                expected_revision: doc.revision,
            },
        },
    )?;
    assert!(report.has_utf8_bom);
    assert_eq!(report.line_ending, LineEndingStyle::Crlf);

    let mut expected_saved = Vec::from(UTF8_BOM);
    expected_saved.extend_from_slice("Строка 1\r\nСтрока 2\r\nСтрока 3".as_bytes());
    assert_eq!(fs::read(crlf_bom_path.resolved_path())?, expected_saved);

    let bom_only_path = root.resolve_non_root("bom-only.txt")?;
    root.atomic_write_bytes(&bom_only_path, &UTF8_BOM)?;
    let bom_only_doc = expect_editable(open_text_document(&root, "bom-only.txt")?)?;
    assert!(bom_only_doc.has_utf8_bom);
    assert_eq!(bom_only_doc.content, "");
    assert_eq!(bom_only_doc.line_ending, LineEndingStyle::None);

    let _ = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: bom_only_doc.relative_path,
            content: bom_only_doc.content,
            line_ending: bom_only_doc.line_ending,
            has_utf8_bom: bom_only_doc.has_utf8_bom,
            mode: TextSaveMode::IfUnmodified {
                expected_revision: bom_only_doc.revision,
            },
        },
    )?;
    assert_eq!(fs::read(bom_only_path.resolved_path())?, UTF8_BOM);
    Ok(())
}

#[test]
fn rejects_binary_and_invalid_utf8_files_named_txt_without_corrupting_them() -> TestResult {
    let temp = TempTestDir::create("binary-guard")?;
    let root = StorageRoot::new(temp.path())?;

    let png_bytes: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00];
    let png_path = root.resolve_non_root("disguised-png.txt")?;
    root.atomic_write_bytes(&png_path, png_bytes)?;
    assert!(matches!(
        open_text_document(&root, "disguised-png.txt"),
        Err(TextError::BinaryContent { .. })
    ));
    assert!(matches!(
        read_text_window(&root, "disguised-png.txt", 0, 64),
        Err(TextError::BinaryContent { .. })
    ));
    assert_eq!(fs::read(png_path.resolved_path())?, png_bytes);

    let control_bytes: &[u8] = b"\x01\x02\x03\x04\x05\x06\x07\x08hello text";
    let control_path = root.resolve_non_root("control-stream.txt")?;
    root.atomic_write_bytes(&control_path, control_bytes)?;
    assert!(matches!(
        open_text_document(&root, "control-stream.txt"),
        Err(TextError::BinaryContent { .. })
    ));
    assert!(matches!(
        read_text_window(&root, "control-stream.txt", 0, 64),
        Err(TextError::BinaryContent { .. })
    ));
    assert_eq!(fs::read(control_path.resolved_path())?, control_bytes);

    let invalid_utf8: &[u8] = b"valid prefix \xFF\xFE trailing";
    let invalid_utf8_path = root.resolve_non_root("invalid-utf8.txt")?;
    root.atomic_write_bytes(&invalid_utf8_path, invalid_utf8)?;
    assert!(matches!(
        open_text_document(&root, "invalid-utf8.txt"),
        Err(TextError::InvalidUtf8 {
            valid_up_to: 13,
            ..
        })
    ));
    assert!(matches!(
        read_text_window(&root, "invalid-utf8.txt", 0, 64),
        Err(TextError::InvalidUtf8 {
            valid_up_to: 13,
            ..
        })
    ));
    assert_eq!(fs::read(invalid_utf8_path.resolved_path())?, invalid_utf8);

    let mut huge_binary = vec![b'A'; 4096];
    huge_binary.extend_from_slice(&[0x00, 0x01, 0x02]);
    huge_binary.extend_from_slice(&vec![b'B'; 4096]);
    let huge_binary_path = root.resolve_non_root("huge-binary.txt")?;
    root.atomic_write_bytes(&huge_binary_path, &huge_binary)?;
    assert!(matches!(
        open_text_document_with_options(
            &root,
            "huge-binary.txt",
            TextOpenOptions {
                max_editable_bytes: 512,
            }
        ),
        Err(TextError::BinaryContent { .. })
    ));
    assert_eq!(fs::read(huge_binary_path.resolved_path())?, huge_binary);

    let valid_path = root.resolve_non_root("clean.txt")?;
    root.atomic_write_bytes(&valid_path, b"clean")?;
    let valid_doc = expect_editable(open_text_document(&root, "clean.txt")?)?;
    for bad_payload in ["bad\0content", "\x01\x02\x03\x04\x05\x06text"] {
        assert!(matches!(
            save_text_document(
                &root,
                &TextSaveRequest {
                    relative_path: valid_doc.relative_path.clone(),
                    content: String::from(bad_payload),
                    line_ending: valid_doc.line_ending,
                    has_utf8_bom: valid_doc.has_utf8_bom,
                    mode: TextSaveMode::IfUnmodified {
                        expected_revision: valid_doc.revision.clone(),
                    },
                },
            ),
            Err(TextError::BinaryContent { .. })
        ));
    }
    assert_eq!(fs::read(valid_path.resolved_path())?, b"clean");
    Ok(())
}

#[test]
fn refuses_full_edit_above_memory_limit_and_reads_utf8_safe_windows() -> TestResult {
    let temp = TempTestDir::create("windowing")?;
    let root = StorageRoot::new(temp.path())?;

    let unit = "Строка с UTF-8 🚀 и табом\t!\r\n";
    let mut full_raw = String::new();
    for _ in 0..80 {
        full_raw.push_str(unit);
    }
    let expected_normalized = full_raw.replace("\r\n", "\n");
    let raw_bytes = full_raw.as_bytes();
    let total_len = u64::try_from(raw_bytes.len())?;

    let large_path = root.resolve_non_root("large-log.txt")?;
    root.atomic_write_bytes(&large_path, raw_bytes)?;

    let exact_limit_outcome = open_text_document_with_options(
        &root,
        "large-log.txt",
        TextOpenOptions {
            max_editable_bytes: raw_bytes.len(),
        },
    )?;
    assert!(matches!(exact_limit_outcome, TextOpenOutcome::Editable(_)));

    let tight_limit = 512;
    let outcome = open_text_document_with_options(
        &root,
        "large-log.txt",
        TextOpenOptions {
            max_editable_bytes: tight_limit,
        },
    )?;
    let TextOpenOutcome::ReadOnlyTooLarge(summary) = outcome else {
        return Err("expected ReadOnlyTooLarge outcome above limit".into());
    };
    assert_eq!(summary.relative_path, "large-log.txt");
    assert_eq!(summary.size_bytes, total_len);
    assert_eq!(summary.max_editable_bytes, u64::try_from(tight_limit)?);
    assert_eq!(summary.line_ending, LineEndingStyle::Crlf);
    assert!(!summary.has_utf8_bom);

    let mut reconstructed = String::new();
    let mut offset: u64 = 0;
    let mut window_count: usize = 0;
    loop {
        let window = read_text_window(&root, "large-log.txt", offset, 19)?;
        assert_eq!(window.byte_offset, offset);
        assert!(window.bytes_consumed > 0);
        assert!(window.bytes_consumed <= 19);
        assert_eq!(window.total_bytes, total_len);
        reconstructed.push_str(&window.content);
        offset = window.next_byte_offset;
        window_count = window_count.saturating_add(1);
        if !window.has_more {
            break;
        }
    }
    assert_eq!(offset, total_len);
    assert!(window_count > 10);
    assert_eq!(reconstructed, expected_normalized);

    let eof_window = read_text_window(&root, "large-log.txt", total_len.saturating_add(50), 32)?;
    assert_eq!(eof_window.byte_offset, total_len);
    assert_eq!(eof_window.next_byte_offset, total_len);
    assert_eq!(eof_window.bytes_consumed, 0);
    assert!(!eof_window.has_more);
    assert_eq!(eof_window.content, "");

    assert!(matches!(
        read_text_window(&root, "large-log.txt", 0, 0),
        Err(TextError::InvalidWindowRequest { .. })
    ));
    Ok(())
}

#[test]
fn reads_windows_across_mid_codepoint_offsets_bom_and_crlf_boundaries() -> TestResult {
    let temp = TempTestDir::create("window-boundaries")?;
    let root = StorageRoot::new(temp.path())?;

    let mut bom_payload = Vec::from(UTF8_BOM);
    bom_payload.extend_from_slice("Привет\r\nмир🚀".as_bytes());
    let path = root.resolve_non_root("unicode-bom.txt")?;
    root.atomic_write_bytes(&path, &bom_payload)?;

    let mut combined = String::new();
    let mut offset: u64 = 0;
    let mut first_window = true;
    loop {
        let window = read_text_window(&root, "unicode-bom.txt", offset, 5)?;
        if first_window {
            assert!(window.has_utf8_bom);
            assert_eq!(window.byte_offset, 0);
            first_window = false;
        } else {
            assert!(!window.has_utf8_bom);
        }
        assert!(!window.content.contains('\r'));
        combined.push_str(&window.content);
        offset = window.next_byte_offset;
        if !window.has_more {
            break;
        }
    }
    assert_eq!(combined, "Привет\nмир🚀");

    let emoji_start = u64::try_from(bom_payload.len().saturating_sub(4))?;
    let mid_emoji = read_text_window(&root, "unicode-bom.txt", emoji_start.saturating_add(2), 8)?;
    assert_eq!(mid_emoji.byte_offset, emoji_start);
    assert_eq!(mid_emoji.content, "🚀");
    assert!(!mid_emoji.has_more);

    let mid_bom = read_text_window(&root, "unicode-bom.txt", 1, 4)?;
    assert_eq!(mid_bom.byte_offset, 0);
    assert!(mid_bom.has_utf8_bom);
    assert_eq!(mid_bom.content, "Пр");

    assert!(matches!(
        read_text_window(&root, "unicode-bom.txt", emoji_start, 2),
        Err(TextError::InvalidWindowRequest { .. })
    ));
    Ok(())
}

#[test]
fn detects_external_modification_conflict_on_save_via_revision_check() -> TestResult {
    let temp = TempTestDir::create("revision-conflict")?;
    let root = StorageRoot::new(temp.path())?;

    let file_path = root.resolve_non_root("shared.txt")?;
    root.atomic_write_bytes(&file_path, b"alpha\n")?;

    let session_a = expect_editable(open_text_document(&root, "shared.txt")?)?;
    let session_b = expect_editable(open_text_document(&root, "shared.txt")?)?;
    assert_eq!(session_a.revision, session_b.revision);
    assert_eq!(session_a.revision.etag(), session_b.revision.etag());

    let b_report = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: session_b.relative_path,
            content: String::from("omega\n"),
            line_ending: session_b.line_ending,
            has_utf8_bom: session_b.has_utf8_bom,
            mode: TextSaveMode::IfUnmodified {
                expected_revision: session_b.revision,
            },
        },
    )?;
    assert_ne!(
        b_report.revision.content_hash,
        session_a.revision.content_hash
    );

    let conflict_err = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: session_a.relative_path.clone(),
            content: String::from("delta\n"),
            line_ending: session_a.line_ending,
            has_utf8_bom: session_a.has_utf8_bom,
            mode: TextSaveMode::IfUnmodified {
                expected_revision: session_a.revision.clone(),
            },
        },
    );

    match conflict_err {
        Err(TextError::RevisionConflict {
            path,
            expected,
            actual,
        }) => {
            assert_eq!(path, "shared.txt");
            assert_eq!(*expected, session_a.revision);
            match *actual {
                ConflictActualState::Modified { revision } => {
                    assert_eq!(revision.content_hash, b_report.revision.content_hash);
                    assert_eq!(revision.size_bytes, b_report.revision.size_bytes);
                }
                other => return Err(format!("expected Modified conflict, got {other:?}").into()),
            }
        }
        other => return Err(format!("expected RevisionConflict, got {other:?}").into()),
    }

    assert_eq!(fs::read(file_path.resolved_path())?, b"omega\n");

    let forced_report = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: session_a.relative_path,
            content: String::from("resolved\n"),
            line_ending: session_a.line_ending,
            has_utf8_bom: session_a.has_utf8_bom,
            mode: TextSaveMode::ForceOverwrite,
        },
    )?;
    assert_eq!(fs::read(file_path.resolved_path())?, b"resolved\n");
    assert_ne!(
        forced_report.revision.content_hash,
        b_report.revision.content_hash
    );
    Ok(())
}

#[test]
fn detects_external_deletion_conflict_and_allows_explicit_force_overwrite() -> TestResult {
    let temp = TempTestDir::create("deleted-conflict")?;
    let root = StorageRoot::new(temp.path())?;

    let file_path = root.resolve_non_root("ephemeral.txt")?;
    root.atomic_write_bytes(&file_path, b"original\n")?;
    let opened = expect_editable(open_text_document(&root, "ephemeral.txt")?)?;

    fs::remove_file(file_path.resolved_path())?;

    let result = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: opened.relative_path.clone(),
            content: String::from("edited\n"),
            line_ending: opened.line_ending,
            has_utf8_bom: opened.has_utf8_bom,
            mode: TextSaveMode::IfUnmodified {
                expected_revision: opened.revision,
            },
        },
    );
    assert!(matches!(
        result,
        Err(TextError::RevisionConflict { actual, .. })
            if matches!(*actual, ConflictActualState::Deleted)
    ));
    assert!(!file_path.resolved_path().exists());

    let recreated = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: opened.relative_path,
            content: String::from("recreated\n"),
            line_ending: opened.line_ending,
            has_utf8_bom: opened.has_utf8_bom,
            mode: TextSaveMode::ForceOverwrite,
        },
    )?;
    assert_eq!(fs::read(file_path.resolved_path())?, b"recreated\n");
    assert_eq!(recreated.bytes_written, 10);
    Ok(())
}

#[test]
fn text_editor_buffer_supports_bounded_undo_redo_and_dirty_tracking() -> TestResult {
    let temp = TempTestDir::create("editor-buffer")?;
    let root = StorageRoot::new(temp.path())?;

    let path = root.resolve_non_root("draft.txt")?;
    root.atomic_write_bytes(&path, b"v0\r\n")?;
    let doc = expect_editable(open_text_document(&root, "draft.txt")?)?;

    let mut buffer = TextEditorBuffer::from_document(doc);
    assert!(!buffer.is_dirty());
    assert!(!buffer.can_undo());
    assert!(!buffer.can_redo());
    assert!(!buffer.apply_edit("v0\r\n"));
    assert!(!buffer.is_dirty());
    assert!(!buffer.undo());
    assert!(!buffer.redo());

    assert!(buffer.apply_edit("v1\n"));
    assert!(buffer.is_dirty());
    assert!(buffer.can_undo());
    assert!(!buffer.can_redo());
    assert_eq!(buffer.content(), "v1\n");

    assert!(buffer.apply_edit("v2\n"));
    assert_eq!(buffer.undo_len(), 2);

    assert!(buffer.undo());
    assert_eq!(buffer.content(), "v1\n");
    assert!(buffer.is_dirty());
    assert!(buffer.can_redo());

    assert!(buffer.undo());
    assert_eq!(buffer.content(), "v0\n");
    assert!(!buffer.is_dirty());
    assert!(!buffer.can_undo());
    assert_eq!(buffer.redo_len(), 2);

    assert!(buffer.redo());
    assert_eq!(buffer.content(), "v1\n");
    assert!(buffer.is_dirty());

    let save_report = save_text_document(&root, &buffer.save_request_if_unmodified())?;
    buffer.mark_saved(save_report.revision);
    assert!(!buffer.is_dirty());
    assert!(buffer.can_undo());

    assert!(buffer.undo());
    assert_eq!(buffer.content(), "v0\n");
    assert!(buffer.is_dirty());

    assert!(buffer.redo());
    assert_eq!(buffer.content(), "v1\n");
    assert!(!buffer.is_dirty());

    assert!(buffer.undo());
    assert!(buffer.apply_edit("v2-branch\n"));
    assert!(!buffer.can_redo());
    assert!(buffer.is_dirty());

    for step in 0..100_u32 {
        assert!(buffer.apply_edit(format!("step-{step}\n")));
    }
    assert_eq!(buffer.undo_len(), MAX_UNDO_HISTORY);
    let snapshot = buffer.snapshot();
    assert!(snapshot.is_dirty);
    assert!(snapshot.can_undo());
    assert!(!snapshot.can_redo());
    assert_eq!(snapshot.undo_depth, u64::try_from(MAX_UNDO_HISTORY)?);
    Ok(())
}

#[test]
fn enforces_memory_byte_cap_on_text_editor_buffer_undo_history() -> TestResult {
    let temp = TempTestDir::create("buffer-memory-cap")?;
    let root = StorageRoot::new(temp.path())?;

    let path = root.resolve_non_root("cap.txt")?;
    root.atomic_write_bytes(&path, b"aaaaaaaaaa")?;
    let doc = expect_editable(open_text_document(&root, "cap.txt")?)?;

    let limits = TextBufferLimits {
        max_history_entries: 64,
        max_history_bytes: 25,
    };
    let mut buffer = TextEditorBuffer::from_document_with_limits(doc, limits);
    assert!(buffer.apply_edit("bbbbbbbbbb"));
    assert!(buffer.apply_edit("cccccccccc"));
    assert!(buffer.apply_edit("dddddddddd"));
    assert!(buffer.apply_edit("eeeeeeeeee"));

    assert!(buffer.history_bytes() <= limits.max_history_bytes);
    assert_eq!(buffer.undo_len(), 2);
    assert!(buffer.undo());
    assert_eq!(buffer.content(), "dddddddddd");
    assert!(buffer.undo());
    assert_eq!(buffer.content(), "cccccccccc");
    assert!(!buffer.undo());
    assert!(buffer.history_bytes() <= limits.max_history_bytes);
    Ok(())
}

#[test]
fn handles_empty_and_single_line_txt_files_defaulting_new_lines_to_lf() -> TestResult {
    let temp = TempTestDir::create("empty-single-line")?;
    let root = StorageRoot::new(temp.path())?;

    let empty_path = root.resolve_non_root("empty.txt")?;
    root.atomic_write_bytes(&empty_path, b"")?;
    let empty_doc = expect_editable(open_text_document(&root, "empty.txt")?)?;
    assert_eq!(empty_doc.content, "");
    assert_eq!(empty_doc.line_ending, LineEndingStyle::None);
    assert_eq!(empty_doc.size_bytes, 0);

    let empty_window = read_text_window(&root, "empty.txt", 0, 64)?;
    assert_eq!(empty_window.content, "");
    assert!(!empty_window.has_more);
    assert_eq!(empty_window.total_bytes, 0);

    let single_path = root.resolve_non_root("single.txt")?;
    root.atomic_write_bytes(&single_path, b"single line")?;
    let single_doc = expect_editable(open_text_document(&root, "single.txt")?)?;
    assert_eq!(single_doc.line_ending, LineEndingStyle::None);

    let mut buffer = TextEditorBuffer::from_document(single_doc);
    assert!(buffer.apply_edit("single line\nsecond line"));
    let report = save_text_document(&root, &buffer.save_request_if_unmodified())?;
    assert_eq!(report.line_ending, LineEndingStyle::Lf);
    buffer.mark_saved(report.revision);
    assert_eq!(buffer.line_ending(), LineEndingStyle::Lf);
    assert_eq!(
        fs::read(single_path.resolved_path())?,
        b"single line\nsecond line"
    );
    Ok(())
}

fn assert_directory_txt_rejected(root: &StorageRoot, dir_name: &str) -> TestResult {
    root.create_directory(dir_name)?;
    assert!(matches!(
        open_text_document(root, dir_name),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    assert!(matches!(
        read_text_window(root, dir_name, 0, 64),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    assert!(matches!(
        save_text_document(
            root,
            &TextSaveRequest {
                relative_path: String::from(dir_name),
                content: String::from("nope"),
                line_ending: LineEndingStyle::Lf,
                has_utf8_bom: false,
                mode: TextSaveMode::ForceOverwrite,
            }
        ),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    Ok(())
}

#[cfg(unix)]
fn assert_platform_escape_rejected(
    root: &StorageRoot,
    storage_dir: &Path,
    outside_dir: &Path,
) -> TestResult {
    use std::os::unix::fs::symlink;
    symlink(
        outside_dir.join("secret.txt"),
        storage_dir.join("escape.txt"),
    )?;
    assert!(matches!(
        open_text_document(root, "escape.txt"),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    assert!(matches!(
        read_text_window(root, "escape.txt", 0, 64),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    Ok(())
}

#[cfg(windows)]
fn assert_platform_escape_rejected(
    root: &StorageRoot,
    storage_dir: &Path,
    outside_dir: &Path,
) -> TestResult {
    let junction = storage_dir.join("escape_dir");
    create_windows_junction(&junction, outside_dir)?;
    let _guard = RemoveDirOnDrop(junction);
    assert!(matches!(
        open_text_document(root, "escape_dir/secret.txt"),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    assert!(matches!(
        read_text_window(root, "escape_dir/secret.txt", 0, 64),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    Ok(())
}

#[test]
fn rejects_non_txt_paths_and_traversal_outside_storage_root() -> TestResult {
    let temp = TempTestDir::create("path-guards")?;
    let storage_dir = temp.path().join("storage");
    let outside_dir = temp.path().join("outside");
    fs::create_dir(&storage_dir)?;
    fs::create_dir(&outside_dir)?;
    fs::write(outside_dir.join("secret.txt"), b"outside secret")?;

    let root = StorageRoot::new(&storage_dir)?;

    assert!(is_txt_file_name("note.txt"));
    assert!(is_txt_file_name("NOTE.TXT"));
    assert!(is_txt_file_name("archive.2026.TxT"));
    assert!(!is_txt_file_name(".txt"));
    assert!(!is_txt_file_name("image.png"));
    assert!(!is_txt_file_name("notes.md"));
    assert!(!is_txt_file_name("notes.txt.bak"));

    for arbitrary_name in ["notes.md", "config.json", "notes.txt.bak", "README"] {
        let p = root.resolve_non_root(arbitrary_name)?;
        root.atomic_write_bytes(&p, b"line one\nline two\n")?;
        let opened = open_text_document(&root, arbitrary_name)?;
        assert!(matches!(opened, TextOpenOutcome::Editable(_)));
        let window = read_text_window(&root, arbitrary_name, 0, 64)?;
        assert!(window.content.starts_with("line one"));
        let saved = save_text_document(
            &root,
            &TextSaveRequest {
                relative_path: String::from(arbitrary_name),
                content: String::from("updated\n"),
                line_ending: LineEndingStyle::Lf,
                has_utf8_bom: false,
                mode: TextSaveMode::ForceOverwrite,
            },
        )?;
        assert_eq!(saved.bytes_written, 8);
    }

    let binary_path = root.resolve_non_root("image.png")?;
    root.atomic_write_bytes(&binary_path, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR")?;
    assert!(matches!(
        open_text_document(&root, "image.png"),
        Err(TextError::BinaryContent { .. })
    ));
    assert!(matches!(
        read_text_window(&root, "image.png", 0, 64),
        Err(TextError::BinaryContent { .. })
    ));

    for traversal in [
        "",
        "../outside/secret.txt",
        "sub/../../outside/secret.txt",
        "/etc/passwd.txt",
        "C:/Windows/system.txt",
        "sub\\nested.txt",
    ] {
        assert!(
            matches!(
                open_text_document(&root, traversal),
                Err(TextError::Storage {
                    source: ZeexError::InvalidPath { .. }
                })
            ),
            "expected InvalidPath for {traversal:?}"
        );
        assert!(matches!(
            read_text_window(&root, traversal, 0, 64),
            Err(TextError::Storage {
                source: ZeexError::InvalidPath { .. }
            })
        ));
    }

    assert_directory_txt_rejected(&root, "dir-named.txt")?;
    assert_platform_escape_rejected(&root, &storage_dir, &outside_dir)?;
    Ok(())
}

#[test]
fn serializes_text_models_and_errors_cleanly_to_json() -> TestResult {
    let temp = TempTestDir::create("serde-roundtrip")?;
    let root = StorageRoot::new(temp.path())?;

    let path = root.resolve_non_root("json-check.txt")?;
    root.atomic_write_bytes(&path, b"hello\n")?;
    let outcome = open_text_document(&root, "json-check.txt")?;
    let outcome_json = serde_json::to_string(&outcome)?;
    let decoded_outcome: TextOpenOutcome = serde_json::from_str(&outcome_json)?;
    assert_eq!(decoded_outcome, outcome);

    let err = TextError::UnsupportedExtension {
        path: String::from("photo.png"),
    };
    let err_json = serde_json::to_string(&err)?;
    let decoded_err: TextError = serde_json::from_str(&err_json)?;
    assert_eq!(decoded_err, err);

    let storage_err = TextError::Storage {
        source: ZeexError::NotFound {
            path: String::from("missing.txt"),
        },
    };
    let storage_json = serde_json::to_string(&storage_err)?;
    let decoded_storage: TextError = serde_json::from_str(&storage_json)?;
    assert_eq!(decoded_storage, storage_err);
    Ok(())
}

fn create_escape_dir_link(link_path: &Path, target_dir: &Path) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        create_windows_junction(link_path, target_dir)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(target_dir, link_path)?;
        Ok(())
    }
}

struct RemoveEscapeLinkOnDrop(PathBuf);

impl Drop for RemoveEscapeLinkOnDrop {
    fn drop(&mut self) {
        if fs::remove_dir(&self.0).is_err() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

#[test]
fn text_open_window_and_save_reject_symlink_and_junction_escapes() -> TestResult {
    let temp = TempTestDir::create("text-handle-confinement")?;
    let storage_dir = temp.path().join("storage");
    let outside_dir = temp.path().join("outside");
    fs::create_dir_all(storage_dir.join("safe"))?;
    fs::create_dir_all(&outside_dir)?;
    fs::write(outside_dir.join("note.txt"), b"outside-secret\n")?;

    let root = StorageRoot::new(&storage_dir)?;
    let inside_target = root.resolve_non_root("safe/note.txt")?;
    root.atomic_write_bytes(&inside_target, b"inside-initial\n")?;
    let opened = expect_editable(open_text_document(&root, "safe/note.txt")?)?;

    let safe_path = storage_dir.join("safe");
    let saved_path = storage_dir.join("saved");
    fs::rename(&safe_path, &saved_path)?;
    create_escape_dir_link(&safe_path, &outside_dir)?;
    let _link_guard = RemoveEscapeLinkOnDrop(safe_path);

    assert!(matches!(
        open_text_document(&root, "safe/note.txt"),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    assert!(matches!(
        read_text_window(&root, "safe/note.txt", 0, 64),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    assert!(matches!(
        save_text_document(
            &root,
            &TextSaveRequest {
                relative_path: String::from("safe/note.txt"),
                content: String::from("overwritten\n"),
                line_ending: LineEndingStyle::Lf,
                has_utf8_bom: false,
                mode: TextSaveMode::IfUnmodified {
                    expected_revision: opened.revision,
                },
            },
        ),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    assert!(matches!(
        save_text_document(
            &root,
            &TextSaveRequest {
                relative_path: String::from("safe/note.txt"),
                content: String::from("forced\n"),
                line_ending: LineEndingStyle::Lf,
                has_utf8_bom: false,
                mode: TextSaveMode::ForceOverwrite,
            },
        ),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));
    assert!(matches!(
        save_text_document(
            &root,
            &TextSaveRequest {
                relative_path: String::from("safe/injected.txt"),
                content: String::from("injected\n"),
                line_ending: LineEndingStyle::Lf,
                has_utf8_bom: false,
                mode: TextSaveMode::ForceOverwrite,
            },
        ),
        Err(TextError::Storage {
            source: ZeexError::InvalidPath { .. }
        })
    ));

    assert_eq!(fs::read(outside_dir.join("note.txt"))?, b"outside-secret\n");
    assert!(!outside_dir.join("injected.txt").exists());
    Ok(())
}

#[test]
fn rejects_excessive_max_editable_bytes_window_bytes_and_save_content() -> TestResult {
    let temp = TempTestDir::create("hard-ceilings")?;
    let root = StorageRoot::new(temp.path())?;
    let note_path = root.resolve_non_root("note.txt")?;
    root.atomic_write_bytes(&note_path, b"hello\n")?;

    let huge_editable = open_text_document_with_options(
        &root,
        "note.txt",
        TextOpenOptions {
            max_editable_bytes: MAX_EDITABLE_TEXT_BYTES_LIMIT.saturating_add(1),
        },
    );
    assert!(matches!(
        huge_editable,
        Err(TextError::LimitExceeded {
            limit_bytes,
            ..
        }) if limit_bytes == MAX_EDITABLE_TEXT_BYTES_LIMIT
    ));

    let huge_window = read_text_window(
        &root,
        "note.txt",
        0,
        MAX_TEXT_WINDOW_BYTES.saturating_add(1),
    );
    assert!(matches!(
        huge_window,
        Err(TextError::InvalidWindowRequest { .. })
    ));

    let oversized_content = "a".repeat(MAX_EDITABLE_TEXT_BYTES_LIMIT.saturating_add(1));
    let huge_save = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: String::from("note.txt"),
            content: oversized_content,
            line_ending: LineEndingStyle::Lf,
            has_utf8_bom: false,
            mode: TextSaveMode::ForceOverwrite,
        },
    );
    assert!(matches!(
        huge_save,
        Err(TextError::LimitExceeded {
            limit_bytes,
            ..
        }) if limit_bytes == MAX_EDITABLE_TEXT_BYTES_LIMIT
    ));
    Ok(())
}

#[test]
fn concurrent_strict_saves_across_storage_roots_yield_single_winner_and_conflict() -> TestResult {
    let temp = TempTestDir::create("concurrent-strict-save")?;
    let setup_root = StorageRoot::new(temp.path())?;
    let target = setup_root.resolve_non_root("race.txt")?;

    for round in 0_u32..12 {
        let initial = format!("round-{round}-base\n");
        setup_root.atomic_write_bytes(&target, initial.as_bytes())?;
        let base_doc = expect_editable(open_text_document(&setup_root, "race.txt")?)?;
        let expected_revision = base_doc.revision;

        let barrier = Arc::new(Barrier::new(2));
        let path_a = temp.path().to_path_buf();
        let path_b = temp.path().to_path_buf();
        let barrier_a = Arc::clone(&barrier);
        let barrier_b = Arc::clone(&barrier);
        let rev_a = expected_revision.clone();
        let rev_b = expected_revision;
        let payload_a = format!("round-{round}-writer-alpha\n");
        let payload_b = format!("round-{round}-writer-beta\n");
        let expected_a = payload_a.clone();
        let expected_b = payload_b.clone();

        let thread_a = thread::spawn(move || -> Result<bool, String> {
            let root = StorageRoot::new(&path_a).map_err(|error| error.to_string())?;
            let _ = barrier_a.wait();
            match save_text_document(
                &root,
                &TextSaveRequest {
                    relative_path: String::from("race.txt"),
                    content: payload_a,
                    line_ending: LineEndingStyle::Lf,
                    has_utf8_bom: false,
                    mode: TextSaveMode::IfUnmodified {
                        expected_revision: rev_a,
                    },
                },
            ) {
                Ok(_) => Ok(true),
                Err(TextError::RevisionConflict { .. }) => Ok(false),
                Err(error) => Err(error.to_string()),
            }
        });

        let thread_b = thread::spawn(move || -> Result<bool, String> {
            let root = StorageRoot::new(&path_b).map_err(|error| error.to_string())?;
            let _ = barrier_b.wait();
            match save_text_document(
                &root,
                &TextSaveRequest {
                    relative_path: String::from("race.txt"),
                    content: payload_b,
                    line_ending: LineEndingStyle::Lf,
                    has_utf8_bom: false,
                    mode: TextSaveMode::IfUnmodified {
                        expected_revision: rev_b,
                    },
                },
            ) {
                Ok(_) => Ok(true),
                Err(TextError::RevisionConflict { .. }) => Ok(false),
                Err(error) => Err(error.to_string()),
            }
        });

        let a_won = thread_a
            .join()
            .map_err(|_| "writer A panicked")?
            .map_err(|error| -> Box<dyn Error> { error.into() })?;
        let b_won = thread_b
            .join()
            .map_err(|_| "writer B panicked")?
            .map_err(|error| -> Box<dyn Error> { error.into() })?;
        assert_ne!(a_won, b_won);

        let disk_bytes = fs::read(target.resolved_path())?;
        if a_won {
            assert_eq!(disk_bytes, expected_a.as_bytes());
        } else {
            assert_eq!(disk_bytes, expected_b.as_bytes());
        }
    }

    assert_eq!(
        count_non_lock_entries_in_dir(&temp.path().join(INTERNAL_TEMP_DIR_NAME))?,
        0
    );
    Ok(())
}

#[test]
fn opens_protected_and_read_only_txt_strictly_read_only_and_rejects_save() -> TestResult {
    let temp = TempTestDir::create("readonly-protected")?;
    let root = StorageRoot::new(temp.path())?;

    fs::create_dir_all(root.internal_temp_dir())?;
    fs::write(
        root.internal_temp_dir().join("audit.txt"),
        b"line one\nline two\n",
    )?;
    match open_text_document(&root, ".zeex-temp/audit.txt")? {
        TextOpenOutcome::ReadOnlyProtected(doc) => {
            assert!(doc.readonly);
            assert_eq!(doc.protection, zeex_core::PathProtection::InternalReadOnly);
        }
        other => return Err(format!("expected ReadOnlyProtected, got {other:?}").into()),
    }
    let window = read_text_window(&root, ".zeex-temp/audit.txt", 0, 1024)?;
    assert_eq!(window.content, "line one\nline two\n");
    assert!(matches!(
        save_text_document(
            &root,
            &TextSaveRequest {
                relative_path: String::from(".zeex-temp/audit.txt"),
                content: String::from("tampered"),
                line_ending: LineEndingStyle::Lf,
                has_utf8_bom: false,
                mode: TextSaveMode::ForceOverwrite,
            }
        ),
        Err(TextError::Storage {
            source: ZeexError::ReadOnlyPath { .. }
        })
    ));

    let os_ro = temp.path().join("locked.txt");
    fs::write(&os_ro, b"immutable text")?;
    let orig_perms = fs::metadata(&os_ro)?.permissions();
    let mut ro_perms = orig_perms.clone();
    ro_perms.set_readonly(true);
    fs::set_permissions(&os_ro, ro_perms)?;

    let outcome = open_text_document(&root, "locked.txt")?;
    let save_result = save_text_document(
        &root,
        &TextSaveRequest {
            relative_path: String::from("locked.txt"),
            content: String::from("changed"),
            line_ending: LineEndingStyle::Lf,
            has_utf8_bom: false,
            mode: TextSaveMode::ForceOverwrite,
        },
    );

    fs::set_permissions(&os_ro, orig_perms)?;

    match outcome {
        TextOpenOutcome::ReadOnlyProtected(doc) => {
            assert!(doc.readonly);
            assert_eq!(doc.protection, zeex_core::PathProtection::SystemReadOnly);
        }
        other => return Err(format!("expected ReadOnlyProtected, got {other:?}").into()),
    }
    assert!(matches!(
        save_result,
        Err(TextError::Storage {
            source: ZeexError::ReadOnlyPath { .. }
        })
    ));
    Ok(())
}
