use std::time::Duration;

use axum::body::{Body, BodyDataStream, Bytes};
use axum::extract::{Extension, State};
use axum::response::Response;
use futures_util::StreamExt;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderMap, StatusCode};
use zeex_core::fs::{PreparedEntry, StagedFolder};
use zeex_core::{ConflictPolicy, StorageRoot, ZeexError};
use zeex_protocol::{
    FILE_UPLOAD_MEDIA_TYPE, FOLDER_UPLOAD_MEDIA_TYPE, FileUpload, FolderUploadEntry,
    MAX_UPLOAD_METADATA_BYTES,
};

use super::guard::{
    ConnectionContext, current_unix_secs, json_envelope_response, json_error_response,
};
use super::router::{AppState, auth_error_response, authenticate_request, status_for_zeex_error};
use crate::auth::AuthError;

#[derive(Clone, Copy)]
enum UploadKind {
    File,
    Folder,
}

impl UploadKind {
    const fn media_type(self) -> &'static str {
        match self {
            Self::File => FILE_UPLOAD_MEDIA_TYPE,
            Self::Folder => FOLDER_UPLOAD_MEDIA_TYPE,
        }
    }
}

enum Failure {
    Invalid,
    Timeout,
    Core(ZeexError),
}

impl Failure {
    fn response(self) -> Response {
        match self {
            Self::Invalid => json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_upload",
                "expected upload metadata and exactly the declared number of bytes".into(),
            ),
            Self::Timeout => json_error_response(
                StatusCode::REQUEST_TIMEOUT,
                "upload_timeout",
                "upload stalled".into(),
            ),
            Self::Core(error) => json_envelope_response(status_for_zeex_error(&error), error),
        }
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| {
        Err(Failure::Core(ZeexError::Internal {
            detail: "upload worker stopped".into(),
        }))
    })
}

async fn storage<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ZeexError> + Send + 'static,
) -> Result<T, Failure> {
    blocking(move || work().map_err(Failure::Core)).await
}

async fn next(stream: &mut BodyDataStream) -> Result<Option<Bytes>, Failure> {
    tokio::time::timeout(Duration::from_secs(30), stream.next())
        .await
        .map_err(|_| Failure::Timeout)?
        .transpose()
        .map_err(|_| Failure::Invalid)
}

async fn metadata(
    stream: &mut BodyDataStream,
    length: u64,
) -> Result<(FileUpload, Bytes), Failure> {
    let mut line = Vec::new();
    while let Some(mut chunk) = next(stream).await? {
        let end = chunk.iter().position(|&b| b == b'\n');
        let count = end.unwrap_or(chunk.len());
        if line.len() + count > MAX_UPLOAD_METADATA_BYTES {
            return Err(Failure::Invalid);
        }
        line.extend_from_slice(&chunk.split_to(count));
        if end.is_some() {
            let request: FileUpload =
                serde_json::from_slice(&line).map_err(|_| Failure::Invalid)?;
            if length.checked_sub(line.len() as u64 + 1) != Some(request.size_bytes) {
                return Err(Failure::Invalid);
            }
            return Ok((request, chunk.slice(1..)));
        }
    }
    Err(Failure::Invalid)
}

async fn receive_file(
    root: StorageRoot,
    mut stream: BodyDataStream,
    request: FileUpload,
    mut chunk: Bytes,
) -> Result<(PreparedEntry, Option<ConflictPolicy>), Failure> {
    let mut staged = storage(move || root.stage_upload(&request.destination)).await?;
    let mut remaining = request.size_bytes;
    loop {
        if !chunk.is_empty() {
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or(Failure::Invalid)?;
            staged = storage(move || {
                staged.append(&chunk)?;
                Ok(staged)
            })
            .await?;
        }
        let Some(data) = next(&mut stream).await? else {
            break;
        };
        chunk = data;
    }
    if remaining != 0 {
        return Err(Failure::Invalid);
    }
    Ok((
        storage(move || staged.prepare()).await?,
        request.on_conflict,
    ))
}

fn apply_folder_chunk(
    staged: &mut StagedFolder,
    line: &mut Vec<u8>,
    chunk: &mut Bytes,
) -> Result<(), Failure> {
    let mut steps = 0_u8;
    while !chunk.is_empty() && steps < 64 {
        let left = staged.remaining();
        if left > 0 {
            let count = usize::try_from(left).unwrap_or(usize::MAX).min(chunk.len());
            let data = chunk.split_to(count);
            staged.append(&data).map_err(Failure::Core)?;
            if staged.remaining() == 0 {
                steps += 1;
            }
            continue;
        }
        let end = chunk.iter().position(|&b| b == b'\n');
        let count = end.unwrap_or(chunk.len());
        if line.len() + count > MAX_UPLOAD_METADATA_BYTES {
            return Err(Failure::Invalid);
        }
        line.extend_from_slice(&chunk.split_to(count));
        if end.is_some() {
            let _ = chunk.split_to(1);
            let entry: FolderUploadEntry =
                serde_json::from_slice(line).map_err(|_| Failure::Invalid)?;
            line.clear();
            match entry {
                FolderUploadEntry::Directory { path } => {
                    staged.begin_entry(path, None).map_err(Failure::Core)?;
                }
                FolderUploadEntry::File { path, size_bytes } => {
                    staged
                        .begin_entry(path, Some(size_bytes))
                        .map_err(Failure::Core)?;
                }
            }
            steps += 1;
        }
    }
    Ok(())
}

async fn receive_folder(
    root: StorageRoot,
    mut stream: BodyDataStream,
    request: FileUpload,
    mut chunk: Bytes,
) -> Result<(PreparedEntry, Option<ConflictPolicy>), Failure> {
    let mut staged = storage(move || root.stage_folder_upload(&request.destination)).await?;
    let mut line = Vec::new();
    let mut remaining = request.size_bytes;
    loop {
        if !chunk.is_empty() {
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or(Failure::Invalid)?;
            while !chunk.is_empty() {
                (staged, line, chunk) = blocking(move || {
                    apply_folder_chunk(&mut staged, &mut line, &mut chunk)?;
                    Ok((staged, line, chunk))
                })
                .await?;
            }
        }
        let Some(data) = next(&mut stream).await? else {
            break;
        };
        chunk = data;
    }
    if remaining != 0 || !line.is_empty() || staged.remaining() != 0 {
        return Err(Failure::Invalid);
    }
    Ok((
        storage(move || staged.prepare()).await?,
        request.on_conflict,
    ))
}

async fn receive(
    root: StorageRoot,
    body: Body,
    length: u64,
    kind: UploadKind,
) -> Result<(PreparedEntry, Option<ConflictPolicy>), Failure> {
    let mut stream = body.into_data_stream();
    let (request, chunk) = metadata(&mut stream, length).await?;
    match kind {
        UploadKind::File => receive_file(root, stream, request, chunk).await,
        UploadKind::Folder => receive_folder(root, stream, request, chunk).await,
    }
}

async fn handle(
    state: AppState,
    context: ConnectionContext,
    headers: HeaderMap,
    body: Body,
    kind: UploadKind,
) -> Response {
    let session = match authenticate_request(&state, &headers, context).await {
        Ok(summary) => summary.session_id,
        Err(response) => return *response,
    };
    let expected = kind.media_type();
    if headers.get(CONTENT_TYPE).is_none_or(|v| v != expected) {
        return json_error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_upload_type",
            expected.into(),
        );
    }
    let Some(length) = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
    else {
        return Failure::Invalid.response();
    };
    let root = {
        let runtime = state.runtime.read().await;
        match runtime.sessions().active_root(&session) {
            Ok(root) => root.clone(),
            Err(error) => return Failure::Core(error).response(),
        }
    };
    let (upload, policy) = tokio::select! {
        biased;
        () = state.ws_hub.session_closed(&session) => return auth_error_response(&AuthError::UnauthorizedSession),
        result = receive(root, body, length, kind) => match result {
            Ok(ready) => ready,
            Err(error) => return error.response(),
        },
    };
    let coordinator = state.coordinator.read_owned().await;
    let mut runtime = state.runtime.write_owned().await;
    if !coordinator
        .auth()
        .is_session_active(&session, current_unix_secs())
    {
        return auth_error_response(&AuthError::UnauthorizedSession);
    }
    let result = storage(move || {
        let result = runtime.publish_upload(&session, upload, policy);
        drop(coordinator);
        state.ws_hub.runtime_changed();
        result
    })
    .await;
    match result {
        Ok(outcome) => json_envelope_response(StatusCode::OK, outcome),
        Err(error) => error.response(),
    }
}

pub(super) async fn file(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle(state, context, headers, body, UploadKind::File).await
}

pub(super) async fn folder(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle(state, context, headers, body, UploadKind::Folder).await
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn create(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../temp")
                .join(format!(
                    "server-upload-{label}-{}-{nanos}",
                    std::process::id()
                ));
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn metadata_can_span_frames_without_consuming_binary_data() {
        let json = br#"{"destination":"file","sizeBytes":3}"#;
        let frames = json
            .iter()
            .map(|&b| Bytes::from(vec![b]))
            .chain([Bytes::from_static(b"\n\n\xff\0")])
            .map(Ok::<_, std::io::Error>)
            .collect::<Vec<_>>();
        let mut stream = Body::from_stream(futures_util::stream::iter(frames)).into_data_stream();
        let result = metadata(&mut stream, json.len() as u64 + 4).await;
        assert!(
            matches!(result, Ok((request, tail)) if request.destination == "file" && tail == b"\n\xff\0"[..])
        );
    }

    #[tokio::test]
    async fn metadata_rejects_overlong_truncated_or_mismatched_requests() {
        for body in [
            vec![b'a'; MAX_UPLOAD_METADATA_BYTES + 1],
            br#"{"destination":"file","sizeBytes":0}"#.to_vec(),
            b"{\"destination\":\"file\",\"sizeBytes\":2}\nx".to_vec(),
            b"{\"destination\":\"file\",\"sizeBytes\":0}\nextra".to_vec(),
            b"{\"destination\":\"file\",\"sizeBytes\":0,\"sessionId\":\"other\"}\n".to_vec(),
        ] {
            let length = body.len() as u64;
            let mut stream = Body::from(body).into_data_stream();
            assert!(matches!(
                metadata(&mut stream, length).await,
                Err(Failure::Invalid)
            ));
        }
    }

    #[tokio::test]
    async fn folder_receive_handles_byte_by_byte_frames_and_rejects_malformed_streams()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = Scratch::create("folder-stream")?;
        let root = StorageRoot::new(&scratch.0)?;
        let payload = concat!(
            "{\"type\":\"directory\",\"path\":\"sub\"}\n",
            "{\"type\":\"file\",\"path\":\"sub/bin\",\"sizeBytes\":4}\n",
            "\n\x00\x7f!",
            "{\"type\":\"file\",\"path\":\"empty\",\"sizeBytes\":0}\n",
        );
        let header = format!(
            "{{\"destination\":\"tree\",\"sizeBytes\":{}}}\n",
            payload.len()
        );
        let full = [header.as_bytes(), payload.as_bytes()].concat();
        let frames = full
            .iter()
            .map(|&b| Ok::<_, std::io::Error>(Bytes::from(vec![b])))
            .collect::<Vec<_>>();
        let (prepared, policy) = receive(
            root.clone(),
            Body::from_stream(futures_util::stream::iter(frames)),
            full.len() as u64,
            UploadKind::Folder,
        )
        .await
        .map_err(|_| "folder receive failed")?;
        assert!(policy.is_none());
        prepared.publish_new()?;
        assert_eq!(fs::read(scratch.0.join("tree/sub/bin"))?, b"\n\x00\x7f!");
        assert_eq!(fs::read(scratch.0.join("tree/empty"))?, b"");

        for bad_payload in [
            "{\"type\":\"file\",\"path\":\"a\",\"sizeBytes\":2}\nx",
            "{\"type\":\"file\",\"path\":\"a\",\"sizeBytes\":0}\nextra",
            "{\"type\":\"directory\",\"path\":\"a\"}",
            "{\"type\":\"directory\",\"path\":\"a\",\"extra\":1}\n",
            "{\"type\":\"directory\",\"path\":\"../escape\"}\n",
        ] {
            let head = format!(
                "{{\"destination\":\"bad\",\"sizeBytes\":{}}}\n",
                bad_payload.len()
            );
            let bytes = [head.as_bytes(), bad_payload.as_bytes()].concat();
            let length = bytes.len() as u64;
            assert!(
                receive(root.clone(), Body::from(bytes), length, UploadKind::Folder)
                    .await
                    .is_err(),
                "{bad_payload}"
            );
        }
        assert!(!scratch.0.join("bad").exists());
        Ok(())
    }
}
