use std::io;

use crate::contracts::ZeexError;

#[cfg(windows)]
fn is_os_invalid_path_error(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(267 | 336 | 1142 | 1921))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn is_os_invalid_path_error(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(40))
}

#[cfg(target_os = "macos")]
fn is_os_invalid_path_error(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(62))
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_os = "macos"
)))]
const fn is_os_invalid_path_error(_error: &io::Error) -> bool {
    false
}

pub(crate) fn map_io_error(path: &str, error: &io::Error) -> ZeexError {
    if is_os_invalid_path_error(error) {
        return ZeexError::InvalidPath {
            path: path.to_owned(),
            reason: error.to_string(),
        };
    }

    match error.kind() {
        io::ErrorKind::NotFound => ZeexError::NotFound {
            path: path.to_owned(),
        },
        io::ErrorKind::AlreadyExists => ZeexError::AlreadyExists {
            path: path.to_owned(),
        },
        io::ErrorKind::PermissionDenied => {
            if error.raw_os_error().is_none() {
                ZeexError::InvalidPath {
                    path: path.to_owned(),
                    reason: error.to_string(),
                }
            } else {
                ZeexError::PermissionDenied {
                    path: path.to_owned(),
                }
            }
        }
        io::ErrorKind::InvalidInput
        | io::ErrorKind::NotADirectory
        | io::ErrorKind::IsADirectory => ZeexError::InvalidPath {
            path: path.to_owned(),
            reason: error.to_string(),
        },
        _ => ZeexError::Internal {
            detail: format!("{path}: {error}"),
        },
    }
}

pub(crate) fn is_cross_device_error(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }

    #[cfg(unix)]
    {
        error.raw_os_error() == Some(18)
    }

    #[cfg(windows)]
    {
        error.raw_os_error() == Some(17)
    }

    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}
