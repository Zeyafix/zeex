use http::header::{CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use http::{HeaderMap, HeaderValue, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use zeex_core::{
    StorageRoot,
    fs::{PreparedEntry, StagedFile},
};
use zeex_protocol::{
    DOWNLOAD_TOKEN_HEADER_NAME, FILE_DOWNLOAD_PATH, FOLDER_DOWNLOAD_PATH,
    IssueDownloadTokenRequest, IssuedDownloadToken,
};

use crate::{
    Client, REMOTE_IO_TIMEOUT, RemoteError, RemoteFailure, encode, parse_error_response, transport,
    validate_token,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub received_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Copy)]
enum Download {
    File(Option<u64>),
    Folder,
}

impl Download {
    fn endpoint(self) -> &'static str {
        match self {
            Self::File(_) => FILE_DOWNLOAD_PATH,
            Self::Folder => FOLDER_DOWNLOAD_PATH,
        }
    }
}

fn invalid_response() -> RemoteError {
    RemoteError::new(
        "invalid_download_response",
        "download does not match the requested entry or range",
    )
}

fn worker_failed(_: tokio::task::JoinError) -> RemoteError {
    RemoteError::new("download_worker_failed", "download writer stopped")
}

fn expected_length(
    status: StatusCode,
    headers: &HeaderMap,
    download: Download,
) -> Result<u64, RemoteError> {
    let length = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(invalid_response)?;
    let content_type = match download {
        Download::Folder => "application/zip",
        Download::File(_) => "application/octet-stream",
    };
    if headers.get_all(CONTENT_TYPE).iter().count() != 1
        || headers.get(CONTENT_TYPE).is_none_or(|v| v != content_type)
    {
        return Err(invalid_response());
    }
    match download {
        Download::Folder if length < 22 => Err(invalid_response()),
        Download::Folder | Download::File(None)
            if status == StatusCode::OK && !headers.contains_key(CONTENT_RANGE) =>
        {
            Ok(length)
        }
        Download::File(Some(start)) if status == StatusCode::PARTIAL_CONTENT && length > 0 => {
            let size = start.checked_add(length).ok_or_else(invalid_response)?;
            let expected = format!("bytes {start}-{}/{size}", size - 1);
            if headers.get(CONTENT_RANGE).is_none_or(|v| v != &expected)
                || headers.get_all(CONTENT_RANGE).iter().count() != 1
            {
                return Err(invalid_response());
            }
            Ok(length)
        }
        _ => Err(invalid_response()),
    }
}

async fn receive(
    response: Response<Incoming>,
    download: Download,
    mut staged: StagedFile,
    mut progress: impl FnMut(DownloadProgress) -> Result<(), RemoteFailure>,
) -> Result<(PreparedEntry, DownloadProgress), RemoteFailure> {
    if !response.status().is_success() {
        let (status, body) = transport::collect_response(response).await?;
        return Err(parse_error_response(status, &body));
    }
    let total_bytes = expected_length(response.status(), response.headers(), download)?;
    let mut report = DownloadProgress {
        received_bytes: 0,
        total_bytes,
    };
    let mut body = response.into_body();
    progress(report)?;
    while let Some(frame) = tokio::time::timeout(REMOTE_IO_TIMEOUT, body.frame())
        .await
        .map_err(|_| RemoteError::new("response_timeout", "download stalled"))?
    {
        let data = frame
            .map_err(|_| RemoteError::new("download_interrupted", "incomplete download"))?
            .into_data()
            .map_err(|_| invalid_response())?;
        report.received_bytes = report
            .received_bytes
            .checked_add(data.len() as u64)
            .filter(|&received| received <= total_bytes)
            .ok_or_else(invalid_response)?;
        staged = tokio::task::spawn_blocking(move || {
            staged.append(&data)?;
            Ok(staged)
        })
        .await
        .map_err(worker_failed)?
        .map_err(RemoteFailure::Core)?;
        progress(report)?;
    }
    if report.received_bytes != total_bytes {
        return Err(invalid_response().into());
    }
    let prepared = tokio::task::spawn_blocking(move || staged.prepare())
        .await
        .map_err(worker_failed)?
        .map_err(RemoteFailure::Core)?;
    Ok((prepared, report))
}

impl Client {
    async fn download_headers(
        &self,
        path: &str,
        download: Download,
    ) -> Result<HeaderMap, RemoteFailure> {
        let is_directory = matches!(download, Download::Folder);
        let issued: IssuedDownloadToken = self
            .endpoint
            .exchange(
                Some(&self.credentials),
                "/api/auth/download-token",
                Some(encode(&IssueDownloadTokenRequest {
                    relative_path: path.to_owned(),
                    is_directory,
                })?),
            )
            .await?;
        if issued.session_id != self.session_id
            || issued.is_directory != is_directory
            || issued.relative_path != path
        {
            return Err(invalid_response().into());
        }
        validate_token(&issued.token, "invalid_download_token")?;
        let mut token = HeaderValue::from_str(&issued.token).map_err(|_| invalid_response())?;
        token.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(DOWNLOAD_TOKEN_HEADER_NAME, token);
        if let Download::File(Some(start)) = download {
            headers.insert(
                RANGE,
                format!("bytes={start}-")
                    .parse()
                    .map_err(|_| invalid_response())?,
            );
        }
        Ok(headers)
    }

    pub async fn download_file(
        &self,
        path: &str,
        root: &StorageRoot,
        destination: &str,
        offset: Option<u64>,
        progress: impl FnMut(DownloadProgress) -> Result<(), RemoteFailure>,
    ) -> Result<DownloadProgress, RemoteFailure> {
        self.download(path, root, destination, Download::File(offset), progress)
            .await
    }

    pub async fn download_folder(
        &self,
        path: &str,
        root: &StorageRoot,
        destination: &str,
        progress: impl FnMut(DownloadProgress) -> Result<(), RemoteFailure>,
    ) -> Result<DownloadProgress, RemoteFailure> {
        self.download(path, root, destination, Download::Folder, progress)
            .await
    }

    async fn download(
        &self,
        path: &str,
        root: &StorageRoot,
        destination: &str,
        download: Download,
        progress: impl FnMut(DownloadProgress) -> Result<(), RemoteFailure>,
    ) -> Result<DownloadProgress, RemoteFailure> {
        let transfer = async {
            if !path.is_empty() || matches!(download, Download::File(_)) {
                zeex_core::fs::validate_non_root_path(path).map_err(RemoteFailure::Core)?;
            }
            let root = root.clone();
            let destination = destination.to_owned();
            let staged = tokio::task::spawn_blocking(move || root.stage_new_file(&destination))
                .await
                .map_err(worker_failed)?
                .map_err(RemoteFailure::Core)?;
            let headers = self.download_headers(path, download).await?;
            self.endpoint
                .request(
                    Some(&self.credentials),
                    download.endpoint(),
                    None,
                    headers,
                    |response| receive(response, download, staged, progress),
                )
                .await
        };
        let (staged, report) = tokio::select! {
            biased;
            error = self.closed() => return Err(error.into()),
            result = transfer => result?,
        };
        staged.publish_new().map_err(RemoteFailure::Core)?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_download_rejects_full_responses_and_inconsistent_lengths() {
        let expected_length = |status, headers: &HeaderMap, offset| {
            super::expected_length(status, headers, Download::File(offset))
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("3"));
        assert!(expected_length(StatusCode::OK, &headers, Some(2)).is_err());
        assert!(expected_length(StatusCode::PARTIAL_CONTENT, &headers, Some(2)).is_err());
        headers.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 2-4/5"));
        assert!(expected_length(StatusCode::OK, &headers, None).is_err());
        assert!(expected_length(StatusCode::PARTIAL_CONTENT, &headers, Some(1)).is_err());
        assert!(expected_length(StatusCode::PARTIAL_CONTENT, &headers, Some(u64::MAX)).is_err());
        assert_eq!(
            expected_length(StatusCode::PARTIAL_CONTENT, &headers, Some(2)).ok(),
            Some(3)
        );
        headers.append(CONTENT_RANGE, HeaderValue::from_static("bytes 2-4/5"));
        assert!(expected_length(StatusCode::PARTIAL_CONTENT, &headers, Some(2)).is_err());
    }
}
