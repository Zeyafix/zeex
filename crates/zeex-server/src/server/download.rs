use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

use axum::body::{Body, Bytes};
use axum::extract::{Extension, State};
use axum::response::{IntoResponse, Response};
use http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE,
};
use http::{HeaderMap, Method, StatusCode};
use zeex_core::{STREAM_COPY_BUFFER_BYTES, SessionId, StorageRoot, VolumeId, ZeexError};
use zeex_protocol::{DOWNLOAD_TOKEN_HEADER_NAME, FOLDER_DOWNLOAD_PATH};

use super::archive::{MAX_ARCHIVE_BYTES, StoredZip};
use super::budget::ResponseBudgetPermit;
use super::guard::{
    ConnectionContext, current_unix_secs, json_envelope_response, json_error_response,
    memory_budget_exhausted_response,
};
use super::router::{AppState, auth_error_response, authenticate_request, status_for_zeex_error};
use crate::auth::AuthError;

fn decimal(value: &str) -> Option<u64> {
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse().ok())?
}

fn byte_range(headers: &HeaderMap, size: u64) -> Option<Range<u64>> {
    let mut fields = headers.get_all(RANGE).iter();
    let Some(field) = fields.next() else {
        return Some(0..size);
    };
    let (unit, spec) = field.to_str().ok()?.split_once('=')?;
    if fields.next().is_some() || !unit.eq_ignore_ascii_case("bytes") || size == 0 {
        return None;
    }
    let (first, last) = spec.split_once('-')?;
    if first.is_empty() {
        let suffix = decimal(last)?;
        return (suffix > 0).then(|| size.saturating_sub(suffix)..size);
    }
    let start = decimal(first)?;
    let end = if last.is_empty() {
        size
    } else {
        decimal(last)?.saturating_add(1).min(size)
    };
    (start < end).then_some(start..end)
}

struct Download {
    state: AppState,
    owner: SessionId,
    source: Box<dyn Read + Send + Sync>,
    remaining: u64,
    _permit: ResponseBudgetPermit,
}

impl Download {
    async fn check_access(&self) -> io::Result<()> {
        let coordinator = self.state.coordinator.read().await;
        if coordinator
            .auth()
            .is_session_active(&self.owner, current_unix_secs())
        {
            Ok(())
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }

    async fn next(self) -> io::Result<Option<(Bytes, Self)>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.check_access().await?;
        let (bytes, stream) = tokio::task::spawn_blocking(move || {
            let mut stream = self;
            let len = usize::try_from(stream.remaining)
                .unwrap_or(usize::MAX)
                .min(STREAM_COPY_BUFFER_BYTES);
            let mut bytes = vec![0; len];
            let read = stream.source.read(&mut bytes)?;
            if read == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            bytes.truncate(read);
            stream.remaining -= read as u64;
            Ok::<_, io::Error>((Bytes::from(bytes), stream))
        })
        .await??;
        stream.check_access().await?;
        Ok(Some((bytes, stream)))
    }
}

fn read_failed() -> Response {
    json_error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "download_read_failed",
        "cannot prepare download".into(),
    )
}

async fn resolve_download_root(
    state: &AppState,
    owner: &SessionId,
    volume_id: Option<&VolumeId>,
) -> Result<StorageRoot, ZeexError> {
    let runtime = state.runtime.read().await;
    if let Some(id) = volume_id {
        return runtime.sessions().root_for_volume(id).cloned();
    }
    Ok(runtime
        .sessions()
        .active_root(owner)
        .unwrap_or_else(|_| runtime.root())
        .clone())
}

async fn serve_folder(
    state: AppState,
    owner: SessionId,
    volume_id: Option<VolumeId>,
    path: String,
    headers: HeaderMap,
) -> Response {
    if headers.contains_key(RANGE) {
        return json_error_response(
            StatusCode::RANGE_NOT_SATISFIABLE,
            "invalid_range",
            "folder downloads require a full request".into(),
        );
    }
    let Some(permit) = state
        .response_budget
        .try_acquire_bytes(MAX_ARCHIVE_BYTES + STREAM_COPY_BUFFER_BYTES)
    else {
        return memory_budget_exhausted_response();
    };
    let root = match resolve_download_root(&state, &owner, volume_id.as_ref()).await {
        Ok(root) => root,
        Err(error) => return json_envelope_response(status_for_zeex_error(&error), error),
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let archive = root
            .plan_folder(&path, || tx.is_closed())
            .and_then(StoredZip::new);
        let _ = tx.send(archive.map(|source| (source, permit)));
    });
    let result = tokio::select! {
        () = state.ws_hub.session_closed(&owner) => return auth_error_response(&AuthError::UnauthorizedSession),
        result = rx => result,
    };
    let (source, mut permit) = match result {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => return json_envelope_response(status_for_zeex_error(&e), e),
        Err(_) => return read_failed(),
    };
    if !permit.adjust_to_bytes(
        &state.response_budget,
        source.memory_bytes() + STREAM_COPY_BUFFER_BYTES,
    ) {
        return memory_budget_exhausted_response();
    }
    let stream = Download {
        state,
        owner,
        remaining: source.length,
        source: Box::new(source),
        _permit: permit,
    };
    let builder = Response::builder()
        .header(CONTENT_TYPE, "application/zip")
        .header(ACCEPT_RANGES, "none");
    stream_response(stream, builder).await
}

async fn serve_file(
    state: AppState,
    owner: SessionId,
    volume_id: Option<VolumeId>,
    path: String,
    headers: HeaderMap,
) -> Response {
    let Some(permit) = state
        .response_budget
        .try_acquire_bytes(STREAM_COPY_BUFFER_BYTES)
    else {
        return memory_budget_exhausted_response();
    };
    let root = match resolve_download_root(&state, &owner, volume_id.as_ref()).await {
        Ok(root) => root,
        Err(error) => return json_envelope_response(status_for_zeex_error(&error), error),
    };
    let partial = headers.contains_key(RANGE);
    let opened = tokio::task::spawn_blocking(move || {
        let mut source = root.open_file(&path)?;
        let failed = |_| ZeexError::Internal {
            detail: "cannot prepare download".into(),
        };
        let size = source.metadata().map_err(failed)?.len();
        let range = byte_range(&headers, size);
        if let Some(bytes) = &range
            && bytes.start > 0
        {
            source.seek(SeekFrom::Start(bytes.start)).map_err(failed)?;
        }
        Ok::<_, ZeexError>((source, size, range))
    })
    .await;
    let (source, size, range) = match opened {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => return json_envelope_response(status_for_zeex_error(&e), e),
        Err(_) => return read_failed(),
    };
    let Some(bytes) = range else {
        let error = json_error_response(
            StatusCode::RANGE_NOT_SATISFIABLE,
            "invalid_range",
            "expected one satisfiable byte range".into(),
        );
        return ([(CONTENT_RANGE, format!("bytes */{size}"))], error).into_response();
    };
    let remaining = bytes.end - bytes.start;
    let stream = Download {
        state,
        owner,
        source: Box::new(source),
        remaining,
        _permit: permit,
    };
    let mut builder = Response::builder()
        .header(CONTENT_TYPE, "application/octet-stream")
        .header(ACCEPT_RANGES, "bytes");
    if partial {
        builder = builder.status(StatusCode::PARTIAL_CONTENT).header(
            CONTENT_RANGE,
            format!("bytes {}-{}/{size}", bytes.start, bytes.end - 1),
        );
    }
    stream_response(stream, builder).await
}

async fn stream_response(stream: Download, builder: http::response::Builder) -> Response {
    if stream.check_access().await.is_err() {
        return auth_error_response(&AuthError::UnauthorizedSession);
    }
    builder
        .header(CACHE_CONTROL, "no-store")
        .header(CONTENT_LENGTH, stream.remaining)
        .body(Body::from_stream(futures_util::stream::try_unfold(
            stream,
            Download::next,
        )))
        .unwrap_or_else(|_| read_failed())
}

pub(super) async fn entry(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    route: http::Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let session = match authenticate_request(&state, &headers, context).await {
        Ok(session) => session.session_id,
        Err(response) => return *response,
    };
    let mut tokens = headers.get_all(DOWNLOAD_TOKEN_HEADER_NAME).iter();
    let Some(token) = tokens
        .next()
        .and_then(|v| v.to_str().ok())
        .filter(|_| tokens.next().is_none())
    else {
        return auth_error_response(&AuthError::InvalidDownloadToken);
    };
    let folder = route.path() == FOLDER_DOWNLOAD_PATH;
    let grant = state
        .coordinator
        .write()
        .await
        .auth_mut()
        .consume_transfer_token(token, &session, folder, current_unix_secs());
    match grant {
        Ok(grant) if folder => {
            serve_folder(
                state,
                session,
                grant.volume_id,
                grant.relative_path,
                headers,
            )
            .await
        }
        Ok(grant) => {
            serve_file(
                state,
                session,
                grant.volume_id,
                grant.relative_path,
                headers,
            )
            .await
        }
        Err(error) => auth_error_response(&error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_range_is_clamped_to_the_open_file() -> Result<(), http::header::InvalidHeaderValue> {
        let mut headers = HeaderMap::new();
        assert_eq!(byte_range(&headers, 0), Some(0..0));
        for (spec, expected) in [
            ("bytes=0-0", Some(0..1)),
            ("bytes=2-", Some(2..6)),
            ("bytes=2-99", Some(2..6)),
            ("bytes=-2", Some(4..6)),
            ("bytes=-99", Some(0..6)),
            ("bytes=6-", None),
            ("bytes=2-1", None),
            ("bytes=-0", None),
            ("bytes=+1-3", None),
            ("bytes=0-1,3-5", None),
            ("bytes=18446744073709551616-", None),
        ] {
            headers.insert(RANGE, spec.parse()?);
            assert_eq!(byte_range(&headers, 6), expected, "{spec}");
            assert_eq!(byte_range(&headers, 0), None);
        }
        headers.insert(RANGE, "bytes=0-".parse()?);
        headers.append(RANGE, "bytes=2-".parse()?);
        assert_eq!(byte_range(&headers, 6), None);
        Ok(())
    }
}
