use std::convert::Infallible;
use std::fs::File;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use http::Method;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use http_body_util::StreamBody;
use hyper::body::Frame;
use tokio::sync::mpsc;
use tokio::time::timeout;
use zeex_core::fs::{FolderEntry, FolderPlan, validate_non_root_path};
use zeex_core::{
    ConflictPolicy, ConflictResolution, STREAM_COPY_BUFFER_BYTES, StorageEntryKind, StorageRoot,
    UploadOutcome, ZeexError,
};
use zeex_protocol::{
    FILE_UPLOAD_MEDIA_TYPE, FILE_UPLOAD_PATH, FOLDER_UPLOAD_MEDIA_TYPE, FOLDER_UPLOAD_PATH,
    FileUpload, FolderUploadEntry, MAX_UPLOAD_METADATA_BYTES,
};

use crate::{Client, REMOTE_IO_TIMEOUT, RemoteError, RemoteFailure, decode, transport};

#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadProgress {
    pub sent_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum BatchUploadOutcome {
    Completed {
        entries: Vec<UploadOutcome>,
        applied_to_all_policy: Option<ConflictPolicy>,
    },
    ConflictRequired {
        completed: Vec<UploadOutcome>,
        source: String,
        destination: String,
        remaining: Vec<String>,
    },
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn stalled(_: tokio::time::error::Elapsed) -> RemoteError {
    RemoteError::new("upload_timeout", "upload stalled")
}

fn worker_failed(_: tokio::task::JoinError) -> RemoteError {
    RemoteError::new("upload_worker_failed", "upload reader stopped")
}

fn read_failed(_: std::io::Error) -> RemoteError {
    RemoteError::new("upload_read_failed", "cannot read the source file")
}

fn encode_entry(entry: &FolderEntry, out: &mut Vec<u8>) -> Result<(), RemoteError> {
    let start = out.len();
    let wire = match entry.file_size {
        Some(size_bytes) => FolderUploadEntry::File {
            path: entry.path.to_string(),
            size_bytes,
        },
        None => FolderUploadEntry::Directory {
            path: entry.path.to_string(),
        },
    };
    serde_json::to_writer(&mut *out, &wire)
        .map_err(|_| RemoteError::new("invalid_upload", "cannot encode folder entry"))?;
    if out.len() - start > MAX_UPLOAD_METADATA_BYTES {
        return Err(RemoteError::new(
            "invalid_upload",
            "folder entry metadata too large",
        ));
    }
    out.push(b'\n');
    Ok(())
}

fn folder_payload_bytes(plan: &FolderPlan) -> Result<u64, RemoteError> {
    let mut scratch = Vec::new();
    let mut total = 0_u64;
    for entry in plan.entries() {
        scratch.clear();
        encode_entry(entry, &mut scratch)?;
        let entry_bytes = (scratch.len() as u64)
            .checked_add(entry.file_size.unwrap_or(0))
            .ok_or_else(|| RemoteError::new("invalid_upload", "folder too large"))?;
        total = total
            .checked_add(entry_bytes)
            .ok_or_else(|| RemoteError::new("invalid_upload", "folder too large"))?;
    }
    Ok(total)
}

struct FolderStream {
    plan: FolderPlan,
    index: usize,
    file: Option<(File, u64)>,
}

impl FolderStream {
    fn next_chunk(&mut self, limit: usize) -> Result<Bytes, RemoteFailure> {
        let mut out = Vec::with_capacity(limit.min(STREAM_COPY_BUFFER_BYTES));
        while out.len() < limit {
            if let Some((file, remaining)) = self.file.as_mut() {
                let space = limit - out.len();
                let count = usize::try_from(*remaining).unwrap_or(usize::MAX).min(space);
                let start = out.len();
                out.resize(start + count, 0);
                let slice = out.get_mut(start..start + count).ok_or_else(|| {
                    RemoteError::new("upload_read_failed", "cannot prepare upload buffer")
                })?;
                let read = file.read(slice).map_err(read_failed)?;
                out.truncate(start + read);
                if read == 0 {
                    return Err(RemoteError::new(
                        "upload_read_failed",
                        "file size changed during transfer",
                    )
                    .into());
                }
                *remaining -= read as u64;
                if *remaining == 0 {
                    let mut probe = [0_u8; 1];
                    if file.read(&mut probe).map_err(read_failed)? != 0 {
                        return Err(RemoteError::new(
                            "upload_read_failed",
                            "file size changed during transfer",
                        )
                        .into());
                    }
                    self.file = None;
                }
                continue;
            }
            let Some(entry) = self.plan.entries().get(self.index) else {
                break;
            };
            let before = out.len();
            encode_entry(entry, &mut out)?;
            if out.len() > limit && before > 0 {
                out.truncate(before);
                break;
            }
            self.index += 1;
            if let Some(size) = entry.file_size {
                let file = self.plan.open_file(entry).map_err(RemoteFailure::Core)?;
                if size > 0 {
                    self.file = Some((file, size));
                }
            }
        }
        Ok(Bytes::from(out))
    }
}

async fn produce_file(
    mut file: File,
    total_bytes: u64,
    prefix: Bytes,
    tx: mpsc::Sender<Bytes>,
    mut progress: impl FnMut(UploadProgress) -> Result<(), RemoteFailure>,
) -> Result<(), RemoteFailure> {
    let mut report = UploadProgress {
        sent_bytes: 0,
        total_bytes,
    };
    progress(report)?;
    if timeout(REMOTE_IO_TIMEOUT, tx.send(prefix))
        .await
        .map_err(stalled)?
        .is_err()
    {
        return Ok(());
    }
    while report.sent_bytes < total_bytes {
        let Ok(permit) = timeout(REMOTE_IO_TIMEOUT, tx.reserve())
            .await
            .map_err(stalled)?
        else {
            return Ok(());
        };
        let remaining = total_bytes - report.sent_bytes;
        let (reader, data) = tokio::task::spawn_blocking(move || {
            let count = usize::try_from(remaining)
                .unwrap_or(usize::MAX)
                .min(STREAM_COPY_BUFFER_BYTES);
            let mut bytes = vec![0; count];
            file.read_exact(&mut bytes)?;
            Ok::<_, std::io::Error>((file, Bytes::from(bytes)))
        })
        .await
        .map_err(worker_failed)?
        .map_err(read_failed)?;
        file = reader;
        report.sent_bytes += data.len() as u64;
        progress(report)?;
        permit.send(data);
    }
    Ok(())
}

async fn produce_folder(
    plan: FolderPlan,
    total_bytes: u64,
    prefix: Bytes,
    tx: mpsc::Sender<Bytes>,
    mut progress: impl FnMut(UploadProgress) -> Result<(), RemoteFailure>,
) -> Result<(), RemoteFailure> {
    let mut report = UploadProgress {
        sent_bytes: 0,
        total_bytes,
    };
    progress(report)?;
    if timeout(REMOTE_IO_TIMEOUT, tx.send(prefix))
        .await
        .map_err(stalled)?
        .is_err()
    {
        return Ok(());
    }
    let mut stream = FolderStream {
        plan,
        index: 0,
        file: None,
    };
    while report.sent_bytes < total_bytes {
        let Ok(permit) = timeout(REMOTE_IO_TIMEOUT, tx.reserve())
            .await
            .map_err(stalled)?
        else {
            return Ok(());
        };
        let remaining = total_bytes - report.sent_bytes;
        let (next_stream, data) = tokio::task::spawn_blocking(move || {
            let limit = usize::try_from(remaining)
                .unwrap_or(usize::MAX)
                .min(STREAM_COPY_BUFFER_BYTES);
            let data = stream.next_chunk(limit)?;
            Ok::<_, RemoteFailure>((stream, data))
        })
        .await
        .map_err(worker_failed)??;
        stream = next_stream;
        if data.is_empty() {
            return Err(RemoteError::new(
                "upload_read_failed",
                "folder stream ended before completion",
            )
            .into());
        }
        report.sent_bytes += data.len() as u64;
        progress(report)?;
        permit.send(data);
    }
    Ok(())
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn conflict_occurred(destination: &str, outcome: &UploadOutcome) -> bool {
    match outcome {
        UploadOutcome::Skipped { .. } => true,
        UploadOutcome::Stored {
            path,
            overwritten_trash_item_id,
        } => overwritten_trash_item_id.is_some() || path != destination,
    }
}

fn validate_outcome(request: &FileUpload, result: &UploadOutcome) -> Result<(), RemoteError> {
    let valid = match result {
        UploadOutcome::Skipped { path } => {
            request.on_conflict == Some(ConflictPolicy::Skip) && path == &request.destination
        }
        UploadOutcome::Stored {
            path,
            overwritten_trash_item_id,
        } => {
            if path == &request.destination {
                overwritten_trash_item_id.is_none()
                    || request.on_conflict == Some(ConflictPolicy::Overwrite)
            } else {
                request.on_conflict == Some(ConflictPolicy::Rename)
                    && overwritten_trash_item_id.is_none()
                    && validate_non_root_path(path).is_ok()
                    && parent(path) == parent(&request.destination)
            }
        }
    };
    if !valid {
        return Err(RemoteError::new(
            "invalid_upload_response",
            "upload result does not match the destination or conflict policy",
        ));
    }
    Ok(())
}

fn resolve_batch_items(
    root: &StorageRoot,
    sources: &[String],
    destination_dir: &str,
) -> Result<Vec<(String, StorageEntryKind, String)>, ZeexError> {
    if sources.is_empty() {
        return Err(ZeexError::InvalidPath {
            path: destination_dir.to_owned(),
            reason: "batch upload requires at least one source".into(),
        });
    }
    if !destination_dir.is_empty() {
        validate_non_root_path(destination_dir)?;
    }
    let mut items = Vec::with_capacity(sources.len());
    for source in sources {
        let validated = root.resolve_non_root(source)?;
        let name = validated
            .file_name()
            .ok_or_else(|| ZeexError::InvalidPath {
                path: source.clone(),
                reason: "upload source does not have an entry name".into(),
            })?;
        let meta = root.entry_metadata(validated.relative_path())?;
        if !matches!(
            meta.kind,
            StorageEntryKind::File | StorageEntryKind::Directory
        ) {
            return Err(ZeexError::InvalidPath {
                path: source.clone(),
                reason: "only regular files and folders can be uploaded".into(),
            });
        }
        let destination = if destination_dir.is_empty() {
            name.to_owned()
        } else {
            format!("{destination_dir}/{name}")
        };
        items.push((validated.relative_path().to_owned(), meta.kind, destination));
    }
    Ok(items)
}

impl Client {
    async fn send_upload<F>(
        &self,
        endpoint_path: &str,
        media_type: &str,
        metadata: FileUpload,
        produce: impl FnOnce(Bytes, mpsc::Sender<Bytes>) -> F,
    ) -> Result<UploadOutcome, RemoteFailure>
    where
        F: Future<Output = Result<(), RemoteFailure>>,
    {
        let mut prefix = serde_json::to_vec(&metadata)
            .map_err(|_| RemoteError::new("invalid_upload", "cannot encode upload metadata"))?;
        if prefix.len() > MAX_UPLOAD_METADATA_BYTES {
            return Err(RemoteError::new("invalid_upload", "upload metadata too large").into());
        }
        prefix.push(b'\n');
        let length = metadata
            .size_bytes
            .checked_add(prefix.len() as u64)
            .ok_or_else(|| RemoteError::new("invalid_upload", "upload too large"))?;
        let (tx, rx) = mpsc::channel::<Bytes>(1);
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            let bytes = rx.recv().await?;
            Some((Ok::<_, Infallible>(Frame::data(bytes)), rx))
        });
        let request = self
            .endpoint
            .request_builder(Some(&self.credentials), Method::POST, endpoint_path)?
            .header(CONTENT_TYPE, media_type)
            .header(CONTENT_LENGTH, length)
            .body(StreamBody::new(Box::pin(stream)))
            .map_err(transport::request_build_failed)?;
        let response =
            self.endpoint
                .send(request, std::future::pending(), transport::collect_response);
        tokio::pin!(response);
        let (status, body) = tokio::select! {
            biased;
            result = &mut response => result?,
            sent = produce(prefix.into(), tx) => {
                sent?;
                timeout(REMOTE_IO_TIMEOUT, response).await.map_err(stalled)??
            }
        };
        let outcome = decode(status, &body)?;
        validate_outcome(&metadata, &outcome)?;
        Ok(outcome)
    }

    pub async fn upload_file(
        &self,
        root: &StorageRoot,
        source: &str,
        destination: &str,
        on_conflict: Option<ConflictPolicy>,
        progress: impl FnMut(UploadProgress) -> Result<(), RemoteFailure>,
    ) -> Result<UploadOutcome, RemoteFailure> {
        let transfer = async {
            validate_non_root_path(destination).map_err(RemoteFailure::Core)?;
            let root = root.clone();
            let source = source.to_owned();
            let (file, size_bytes) = tokio::task::spawn_blocking(move || {
                let file = root.open_file(&source).map_err(RemoteFailure::Core)?;
                let size = file.metadata().map_err(read_failed)?.len();
                Ok::<_, RemoteFailure>((file, size))
            })
            .await
            .map_err(worker_failed)??;
            let metadata = FileUpload {
                destination: destination.to_owned(),
                size_bytes,
                on_conflict,
            };
            self.send_upload(
                FILE_UPLOAD_PATH,
                FILE_UPLOAD_MEDIA_TYPE,
                metadata,
                |prefix, tx| produce_file(file, size_bytes, prefix, tx, progress),
            )
            .await
        };
        tokio::select! {
            biased;
            error = self.closed() => Err(error.into()),
            result = transfer => result,
        }
    }

    pub async fn upload_folder(
        &self,
        root: &StorageRoot,
        source: &str,
        destination: &str,
        on_conflict: Option<ConflictPolicy>,
        progress: impl FnMut(UploadProgress) -> Result<(), RemoteFailure>,
    ) -> Result<UploadOutcome, RemoteFailure> {
        let transfer = async {
            validate_non_root_path(destination).map_err(RemoteFailure::Core)?;
            let root = root.clone();
            let source = source.to_owned();
            let cancelled = Arc::new(AtomicBool::new(false));
            let _guard = CancelOnDrop(Arc::clone(&cancelled));
            let (plan, size_bytes) = tokio::task::spawn_blocking(move || {
                let plan = root
                    .plan_folder(&source, || cancelled.load(Ordering::Relaxed))
                    .map_err(RemoteFailure::Core)?;
                let size = folder_payload_bytes(&plan)?;
                Ok::<_, RemoteFailure>((plan, size))
            })
            .await
            .map_err(worker_failed)??;
            let metadata = FileUpload {
                destination: destination.to_owned(),
                size_bytes,
                on_conflict,
            };
            self.send_upload(
                FOLDER_UPLOAD_PATH,
                FOLDER_UPLOAD_MEDIA_TYPE,
                metadata,
                |prefix, tx| produce_folder(plan, size_bytes, prefix, tx, progress),
            )
            .await
        };
        tokio::select! {
            biased;
            error = self.closed() => Err(error.into()),
            result = transfer => result,
        }
    }

    pub async fn upload_entries(
        &self,
        root: &StorageRoot,
        sources: &[String],
        destination_dir: &str,
        conflict_resolution: Option<ConflictResolution>,
        mut progress: impl FnMut(&str, UploadProgress) -> Result<(), RemoteFailure>,
    ) -> Result<BatchUploadOutcome, RemoteFailure> {
        let root_clone = root.clone();
        let sources_owned = sources.to_vec();
        let destination_owned = destination_dir.to_owned();
        let resolve = async {
            tokio::task::spawn_blocking(move || {
                resolve_batch_items(&root_clone, &sources_owned, &destination_owned)
            })
            .await
            .map_err(worker_failed)?
            .map_err(RemoteFailure::Core)
        };
        let items = tokio::select! {
            biased;
            error = self.closed() => return Err(error.into()),
            result = resolve => result?,
        };

        let mut pending = conflict_resolution;
        let mut sticky = None;
        let mut completed = Vec::with_capacity(items.len());

        for (index, (source, kind, destination)) in items.iter().enumerate() {
            let policy = sticky.or_else(|| pending.map(|resolution| resolution.policy));
            let outcome = match kind {
                StorageEntryKind::File => {
                    self.upload_file(root, source, destination, policy, |report| {
                        progress(source, report)
                    })
                    .await
                }
                StorageEntryKind::Directory => {
                    self.upload_folder(root, source, destination, policy, |report| {
                        progress(source, report)
                    })
                    .await
                }
                StorageEntryKind::Symlink => continue,
            };
            match outcome {
                Ok(entry) => {
                    if conflict_occurred(destination, &entry)
                        && sticky.is_none()
                        && let Some(consumed) = pending.take()
                        && consumed.apply_to_all
                    {
                        sticky = Some(consumed.policy);
                    }
                    completed.push(entry);
                }
                Err(RemoteFailure::Core(ZeexError::AlreadyExists { .. })) if policy.is_none() => {
                    return Ok(BatchUploadOutcome::ConflictRequired {
                        completed,
                        source: source.clone(),
                        destination: destination.clone(),
                        remaining: sources.get(index..).unwrap_or_default().to_vec(),
                    });
                }
                Err(error) => return Err(error),
            }
        }
        Ok(BatchUploadOutcome::Completed {
            entries: completed,
            applied_to_all_policy: sticky,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_rename_must_stay_in_the_requested_directory() {
        let request = FileUpload {
            destination: "docs/note.txt".into(),
            size_bytes: 0,
            on_conflict: Some(ConflictPolicy::Rename),
        };
        let stored = |path: &str| UploadOutcome::Stored {
            path: path.into(),
            overwritten_trash_item_id: None,
        };
        assert!(validate_outcome(&request, &stored("docs/note (1).txt")).is_ok());
        for path in ["other/note.txt", "docs/..", "docs/sub/file", "note.txt"] {
            assert!(validate_outcome(&request, &stored(path)).is_err());
        }
        assert!(
            validate_outcome(
                &request,
                &UploadOutcome::Skipped {
                    path: request.destination.clone()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn conflict_detection_distinguishes_clean_writes_from_resolved_collisions() {
        let clean = UploadOutcome::Stored {
            path: "docs/a.txt".into(),
            overwritten_trash_item_id: None,
        };
        assert!(!conflict_occurred("docs/a.txt", &clean));
        let renamed = UploadOutcome::Stored {
            path: "docs/a (1).txt".into(),
            overwritten_trash_item_id: None,
        };
        assert!(conflict_occurred("docs/a.txt", &renamed));
        let skipped = UploadOutcome::Skipped {
            path: "docs/a.txt".into(),
        };
        assert!(conflict_occurred("docs/a.txt", &skipped));
    }
}
